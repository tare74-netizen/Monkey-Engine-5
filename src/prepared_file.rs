// SPDX-License-Identifier: GPL-3.0-or-later
//! Prepared ordinary immutable data backed by independently verified file copies.
//! No platform integration, legacy archive parsing, or implicit trust in checksums.
use crate::{controller::{Controller,Error,Request},decoder::Codec,disk_cache::Key,
    settings::Settings,storage::{CopyEndpoint,CopyMode,CopyRefresh,CopyRejection,CopyStatistics,FileCopySet}};
use std::{io::{self,Write},path::{Path,PathBuf}};

/// A caller-supplied independent reference for a file of encoded blocks.
/// Entries are in logical output order; physical offsets need not be sorted.
pub struct FileManifest{
    pub packed_length:u64,
    pub packed_sha256:Key,
    pub logical_length:u64,
    pub blocks:Vec<Request>,
}

/// Explicit ordinary block geometry, in logical output order.
/// Not a parser for any particular archive format.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct BlockLayout{
    pub offset:u64,
    pub packed_len:usize,
    pub decoded_len:usize,
    pub codec:Codec,
}

const MAP_MAGIC:&[u8;8]=b"MNKMAP01";
const HEADER_BYTES:usize=64;
const RECORD_BYTES:usize=89;
impl FileManifest{
    /// Prepare a manifest from an independently trusted ordinary packed file
    /// and an independent original byte stream. Geometry is caller-supplied.
    /// This operation reads the inputs but never modifies or extracts them.
    /// The caller must keep both files immutable throughout preparation.
    pub fn from_reference(packed_path:&Path,original_path:&Path,
        expected_packed:Key,layout:&[BlockLayout],limits:Settings,record_budget:usize)
        ->Result<Self,Error>{
        use crate::{decoder::{Decoder,Limits},storage::{FileSource,ReadSource,read_bounded_into},disk_cache::key};
        let limits=limits.validate()?;
        if record_budget>crate::extent_inventory::MAX_EXTENTS||layout.len()>record_budget{
            return Err(Error::Budget);
        }
        let mut packed=FileSource::open(packed_path)?;
        let mut original=FileSource::open(original_path)?;
        let mut logical=0u64;
        let mut max_input=1usize;
        let mut max_output=1usize;
        for r in layout{
            if r.packed_len==0||r.decoded_len==0||
                r.packed_len>limits.max_block_bytes||r.decoded_len>limits.max_block_bytes||
                r.offset.checked_add(r.packed_len as u64).is_none_or(|end|end>packed.len())||
                (r.codec==Codec::Raw&&r.packed_len!=r.decoded_len){
                return Err(Error::Budget);
            }
            logical=logical.checked_add(r.decoded_len as u64).ok_or(Error::Budget)?;
            max_input=max_input.max(r.packed_len);
            max_output=max_output.max(r.decoded_len);
        }
        if logical!=original.len()||packed.sha256()?!=expected_packed{
            return Err(Error::Integrity);
        }
        let mut decoder=Decoder::new(Limits{max_input,max_output}).map_err(|_|Error::Integrity)?;
        let mut input=vec![0;max_input];
        let mut decoded=vec![0;max_output];
        let mut reference=vec![0;max_output];
        let mut blocks=Vec::with_capacity(layout.len());
        let mut offset=0u64;
        for r in layout{
            let input=&mut input[..r.packed_len];
            let decoded=&mut decoded[..r.decoded_len];
            let reference=&mut reference[..r.decoded_len];
            read_bounded_into(&mut packed,r.offset,input,limits.max_block_bytes)?;
            read_bounded_into(&mut original,offset,reference,limits.max_block_bytes)?;
            decoder.decode_into(r.codec,input,decoded).map_err(|_|Error::Integrity)?;
            if decoded!=reference{return Err(Error::Integrity);}
            blocks.push(Request{offset:r.offset,packed_len:r.packed_len,decoded_len:r.decoded_len,
                codec:r.codec,packed_sha256:key(input),decoded_sha256:key(reference)});
            offset+=r.decoded_len as u64;
        }
        packed.validate_length()?;
        original.validate_length()?;
        Ok(Self{packed_length:packed.len(),packed_sha256:expected_packed,
            logical_length:logical,blocks})
    }

