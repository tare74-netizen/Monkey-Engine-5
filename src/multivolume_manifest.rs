// SPDX-License-Identifier: GPL-3.0-or-later
//! Persistent verified geometry for ordinary immutable multi-volume datasets.
//! The caller supplies independent volume fingerprints; an original byte
//! stream may additionally be supplied for independent output comparison.
//! This module does not mount, execute, extract or modify source data.
use crate::{
    controller::{Error,Request},decoder::{Codec,Decoder,Limits},disk_cache::{key,Key},
    extent_inventory::{MAX_EXTENTS,MAX_VOLUMES},offline_archive::PhysicalMemberLayout,
    prepared_file::BlockLayout,settings::Settings,storage::{FileSource,ReadSource,read_bounded_into},
};
use std::{collections::{BTreeMap,BTreeSet},io::Write,path::Path};

const MAGIC:&[u8;8]=b"MNKMUL01";
const HEADER:usize=32;
const VOLUME:usize=44;
const RECORD:usize=93;

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct VolumeDigest{
    pub id:u32,
    pub length:u64,
    pub sha256:Key,
}
#[derive(Debug,Clone)]
pub struct VolumeBlock{
    pub volume:u32,
    pub request:Request,
}
/// Volume IDs, lengths, independent fingerprints and logical-order records.
/// Paths are deliberately excluded; a verified map is portable across copies.
#[derive(Debug,Clone)]
pub struct MultiVolumeManifest{
    pub logical_length:u64,
    pub volumes:Vec<VolumeDigest>,
    pub blocks:Vec<VolumeBlock>,
}
fn bounds(volumes:usize,records:usize,budget:usize)->Result<(),Error>{
    if !(1..=MAX_VOLUMES).contains(&volumes)||budget>MAX_EXTENTS||
        records==0||records>budget{return Err(Error::Budget);}
    Ok(())
}
fn check_block(block:BlockLayout,length:u64,settings:Settings)->Result<(),Error>{
    if block.packed_len==0||block.decoded_len==0||
        block.packed_len>settings.max_block_bytes||block.decoded_len>settings.max_block_bytes||
        block.offset.checked_add(block.packed_len as u64).is_none_or(|end|end>length)||
        (block.codec==Codec::Raw&&block.packed_len!=block.decoded_len){
        return Err(Error::Budget);
    }
    Ok(())
}
fn layout_of(r:&Request)->BlockLayout{
    BlockLayout{offset:r.offset,packed_len:r.packed_len,decoded_len:r.decoded_len,codec:r.codec}
}
fn num(b:&[u8])->u64{u64::from_le_bytes(b.try_into().expect("fixed integer"))}
fn id(b:&[u8])->u32{u32::from_le_bytes(b.try_into().expect("fixed volume id"))}
fn codec_byte(codec:Codec)->u8{
    match codec{Codec::Raw=>0,Codec::Zstd=>1,Codec::Lz4Block=>2,Codec::Lz4Frame=>3}
}
fn read_codec(n:u8)->Result<Codec,Error>{
    match n{0=>Ok(Codec::Raw),1=>Ok(Codec::Zstd),2=>Ok(Codec::Lz4Block),3=>Ok(Codec::Lz4Frame),
        _=>Err(Error::Integrity)}
}
impl MultiVolumeManifest{
    /// Compare each decoded block to an independent original byte stream.
    /// Preflight all geometry, then open only one volume at a time. Each
    /// referenced volume is fingerprinted once for this preparation.
    pub fn from_reference(layout:&PhysicalMemberLayout,original_path:&Path,
        expected:&BTreeMap<u32,Key>,settings:Settings,record_budget:usize)->Result<Self,Error>{
        Self::prepare_layout(layout,Some(original_path),expected,settings,record_budget,None,&crate::archive_origin::ArchiveOrigin::Local,&mut ||Ok(()))
    }
    /// Derive block digests from independently authenticated ordinary volumes.
    /// No unpacked original is necessary. Geometry and source bytes must
    /// remain immutable; this is not an independent output comparison.
    pub fn from_trusted_volumes(layout:&PhysicalMemberLayout,expected:&BTreeMap<u32,Key>,
        settings:Settings,record_budget:usize)->Result<Self,Error>{
        Self::prepare_layout(layout,None,expected,settings,record_budget,None,&crate::archive_origin::ArchiveOrigin::Local,&mut ||Ok(()))
    }
    pub(crate) fn from_volume_proofs(layout:&PhysicalMemberLayout,expected:&BTreeMap<u32,Key>,
        settings:Settings,record_budget:usize,proofs:&BTreeMap<u32,crate::storage::VolumeProof>,
        origin:&crate::archive_origin::ArchiveOrigin)->Result<Self,Error>{
        Self::prepare_layout(layout,None,expected,settings,record_budget,Some(proofs),origin,&mut ||Ok(()))
    }
    /// The application can defer a long first-title preparation as soon as its
    /// authoritative activity guard changes. Existing decoder work is unchanged.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_title_proofs(layout:&PhysicalMemberLayout,expected:&BTreeMap<u32,Key>,
        settings:Settings,record_budget:usize,proofs:&BTreeMap<u32,crate::storage::VolumeProof>,
        origin:&crate::archive_origin::ArchiveOrigin,gate:&mut impl FnMut()->std::io::Result<()>)->Result<Self,Error>{
        Self::prepare_layout(layout,None,expected,settings,record_budget,Some(proofs),origin,gate)
    }
    #[allow(clippy::too_many_arguments)]
    fn prepare_layout(layout:&PhysicalMemberLayout,original_path:Option<&Path>,
        expected:&BTreeMap<u32,Key>,settings:Settings,record_budget:usize,
        proofs:Option<&BTreeMap<u32,crate::storage::VolumeProof>>,origin:&crate::archive_origin::ArchiveOrigin,
        gate:&mut impl FnMut()->std::io::Result<()>)->Result<Self,Error>{
        let settings=settings.validate()?;
        bounds(layout.volumes.len(),layout.blocks.len(),record_budget)?;
        if expected.len()!=layout.volumes.len(){return Err(Error::Integrity);}
        let mut volumes=BTreeMap::new();
        for v in &layout.volumes{
            if v.bytes==0||v.id as usize>=MAX_VOLUMES||volumes.insert(v.id,v).is_some()||
                !expected.contains_key(&v.id){return Err(Error::Integrity);}
        }
        let mut jobs:BTreeMap<u32,Vec<(usize,u64)>>=BTreeMap::new();
        let mut logical=0u64;
        let (mut max_input,mut max_output)=(1usize,1usize);
        for (i,b) in layout.blocks.iter().enumerate(){
            let v=volumes.get(&b.volume).ok_or(Error::Integrity)?;
            check_block(b.block,v.bytes,settings)?;
            jobs.entry(b.volume).or_default().push((i,logical));
            logical=logical.checked_add(b.block.decoded_len as u64).ok_or(Error::Budget)?;
            max_input=max_input.max(b.block.packed_len);
            max_output=max_output.max(b.block.decoded_len);
        }
        if logical!=layout.logical_bytes||jobs.len()!=volumes.len(){return Err(Error::Integrity);}
        let mut original=original_path.map(FileSource::open).transpose()?;
        if original.as_ref().is_some_and(|f|f.len()!=logical){return Err(Error::Integrity);}
        let mut decoder=Decoder::new(Limits{max_input,max_output}).map_err(|_|Error::Integrity)?;
        let mut input=vec![0;max_input];
        let mut decoded=vec![0;max_output];
        let mut reference=vec![0;if original.is_some(){max_output}else{0}];
        let mut output=vec![None;layout.blocks.len()];
        let mut digests=Vec::with_capacity(volumes.len());
        for (volume,entries) in jobs{
            gate()?;
            let info=volumes.get(&volume).ok_or(Error::Integrity)?;
            let digest=*expected.get(&volume).ok_or(Error::Integrity)?;
            let mut file=origin.open(&info.path)?;
            if file.len()!=info.bytes{return Err(Error::Integrity);}
            let proof=if let Some(proofs)=proofs{
                Some(proofs.get(&volume).filter(|p|p.matches(info.bytes,Some(digest))).ok_or(Error::Integrity)?)
            }else{
                if file.sha256()?!=digest{return Err(Error::Integrity);}None
            };
            let mut reader=crate::storage::ProofOrDirect::new(&mut file,proof)?;
            for (i,logical_offset) in entries{
                gate()?;
                let b=layout.blocks[i].block;
                let input=&mut input[..b.packed_len];
                let decoded=&mut decoded[..b.decoded_len];
                reader.read(b.offset,input,settings.max_block_bytes)?;
                decoder.decode_into(b.codec,input,decoded).map_err(|_|Error::Integrity)?;
                if let Some(original)=original.as_mut(){
                    let reference=&mut reference[..b.decoded_len];
                    read_bounded_into(original,logical_offset,reference,settings.max_block_bytes)?;
                    if decoded!=reference{return Err(Error::Integrity);}
                }
                output[i]=Some(VolumeBlock{volume,request:Request{
                    offset:b.offset,packed_len:b.packed_len,decoded_len:b.decoded_len,
                    codec:b.codec,packed_sha256:key(input),decoded_sha256:key(decoded)}});
            }
            file.validate_length()?;
            digests.push(VolumeDigest{id:volume,length:info.bytes,sha256:digest});
        }
        if let Some(original)=original.as_ref(){original.validate_length()?;}
        let blocks=output.into_iter().collect::<Option<Vec<_>>>().ok_or(Error::Integrity)?;
        let manifest=Self{logical_length:logical,volumes:digests,blocks};
        manifest.validate(settings,record_budget)?;
        Ok(manifest)
    }
    /// Validate record counts, volume identities, extent bounds and total
    /// logical length before exposing or persisting metadata.
    pub fn validate(&self,settings:Settings,record_budget:usize)->Result<(),Error>{
        let settings=settings.validate()?;
        bounds(self.volumes.len(),self.blocks.len(),record_budget)?;
        let mut volumes=BTreeMap::new();
        for v in &self.volumes{
            if v.length==0||v.id as usize>=MAX_VOLUMES||volumes.insert(v.id,v.length).is_some(){
                return Err(Error::Integrity);
            }
        }
        let mut used=BTreeSet::new();
        let mut logical=0u64;
        for b in &self.blocks{
            let length=*volumes.get(&b.volume).ok_or(Error::Integrity)?;
            check_block(layout_of(&b.request),length,settings)?;
            logical=logical.checked_add(b.request.decoded_len as u64).ok_or(Error::Budget)?;
            used.insert(b.volume);
        }
        if logical!=self.logical_length||used.len()!=volumes.len(){return Err(Error::Integrity);}
        Ok(())
    }
    /// Create a new map only. Return its fingerprint for independent retention.
    /// No source paths or payload data are written; never overwrite a map.
    pub fn create(&self,path:&Path,settings:Settings,record_budget:usize)->Result<Key,Error>{
        self.validate(settings,record_budget)?;
        let mut bytes=Vec::with_capacity(HEADER+VOLUME*self.volumes.len()+RECORD*self.blocks.len());
        bytes.extend_from_slice(MAGIC);
        for n in [self.logical_length,self.volumes.len()as u64,self.blocks.len()as u64]{
            bytes.extend_from_slice(&n.to_le_bytes());
        }
        for v in &self.volumes{
            bytes.extend_from_slice(&v.id.to_le_bytes());
            bytes.extend_from_slice(&v.length.to_le_bytes());
            bytes.extend_from_slice(&v.sha256);
        }
        for b in &self.blocks{
            bytes.extend_from_slice(&b.volume.to_le_bytes());
            let r=&b.request;
            for n in [r.offset,r.packed_len as u64,r.decoded_len as u64]{
                bytes.extend_from_slice(&n.to_le_bytes());
            }
            bytes.push(codec_byte(r.codec));
            bytes.extend_from_slice(&r.packed_sha256);
            bytes.extend_from_slice(&r.decoded_sha256);
        }
        let digest=key(&bytes);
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
    /// Load only a bounded map matching an independently retained digest.
    /// A valid map does not authenticate any newly attached physical source.
    pub fn load(path:&Path,expected:Key,settings:Settings,record_budget:usize)->Result<Self,Error>{
        let settings=settings.validate()?;
        if record_budget>MAX_EXTENTS{return Err(Error::Budget);}
        if !std::fs::symlink_metadata(path)?.is_file(){return Err(Error::Integrity);}
        let mut file=FileSource::open(path)?;
        let size=usize::try_from(file.len()).map_err(|_|Error::Budget)?;
        if !(HEADER..=HEADER+VOLUME*MAX_VOLUMES+RECORD*record_budget).contains(&size){
            return Err(Error::Budget);
        }
        let mut bytes=vec![0;size];
        file.read_exact_at(0,&mut bytes)?;
        file.validate_length()?;
        if key(&bytes)!=expected||&bytes[..8]!=MAGIC{return Err(Error::Integrity);}
        let vc=usize::try_from(num(&bytes[16..24])).map_err(|_|Error::Budget)?;
        let rc=usize::try_from(num(&bytes[24..32])).map_err(|_|Error::Budget)?;
        bounds(vc,rc,record_budget)?;
        let end=HEADER+VOLUME*vc;
        if size!=end+RECORD*rc{return Err(Error::Budget);}
        let mut volumes=Vec::with_capacity(vc);
        for v in bytes[HEADER..end].as_chunks::<VOLUME>().0{
            volumes.push(VolumeDigest{id:id(&v[..4]),length:num(&v[4..12]),
                sha256:v[12..44].try_into().expect("fixed digest")});
        }
        let mut blocks=Vec::with_capacity(rc);
        for r in bytes[end..].as_chunks::<RECORD>().0{
            blocks.push(VolumeBlock{volume:id(&r[..4]),request:Request{
                offset:num(&r[4..12]),packed_len:usize::try_from(num(&r[12..20])).map_err(|_|Error::Budget)?,
                decoded_len:usize::try_from(num(&r[20..28])).map_err(|_|Error::Budget)?,
                codec:read_codec(r[28])?,packed_sha256:r[29..61].try_into().expect("fixed digest"),
                decoded_sha256:r[61..93].try_into().expect("fixed digest")}});
        }
        let manifest=Self{logical_length:num(&bytes[8..16]),volumes,blocks};
        manifest.validate(settings,record_budget)?;
        Ok(manifest)
    }
}