    fn validate_map(&self,limits:Settings,record_budget:usize)->Result<Vec<u64>,Error>{
        if record_budget>crate::extent_inventory::MAX_EXTENTS||self.blocks.len()>record_budget{
            return Err(Error::Budget);
        }
        let mut ends=Vec::with_capacity(self.blocks.len());
        let mut logical=0u64;
        for r in &self.blocks{
            if r.packed_len==0||r.decoded_len==0||
                r.packed_len>limits.max_block_bytes||r.decoded_len>limits.max_block_bytes||
                r.offset.checked_add(r.packed_len as u64).is_none_or(|end|end>self.packed_length)||
                (r.codec==Codec::Raw&&r.packed_len!=r.decoded_len){
                return Err(Error::Budget);
            }
            logical=logical.checked_add(r.decoded_len as u64).ok_or(Error::Budget)?;
            ends.push(logical);
        }
        if logical!=self.logical_length{return Err(Error::Integrity);}
        Ok(ends)
    }

    /// Explicitly create a new ordinary-data manifest in a caller-owned
    /// directory. Never replace an existing file or store payload data.
    /// Returned digest must be retained independently to authenticate later loads.
    pub fn create(&self,path:&Path,limits:Settings,record_budget:usize)->Result<Key,Error>{
        self.validate_map(limits.validate()?,record_budget)?;
        let size=HEADER_BYTES+RECORD_BYTES*self.blocks.len();
        let mut bytes=Vec::with_capacity(size);
        bytes.extend_from_slice(MAP_MAGIC);
        bytes.extend_from_slice(&self.packed_length.to_le_bytes());
        bytes.extend_from_slice(&self.logical_length.to_le_bytes());
        bytes.extend_from_slice(&(self.blocks.len()as u64).to_le_bytes());
        bytes.extend_from_slice(&self.packed_sha256);
        for r in &self.blocks{
            for n in [r.offset,r.packed_len as u64,r.decoded_len as u64]{
                bytes.extend_from_slice(&n.to_le_bytes());
            }
            bytes.push(match r.codec{Codec::Raw=>0,Codec::Zstd=>1,Codec::Lz4Block=>2,Codec::Lz4Frame=>3});
            bytes.extend_from_slice(&r.packed_sha256);
            bytes.extend_from_slice(&r.decoded_sha256);
        }
        let digest=crate::disk_cache::key(&bytes);
        let mut options=std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file=options.open(path)?;
        let result=file.write_all(&bytes).and_then(|_|file.sync_all());
        drop(file);
        if result.is_err(){let _=std::fs::remove_file(path);}
        result?;
        Ok(digest)
    }

    /// Reload a bounded map from private storage using its independently
    /// retained digest. A map is not evidence that a source is unchanged:
    /// PreparedFile::prepare still verifies each selected ordinary source.
    pub fn load(path:&Path,expected:Key,limits:Settings,record_budget:usize)->Result<Self,Error>{
        use crate::storage::{FileSource,ReadSource};
        let limits=limits.validate()?;
        if record_budget>crate::extent_inventory::MAX_EXTENTS{return Err(Error::Budget);}
        let metadata=std::fs::symlink_metadata(path)?;
        if !metadata.file_type().is_file(){return Err(Error::Integrity);}
        let mut file=FileSource::open(path)?;
        let max=HEADER_BYTES+RECORD_BYTES*record_budget;
        let size=usize::try_from(file.len()).map_err(|_|Error::Budget)?;
        if !(HEADER_BYTES..=max).contains(&size){return Err(Error::Budget);}
        let mut bytes=vec![0;size];
        file.read_exact_at(0,&mut bytes)?;
        file.validate_length()?;
        if crate::disk_cache::key(&bytes)!=expected||&bytes[..8]!=MAP_MAGIC{return Err(Error::Integrity);}
        fn number(b:&[u8])->u64{u64::from_le_bytes(b.try_into().expect("fixed field"))}
        let count=usize::try_from(number(&bytes[24..32])).map_err(|_|Error::Budget)?;
        if count>record_budget||size!=HEADER_BYTES+RECORD_BYTES*count{return Err(Error::Budget);}
        let mut blocks=Vec::with_capacity(count);
        for r in bytes[HEADER_BYTES..].as_chunks::<RECORD_BYTES>().0{
            let codec=match r[24]{0=>Codec::Raw,1=>Codec::Zstd,2=>Codec::Lz4Block,3=>Codec::Lz4Frame,
                _=>return Err(Error::Integrity)};
            blocks.push(Request{offset:number(&r[..8]),
                packed_len:usize::try_from(number(&r[8..16])).map_err(|_|Error::Budget)?,
                decoded_len:usize::try_from(number(&r[16..24])).map_err(|_|Error::Budget)?,
                codec,packed_sha256:r[25..57].try_into().expect("fixed digest"),
                decoded_sha256:r[57..89].try_into().expect("fixed digest")});
        }
        let manifest=Self{packed_length:number(&bytes[8..16]),logical_length:number(&bytes[16..24]),
            packed_sha256:bytes[32..64].try_into().expect("fixed digest"),blocks};
        manifest.validate_map(limits,record_budget)?;
        Ok(manifest)
    }
}

/// Owns the prepared copy set and immutable logical block map.
/// Reads use the existing Controller cache and independent range verification.
pub struct PreparedFile{
    copies:FileCopySet,
    blocks:Vec<Request>,
    ends:Vec<u64>,
    logical_length:u64,
    limits:Settings,
    rejected:Vec<CopyRejection>,
}

impl PreparedFile{
    /// Validate the complete logical map before opening or hashing any candidate.
    /// The caller supplies trusted whole-file and per-block digests.
    /// Record budgets limit retained map entries, not total process RSS.
    pub fn prepare(paths:&[PathBuf],manifest:FileManifest,limits:Settings,record_budget:usize)
        ->Result<Self,Error>{
        let limits=limits.validate()?;
        let ends=manifest.validate_map(limits,record_budget)?;
        let logical=manifest.logical_length;
        let (copies,rejected)=FileCopySet::prepare_verified(paths,manifest.packed_length,manifest.packed_sha256)?;
        Ok(Self{copies,blocks:manifest.blocks,ends,logical_length:logical,limits,rejected})
    }
    /// Explicit local/BNP2 endpoints for the same independently verified file.
    pub fn prepare_mixed(endpoints:&[CopyEndpoint],manifest:FileManifest,limits:Settings,record_budget:usize)
        ->Result<Self,Error>{
        let limits=limits.validate()?;
        let ends=manifest.validate_map(limits,record_budget)?;
        let logical=manifest.logical_length;
        let (copies,rejected)=FileCopySet::prepare_mixed_verified(endpoints,manifest.packed_length,manifest.packed_sha256)?;
        Ok(Self{copies,blocks:manifest.blocks,ends,logical_length:logical,limits,rejected})
    }
    pub fn len(&self)->u64{self.logical_length}
    pub fn is_empty(&self)->bool{self.logical_length==0}
    /// Number of currently available copy handles, not proof of distinct disks.
    pub fn mode(&self)->CopyMode{self.copies.mode()}
    pub fn rejected(&self)->&[CopyRejection]{&self.rejected}
    pub fn copy_available(&self)->Vec<bool>{self.copies.available()}
    pub fn pending_copies(&self)->usize{self.copies.pending_count()}
    pub fn queue_copy(&mut self,endpoint:CopyEndpoint)->io::Result<bool>{self.copies.queue_candidate(endpoint)}
    pub fn refresh_copy_step(&mut self)->CopyRefresh{self.copies.refresh_step()}
    pub fn copy_statistics(&self)->&[CopyStatistics]{self.copies.statistics()}
    /// Explicitly reopen copies dropped after an I/O or length failure. A copy
    /// rejected at preparation is not retried by this explicit operation;
    /// transient failures can be retried through idle refresh. Reads verify every block.
    pub fn reconnect(&mut self)->CopyMode{
        for (side,available) in self.copies.available().into_iter().enumerate(){
            if !available{let _=self.copies.reopen(side);}
        }
        self.copies.mode()
    }
    pub fn block_count(&self)->usize{self.blocks.len()}
    /// Map an explicit bounded logical range to the intersecting block indices.
    /// No payload reads or allocations occur during lookup.
    pub fn block_range(&self,offset:u64,length:usize)->Result<std::ops::Range<usize>,Error>{
        let end=offset.checked_add(u64::try_from(length).map_err(|_|Error::Budget)?)
            .filter(|end|*end<=self.logical_length).ok_or(Error::Budget)?;
        if length>self.limits.max_batch_bytes{return Err(Error::Budget);}
        let first=self.ends.partition_point(|&v|v<=offset);
        if length==0{return Ok(first..first);}
        let last=self.ends.partition_point(|&v|v<end)+1;
        if last-first>self.limits.max_jobs{return Err(Error::Budget);}
        let (mut packed,mut decoded)=(0usize,0usize);
        for r in &self.blocks[first..last]{
            packed=packed.checked_add(r.packed_len).ok_or(Error::Budget)?;
            decoded=decoded.checked_add(r.decoded_len).ok_or(Error::Budget)?;
        }
        if packed>self.limits.max_batch_bytes.min(64*1024*1024)||
            decoded>self.limits.max_batch_bytes{return Err(Error::Budget);}
        Ok(first..last)
    }
    /// Read a bounded range of ordinary data via the current Controller.
    /// Its existing verification, cache and resource policies remain in force.
    pub fn read(&mut self,controller:&mut Controller<'_>,offset:u64,length:usize,pressure:bool)
        ->Result<Vec<u8>,Error>{
        let range=self.block_range(offset,length)?;
        if range.is_empty(){return Ok(Vec::new());}
        let first=range.start;
        let blocks=controller.read_file_copies(&mut self.copies,&self.blocks[range],pressure)?;
        let end=offset+length as u64;
        let mut output=Vec::with_capacity(length);
        for (i,bytes) in blocks.iter().enumerate(){
            let ordinal=first+i;
            let base=if ordinal==0{0}else{self.ends[ordinal-1]};
            let block_end=self.ends[ordinal];
            if bytes.len() as u64!=block_end-base{return Err(Error::Integrity);}
            let start=(offset.max(base)-base)as usize;
            let stop=(end.min(block_end)-base)as usize;
            output.extend_from_slice(&bytes[start..stop]);
        }
        if output.len()!=length{return Err(Error::Io(io::Error::other("incomplete prepared read")));}
        Ok(output)
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use crate::{disk_cache::key,source_catalog::SourceCatalog};
    use std::{fs,sync::atomic::{AtomicU64,Ordering}};
    static NEXT:AtomicU64=AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp{
        fn new()->Self{
            let p=std::env::temp_dir().join(format!("monkey-prepared-file-{}-{}-{}",
                std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
                NEXT.fetch_add(1,Ordering::Relaxed)));
            fs::create_dir(&p).unwrap();Self(p)
        }
    }
    impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
    fn fixture()->(Vec<u8>,FileManifest){
        let first=b"abc";
        let last=b"ordinary compressed sample";
        let packed=zstd::bulk::compress(last,3).unwrap();
        let mut bytes=packed.clone();bytes.extend_from_slice(first);
        let manifest=FileManifest{packed_length:bytes.len()as u64,packed_sha256:key(&bytes),
            logical_length:(first.len()+last.len())as u64,blocks:vec![
                Request{offset:packed.len()as u64,packed_len:first.len(),decoded_len:first.len(),
                    codec:Codec::Raw,packed_sha256:key(first),decoded_sha256:key(first)},
                Request{offset:0,packed_len:packed.len(),decoded_len:last.len(),
                    codec:Codec::Zstd,packed_sha256:key(&packed),decoded_sha256:key(last)},
            ]};
        (bytes,manifest)
    }
    #[test]
    fn prepared_copies_read_logical_ranges_and_reject_bad_candidate(){
        let t=Temp::new();
        let (bytes,_)=fixture();
        let paths:Vec<_>=(0..4).map(|i|t.0.join(format!("copy-{i}"))).collect();
        for path in &paths[..3]{fs::write(path,&bytes).unwrap();}
        fs::write(&paths[3],vec![0;bytes.len()]).unwrap();
        let settings=Settings::default();
        for (count,mode) in [(1,CopyMode::Single),(2,CopyMode::Dual),(4,CopyMode::MultiSource)]{
            let (_,manifest)=fixture();
            let mut p=PreparedFile::prepare(&paths[..count],manifest,settings,2).unwrap();
            assert_eq!(p.mode(),mode);
            assert_eq!(p.rejected().len(),usize::from(count==4));
            assert_eq!(p.block_range(2,5).unwrap(),0..2);
            let mut c=Controller::new(settings,SourceCatalog::new(0),None).unwrap();
            assert_eq!(p.read(&mut c,2,5,false).unwrap(),b"cordi");
            assert_eq!(p.read(&mut c,p.len(),0,false).unwrap(),b"");
            assert!(p.read(&mut c,p.len(),1,false).is_err());
        }
    }
    #[test]
    fn build_manifest_from_independent_original(){
        let t=Temp::new();
        let packed_path=t.0.join("packed");
        let original_path=t.0.join("original");
        let map=t.0.join("manifest");
        let (bytes,expected)=fixture();
        let original=b"abcordinary compressed sample";
        fs::write(&packed_path,&bytes).unwrap();
        fs::write(&original_path,original).unwrap();
        let settings=Settings::default();
        let layout:Vec<_>=expected.blocks.iter().map(|r|BlockLayout{
            offset:r.offset,packed_len:r.packed_len,decoded_len:r.decoded_len,codec:r.codec}).collect();
        let manifest=FileManifest::from_reference(&packed_path,&original_path,key(&bytes),&layout,settings,2).unwrap();
        assert_eq!(manifest.logical_length,original.len() as u64);
        for (a,b) in manifest.blocks.iter().zip(&expected.blocks){
            assert_eq!(a.packed_sha256,b.packed_sha256);
            assert_eq!(a.decoded_sha256,b.decoded_sha256);
        }
        let digest=manifest.create(&map,settings,2).unwrap();
        let loaded=FileManifest::load(&map,digest,settings,2).unwrap();
        let mut p=PreparedFile::prepare(std::slice::from_ref(&packed_path),loaded,settings,2).unwrap();
        let mut c=Controller::new(settings,SourceCatalog::new(0),None).unwrap();
        assert_eq!(p.read(&mut c,0,original.len(),false).unwrap(),original);
        let mut wrong=original.to_vec();wrong[0]^=1;
        fs::write(&original_path,&wrong).unwrap();
        assert!(FileManifest::from_reference(&packed_path,&original_path,key(&bytes),&layout,settings,2).is_err());
        assert_eq!(fs::read(&packed_path).unwrap(),bytes);
        assert_eq!(fs::read(&original_path).unwrap(),wrong);
    }
    #[test]
    fn persisted_manifest_reloads_and_rejects_corruption(){
        let t=Temp::new();
        let map=t.0.join("map");
        let source=t.0.join("source");
        let (bytes,manifest)=fixture();
        fs::write(&source,&bytes).unwrap();
        let settings=Settings::default();
        let digest=manifest.create(&map,settings,2).unwrap();
        assert!(manifest.create(&map,settings,2).is_err());
        assert!(FileManifest::load(&map,digest,settings,1).is_err());
        let loaded=FileManifest::load(&map,digest,settings,2).unwrap();
        let mut prepared=PreparedFile::prepare(&[source],loaded,settings,2).unwrap();
        let mut c=Controller::new(settings,SourceCatalog::new(0),None).unwrap();
        assert_eq!(prepared.read(&mut c,2,5,false).unwrap(),b"cordi");
        let mut damaged=fs::read(&map).unwrap();
        damaged[HEADER_BYTES]^=1;
        fs::write(&map,damaged).unwrap();
        assert!(FileManifest::load(&map,digest,settings,2).is_err());
    }
    #[test]
    fn preparation_checks_geometry_before_io_and_retains_range_verification(){
        let t=Temp::new();let path=t.0.join("copy");
        let (bytes,mut bad)=fixture();
        bad.blocks[0].offset=u64::MAX;
        assert!(matches!(PreparedFile::prepare(std::slice::from_ref(&path),bad,Settings::default(),2),Err(Error::Budget)));
        fs::write(&path,&bytes).unwrap();
        let (_,manifest)=fixture();
        let mut p=PreparedFile::prepare(&[path.clone(),path.clone()],manifest,Settings::default(),2).unwrap();
        assert_eq!(p.mode(),CopyMode::Single);
        assert_eq!(p.rejected().len(),1);
        let mut changed=bytes;changed[0]^=1;fs::write(&path,changed).unwrap();
        let mut c=Controller::new(Settings::default(),SourceCatalog::new(0),None).unwrap();
        assert!(p.read(&mut c,3,1,false).is_err());
    }
}