// Preserve only the proof bytes. Geometry always comes from the current
// index. A candidate is publishable only if the original digest matches.
impl MultiVolumeManifest{
    pub(crate) fn recover_geometry(path:&Path,layout:&PhysicalMemberLayout,expected:Key,
        settings:Settings)->Result<Self,Error>{
        bounds(layout.volumes.len(),layout.blocks.len(),MAX_EXTENTS)?;
        let mut file=FileSource::open(path)?;
        if file.len()!=(HEADER+VOLUME*layout.volumes.len()+RECORD*layout.blocks.len()) as u64{return Err(Error::Integrity);}
        let mut buf=vec![0;file.len() as usize];
        file.read_exact_at(0,&mut buf)?;
        file.validate_length()?;
        buf[..8].copy_from_slice(MAGIC);
        for (dst,n) in buf[8..HEADER].as_chunks_mut::<8>().0.iter_mut().zip([layout.logical_bytes,layout.volumes.len() as u64,layout.blocks.len() as u64]){
            dst.copy_from_slice(&n.to_le_bytes());
        }
        let (vs,rs)=buf[HEADER..].split_at_mut(VOLUME*layout.volumes.len());
        let mut volumes=Vec::new();
        for (v,dst) in layout.volumes.iter().zip(vs.as_chunks_mut::<VOLUME>().0.iter_mut()){
            dst[..4].copy_from_slice(&v.id.to_le_bytes());
            dst[4..12].copy_from_slice(&v.bytes.to_le_bytes());
            volumes.push(VolumeDigest{id:v.id,length:v.bytes,sha256:dst[12..44].try_into().unwrap()});
        }
        let mut blocks=Vec::new();
        for (b,dst) in layout.blocks.iter().zip(rs.as_chunks_mut::<RECORD>().0.iter_mut()){
            let r=&b.block;
            dst[..4].copy_from_slice(&b.volume.to_le_bytes());
            dst[4..12].copy_from_slice(&r.offset.to_le_bytes());
            dst[12..20].copy_from_slice(&(r.packed_len as u64).to_le_bytes());
            dst[20..28].copy_from_slice(&(r.decoded_len as u64).to_le_bytes());
            dst[28]=codec_byte(r.codec);
            blocks.push(VolumeBlock{volume:b.volume,request:Request{offset:r.offset,packed_len:r.packed_len,
                decoded_len:r.decoded_len,codec:r.codec,packed_sha256:dst[29..61].try_into().unwrap(),
                decoded_sha256:dst[61..93].try_into().unwrap()}});
        }
        if key(&buf)!=expected{return Err(Error::Integrity);}
        let map=Self{logical_length:layout.logical_bytes,volumes,blocks};
        map.validate(settings,MAX_EXTENTS)?;
        Ok(map)
    }
}
