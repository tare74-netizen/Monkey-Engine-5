// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only envelope inspection of AMPRPAK4 metadata.
//! Format reference: rc6/ampr-053/crates/ampr-lz4/src/manifest.rs and lib.rs.
//! Offline volume and decode auditing and bounded named-file reads.
//! No mounting, execution or runtime mapping.
use crate::{archive_origin::ArchiveOrigin,storage::{FileSource,ReadSource}};
use std::{io,path::Path};

const HEADER:usize=128;
const MAX_INDEX:u64=512*1024*1024;

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct ManifestSummary{
    pub index_bytes:u64,
    pub files:u64,
    pub chunks:u64,
    pub packs:u32,
    pub packed_files:u64,
    pub loose_files:u64,
    pub logical_bytes:u64,
    pub declared_payload_bytes:u64,
    pub min_block_bytes:Option<u32>,
    pub max_block_bytes:Option<u32>,
    pub body_crc32:u32,
}
fn invalid(s:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidData,s)}
fn u32_at(b:&[u8],i:usize)->u32{u32::from_le_bytes(b[i..i+4].try_into().unwrap())}
fn u64_at(b:&[u8],i:usize)->u64{u64::from_le_bytes(b[i..i+8].try_into().unwrap())}
fn add(a:u64,b:u64)->io::Result<u64>{a.checked_add(b).ok_or_else(||invalid("size overflow"))}
fn mul(a:u64,b:u64)->io::Result<u64>{a.checked_mul(b).ok_or_else(||invalid("size overflow"))}

#[derive(Debug,Clone,Copy,Default,PartialEq,Eq)]
pub struct AuditSummary{
    pub raw_blocks:u64,
    pub lz4_blocks:u64,
    pub stored_bytes:u64,
    pub decoded_bytes:u64,
    pub volumes_checked:u32,
    pub decode_checked:bool,
}
struct PackInfo{
    path:std::path::PathBuf,
    size:u64,
    payload:u64,
    page:u64,
    flags:u32,
}
fn name_at(f:&mut FileSource,base:u64,table_len:u64,off:u64,len:u64)->io::Result<Vec<u8>>{
    if len==0||len>=1024||add(off,len)?>=table_len{
        return Err(invalid("invalid manifest name length"));
    }
    let mut name=vec![0;len as usize+1];
    f.read_exact_at(add(base,off)?,&mut name)?;
    if name.pop()!=Some(0)||name.contains(&0){return Err(invalid("invalid manifest string"));}
    Ok(name)
}
fn safe_relative(name:&[u8])->bool{
    !name.is_empty()&&name.split(|b|*b==b'/').all(|c|
        !c.is_empty()&&c!=b"."&&c!=b".."&&!c.contains(&b'\\')&&!c.contains(&0))
}
fn path_hash(name:&[u8])->u64{
    let h=name.iter().fold(14_695_981_039_346_656_037u64,|h,b|
        (h^u64::from(b.to_ascii_lowercase())).wrapping_mul(1_099_511_628_211));
    if h==0{1}else{h}
}
fn check_volume(path:&Path,id:u32,build:&[u8],flags:u32,size:u64,payload:u64)->io::Result<()>{
    open_checked_volume(path,id,build,flags,size,payload).map(drop)
}
/// Return the validated handle rather than opening the pathname twice.
fn open_checked_volume(path:&Path,id:u32,build:&[u8],flags:u32,size:u64,payload:u64)
    ->io::Result<FileSource>{
    let mut f=FileSource::open(path)?;
    check_volume_handle(&mut f,id,build,flags,size,payload)?;
    Ok(f)
}
fn check_volume_handle(f:&mut dyn ReadSource,id:u32,build:&[u8],flags:u32,size:u64,payload:u64)->io::Result<()>{
    if payload>size{return Err(invalid("LZ4 payload outside volume"));}
    if f.len()!=size{return Err(invalid("LZ4 volume length mismatch"));}
    let mut h=[0;64];f.read_exact_at(0,&mut h)?;
    if &h[..8]!=b"AMPRDAT3"||u32_at(&h,8)!=3||u32_at(&h,12)!=64||
        u32_at(&h,16)!=id||u32_at(&h,20)!=flags||&h[24..40]!=build||
        u64_at(&h,40)!=size-payload||u64_at(&h,48)!=payload||u32_at(&h,60)!=0{
        return Err(invalid("LZ4 volume header mismatch"));
    }
    let crc=u32_at(&h,56);h[56..60].fill(0);
    if crc32fast::hash(&h)!=crc{return Err(invalid("LZ4 volume header CRC mismatch"));}
    f.validate_length()
}
/// Validate the AMPRPAK4 envelope, table sizes, CRCs and numeric metadata.
/// Does not validate names, actual volumes, every physical chunk or payloads.
/// The input must remain immutable during the inspection.
pub fn inspect(path:&Path)->io::Result<ManifestSummary>{
    Ok(inspect_impl(path,None)?.0)
}
/// Audit stable, explicitly selected local archives. Optional decode verifies
/// block decodability and exact output length, discarding the output.
/// Neither raw nor LZ4 block data has an independent checksum here.
pub fn audit(path:&Path,decode:bool)->io::Result<(ManifestSummary,AuditSummary)>{
    let (summary,audit,_)=inspect_impl(path,Some(decode))?;
    Ok((summary,audit))
}
const MAX_READ:usize=16*1024*1024;
#[derive(Clone,Copy)]
struct SelectedFile{
    length:u64,
    first:u64,
    count:u64,
    block:u64,
    flags:u32,
}
struct CheckedArchive{
    index:FileSource,
    chunks_at:u64,
    volumes:Vec<PackInfo>,
    build:[u8;16],
    files:u64,
    strings_at:u64,
    strings_len:u64,
}
/// Bounded one-shot offline read of an explicitly selected packed file.
pub fn read_file_range(path:&Path,name:&str,offset:u64,length:usize)->io::Result<Vec<u8>>{
    if length>MAX_READ{return Err(io::Error::new(io::ErrorKind::InvalidInput,"offline range limit"));}
    OfflineFileReader::open(path,name)?.read(offset,length)
}
fn inspect_impl(path:&Path,audit:Option<bool>)
    ->io::Result<(ManifestSummary,AuditSummary,Option<CheckedArchive>)>{
    inspect_origin(path,audit,&ArchiveOrigin::Local,false)
}
fn inspect_origin(path:&Path,audit:Option<bool>,origin:&ArchiveOrigin,index_only:bool)
    ->io::Result<(ManifestSummary,AuditSummary,Option<CheckedArchive>)>{
    if origin.is_network()&&audit==Some(true){return Err(invalid("remote payload audit uses controller"));}

    use crate::decoder::{Codec,Decoder,Limits};
    let mut f=FileSource::open(path)?;
    let size=f.len();
    if !(HEADER as u64..=MAX_INDEX).contains(&size){
        return Err(invalid("LZ4 manifest size outside bounds"));
    }
    let mut h=[0;HEADER];f.read_exact_at(0,&mut h)?;
    if &h[..8]!=b"AMPRPAK4"||u32_at(&h,8)!=4||u32_at(&h,12)!=128||
        u32_at(&h,16)!=0||u32_at(&h,20)!=0x0102_0304||
        u32_at(&h,60)!=48||u32_at(&h,64)!=12||u32_at(&h,68)!=32||
        u64_at(&h,120)!=0{
        return Err(invalid("unsupported LZ4 manifest header"));
    }
    let files=u64_at(&h,40);
    let chunks=u64_at(&h,48);
    let packs=u32_at(&h,56);
    if files>u64::from(u32::MAX)||chunks>u64::from(u32::MAX)||packs>u32::from(u16::MAX){
        return Err(invalid("manifest record count exceeds format bounds"));
    }
    let files_at=HEADER as u64;
    let chunks_at=add(files_at,mul(files,48)?)?;
    let packs_at=add(chunks_at,mul(chunks,12)?)?;
    let strings_at=add(packs_at,mul(u64::from(packs),32)?)?;
    let strings_len=u64_at(&h,104);
    if u64_at(&h,72)!=files_at||u64_at(&h,80)!=chunks_at||
        u64_at(&h,88)!=packs_at||u64_at(&h,96)!=strings_at||
        add(strings_at,strings_len)?!=size{
        return Err(invalid("manifest table layout mismatch"));
    }
    let body_crc=u32_at(&h,112);
    let header_crc=u32_at(&h,116);
    h[116..120].fill(0);
    if crc32fast::hash(&h)!=header_crc{return Err(invalid("manifest header CRC mismatch"));}
    let mut hasher=crc32fast::Hasher::new();
    let mut buffer=vec![0;1024*1024];
    let mut pos=HEADER as u64;
    while pos<size{
        let n=(size-pos).min(buffer.len()as u64)as usize;
        f.read_exact_at(pos,&mut buffer[..n])?;
        hasher.update(&buffer[..n]);pos+=n as u64;
    }
    if hasher.finalize()!=body_crc{return Err(invalid("manifest body CRC mismatch"));}
    let mut result=ManifestSummary{index_bytes:size,files,chunks,packs,packed_files:0,
        loose_files:0,logical_bytes:0,declared_payload_bytes:0,min_block_bytes:None,
        max_block_bytes:None,body_crc32:body_crc};
    let mut report=AuditSummary{decode_checked:audit==Some(true),..AuditSummary::default()};
    let root=if audit.is_some(){
        Some(std::fs::canonicalize(path.parent().filter(|p|!p.as_os_str().is_empty())
            .unwrap_or_else(||Path::new(".")))?)
    }else{None};
    let mut volumes=Vec::new();
    let mut names=std::collections::BTreeSet::new();
    let mut decoder=if audit==Some(true){
        Some(Decoder::new(Limits{max_input:1<<20,max_output:1<<20})?)
    }else{None};
    let mut input=if decoder.is_some(){vec![0;1<<20]}else{Vec::new()};
    let mut output=if decoder.is_some(){vec![0;1<<20]}else{Vec::new()};
    let mut handle:Option<(usize,FileSource)>=None;
    for i in 0..u64::from(packs){
        let mut r=[0;32];f.read_exact_at(add(packs_at,mul(i,32)?)?,&mut r)?;
        let payload=u64_at(&r,0);let length=u64_at(&r,8);
        let name_off=u64::from(u32_at(&r,16));let name_len=u64::from(u32_at(&r,20));
        let flags=u32_at(&r,24);let page=u64::from(u32_at(&r,28));
        if !page.is_power_of_two()||!(4096..=1048576).contains(&page)||
            flags&!3!=0||flags&2==0||payload>length||length-payload<64||
            !(length-payload).is_multiple_of(page)||!length.is_multiple_of(page)||name_len==0||
            add(name_off,name_len)?>=strings_len{
            return Err(invalid("invalid numeric pack metadata"));
        }
        if let Some(root)=&root{
            let name=name_at(&mut f,strings_at,strings_len,name_off,name_len)?;
            if !safe_relative(&name){return Err(invalid("unsafe pack name"));}
            let name=std::str::from_utf8(&name).map_err(|_|invalid("non-UTF8 pack name"))?;
            let volume=if index_only||origin.is_network(){root.join(name)}else{std::fs::canonicalize(root.join(name))?};
            if !volume.starts_with(root)||!names.insert(volume.clone()){
                return Err(invalid("pack outside archive or duplicate volume"));
            }
            if !index_only{
                if origin.is_network(){check_volume_handle(&mut origin.open(&volume)?,i as u32,&h[24..40],flags,length,payload)?;}
                else{check_volume(&volume,i as u32,&h[24..40],flags,length,payload)?;}
                report.volumes_checked+=1;
            }
            volumes.push(PackInfo{path:volume,size:length,payload,page,flags});
        }
        result.declared_payload_bytes=add(result.declared_payload_bytes,payload)?;
    }
    // Bound repeated references as well as the size of the chunk table.
    // Allow limited aliasing without permitting a quadratic traversal.
    let mut referenced_blocks=0u64;
    let mut referenced_bytes=0u64;
    for i in 0..files{
        let mut r=[0;48];f.read_exact_at(add(files_at,mul(i,48)?)?,&mut r)?;
        let length=u64_at(&r,8);
        let first=u64::from(u32_at(&r,24));let count=u64::from(u32_at(&r,28));
        let name_off=u64::from(u32_at(&r,32));let name_len=u64::from(u32_at(&r,36));
        let flags=u32_at(&r,40);let shift=r[44];let class=r[45];
        if r[46..48]!=[0;2]||flags&!0x1f!=0||name_len==0||
            add(name_off,name_len)?>=strings_len{
            return Err(invalid("invalid numeric file metadata"));
        }
        if audit.is_some(){
            let name=name_at(&mut f,strings_at,strings_len,name_off,name_len)?;
            if name.len()<=6||!name[..6].eq_ignore_ascii_case(b"/app0/")||
                !safe_relative(&name[6..])||path_hash(&name)!=u64_at(&r,0){
                return Err(invalid("invalid logical file name or hash"));
            }

        }
        result.logical_bytes=add(result.logical_bytes,length)?;
        if flags&1==0{
            if flags!=0||first!=0||count!=0||shift!=0||class!=0{
                return Err(invalid("invalid loose record metadata"));
            }
            result.loose_files+=1;
        }else{
            if !(14..=20).contains(&shift)||flags&4!=0&&flags&16!=0||
                add(first,count)?>chunks{
                return Err(invalid("invalid packed record geometry"));
            }
            let block=1u64<<shift;
            if count!=length/block+u64::from(!length.is_multiple_of(block)){
                return Err(invalid("incorrect logical chunk count"));
            }
            if audit.is_some(){
                referenced_blocks=add(referenced_blocks,count)?;
                referenced_bytes=add(referenced_bytes,length)?;
                check_audit_work(chunks,referenced_blocks,referenced_bytes)?;
                for local in 0..count{
                    let chunk=checked_chunk(&mut f,chunks_at,&volumes,
                        SelectedFile{length,first,count,block,flags},local)?;
                    let (id,off,stored,raw,codec)=(chunk.id,chunk.offset,
                        chunk.stored as u64,chunk.raw as u64,chunk.codec);
                    let vol=&volumes[id];
                    if let Some(decoder)=decoder.as_mut(){
                        if handle.as_ref().is_none_or(|(old,_)|*old!=id){
                            if let Some((_,old))=handle.take(){old.validate_length()?;}
                            let file=open_checked_volume(&vol.path,id as u32,&h[24..40],
                                vol.flags,vol.size,vol.payload)?;
                            handle=Some((id,file));
                        }
                        let bytes=&mut input[..stored as usize];
                        handle.as_mut().expect("opened pack").1.read_exact_at(off,bytes)?;
                        decoder.decode_into(if codec==0{Codec::Raw}else{Codec::Lz4Block},
                            bytes,&mut output[..raw as usize])?;
                    }
                    report.raw_blocks+=u64::from(codec==0);
                    report.lz4_blocks+=u64::from(codec==1);
                    report.stored_bytes=add(report.stored_bytes,stored)?;
                    report.decoded_bytes=add(report.decoded_bytes,raw)?;
                }
            }
            result.packed_files+=1;
            let block=block as u32;
            result.min_block_bytes=Some(result.min_block_bytes.map_or(block,|v|v.min(block)));
            result.max_block_bytes=Some(result.max_block_bytes.map_or(block,|v|v.max(block)));
        }
    }
    if let Some((_,file))=handle{file.validate_length()?;}
    f.validate_length()?;
    let prepared=audit.map(|_|CheckedArchive{index:f,chunks_at,
        volumes,build:h[24..40].try_into().expect("fixed build id"),
        files,strings_at,strings_len});
    Ok((result,report,prepared))
}


// Conservative local audit policy, not a format restriction or proof of
// uniqueness. Count logical references, including aliases, before traversal.
fn check_audit_work(chunks:u64,references:u64,logical_bytes:u64)->io::Result<()>{
    const MAX_REFERENCED_BYTES:u64=16*1024*1024*1024*1024;
    if references>chunks.saturating_mul(4)||logical_bytes>MAX_REFERENCED_BYTES{
        return Err(io::Error::new(io::ErrorKind::InvalidInput,"LZ4 audit aggregate work limit"));
    }
    Ok(())
}

// Shared numeric record validation for ordinary offline audits and reads.
struct Chunk{ id:usize,offset:u64,stored:usize,raw:usize,codec:u32 }
fn checked_chunk(index:&mut FileSource,chunks_at:u64,volumes:&[PackInfo],
    file:SelectedFile,local:u64)->io::Result<Chunk>{
    if local>=file.count{return Err(invalid("logical block outside bounds"));}
    let mut r=[0;12];
    index.read_exact_at(add(chunks_at,mul(add(file.first,local)?,12)?)?,&mut r)?;
    let loc=u64_at(&r,0);let desc=u32_at(&r,8);
    let offset=loc&((1u64<<48)-1);
    let id=(loc>>48)as usize;
    let stored=u64::from((desc&0x000f_ffff)+1);
    let codec=(desc>>20)&3;let cf=(desc>>22)&0xff;
    let vol=volumes.get(id).ok_or_else(||invalid("chunk refers to absent pack"))?;
    let raw=file.length.checked_sub(mul(local,file.block)?)
        .ok_or_else(||invalid("logical block outside file"))?.min(file.block);
    let end=add(offset,stored)?;
    let contained=cf&4!=0;let aligned=cf&8!=0;let streaming=cf&2!=0;
    let page=vol.page;let payload_start=vol.size-vol.payload;
    if raw==0||desc&0xc000_0000!=0||cf&!0x0f!=0||codec>1||
        stored>file.block||codec==0&&stored!=raw||
        file.flags&2!=0&&codec!=0||streaming!=(file.flags&4!=0)||
        offset<payload_start||end>vol.size||!offset.is_multiple_of(64)||
        contained&&(stored>page||offset/page!=(end-1)/page)||
        aligned&&(!offset.is_multiple_of(page)||stored<=page&&!contained)||
        !streaming&&((stored<=page&&!contained)||(stored>page&&!aligned)||
            (codec==0&&stored>=page&&!aligned))||
        offset/page*page<payload_start||add(end,page-1)?/page*page>vol.size{
        return Err(invalid("invalid LZ4 chunk geometry"));
    }
    Ok(Chunk{id,offset,stored:stored as usize,raw:raw as usize,codec})
}
// Search the original already audited file table on the retained handle.
// No second index is allocated. Only a selected ordinary member is returned.
impl CheckedArchive{
    fn lookup(&mut self,wanted:&[u8])->io::Result<Option<SelectedFile>>{
        self.index.validate_length()?;
        if wanted.len()>=1018{return Ok(None);}
        let mut full=b"/app0/".to_vec();full.extend_from_slice(wanted);
        let wanted_hash=path_hash(&full);
        let mut selected=None;
        for i in 0..self.files{
            let mut r=[0;48];
            self.index.read_exact_at(add(HEADER as u64,mul(i,48)?)?,&mut r)?;
            // Initial audit checked every stored name hash. Read string data
            // only for candidates; still compare full names for collisions.
            if u64_at(&r,0)!=wanted_hash{continue;}
            let name=name_at(&mut self.index,self.strings_at,self.strings_len,
                u64::from(u32_at(&r,32)),u64::from(u32_at(&r,36)))?;
            if name.len()<=6||!name[..6].eq_ignore_ascii_case(b"/app0/")||
                path_hash(&name)!=u64_at(&r,0)||!safe_relative(&name[6..]){
                return Err(invalid("invalid logical file name or hash"));
            }
            if !name[6..].eq_ignore_ascii_case(wanted){continue;}
            if selected.is_some(){return Err(invalid("ambiguous archive file name"));}
            let length=u64_at(&r,8);
            let first=u64::from(u32_at(&r,24));let count=u64::from(u32_at(&r,28));
            let flags=u32_at(&r,40);let shift=r[44];
            if flags&1==0{
                selected=Some(SelectedFile{length,first:0,count:0,block:0,flags});
            }else{
                if !(14..=20).contains(&shift){return Err(invalid("invalid block size"));}
                let block=1u64<<shift;
                if count!=length/block+u64::from(!length.is_multiple_of(block)){
                    return Err(invalid("incorrect logical chunk count"));
                }
                selected=Some(SelectedFile{length,first,count,block,flags});
            }
        }
        self.index.validate_length()?;
        Ok(selected)
    }
}
struct PackedRead{
    archive:CheckedArchive,
    member:SelectedFile,
    decoder:crate::decoder::Decoder,
    input:Vec<u8>,
    output:Vec<u8>,
    handle:Option<(usize,FileSource)>,
}
impl PackedRead{
    fn read_into(&mut self,offset:u64,end:u64,bytes:&mut[u8])->io::Result<()>{
        use crate::decoder::Codec;
        self.archive.index.validate_length()?;
        if let Some((_,f))=&self.handle{f.validate_length()?;}
        if bytes.is_empty(){return Ok(());}
        let selected=self.member;
        let mut written=0usize;
        for local in offset/selected.block..=(end-1)/selected.block{
            let chunk=checked_chunk(&mut self.archive.index,self.archive.chunks_at,
                &self.archive.volumes,selected,local)?;
            let vol=&self.archive.volumes[chunk.id];
            if self.handle.as_ref().is_none_or(|(id,_)|*id!=chunk.id){
                if let Some((_,old))=self.handle.take(){old.validate_length()?;}
                let file=open_checked_volume(&vol.path,chunk.id as u32,&self.archive.build,
                    vol.flags,vol.size,vol.payload)?;
                self.handle=Some((chunk.id,file));
            }
            let input=&mut self.input[..chunk.stored];
            self.handle.as_mut().expect("opened pack").1.read_exact_at(chunk.offset,input)?;
            let output=&mut self.output[..chunk.raw];
            self.decoder.decode_into(if chunk.codec==0{Codec::Raw}else{Codec::Lz4Block},input,output)?;
            let base=mul(local,selected.block)?;
            let lo=offset.saturating_sub(base)as usize;
            let hi=(end-base).min(chunk.raw as u64)as usize;
            let part=&output[lo..hi];
            let next=written.checked_add(part.len()).filter(|n|*n<=bytes.len())
                .ok_or_else(||invalid("range exceeds output"))?;
            bytes[written..next].copy_from_slice(part);
            written=next;
        }
        if let Some((_,file))=&self.handle{file.validate_length()?;}
        self.archive.index.validate_length()?;
        if written!=bytes.len(){return Err(invalid("incomplete offline range"));}
        Ok(())
    }
}
enum ReaderData{Packed(Box<PackedRead>),Loose(FileSource)}
/// Reusable offline reader of one ordinary immutable selected archive member.
/// Loose members require a separately selected local file of the declared size.
/// No automatic loose-path lookup, mounting or runtime integration.
pub struct OfflineFileReader{data:ReaderData,length:u64,failed:bool}
/// Validated ordinary local manifest, independent of member selection.
pub struct PreparedArchive{
    index_only:bool,
    origin:ArchiveOrigin,
    summary:ManifestSummary,
    archive:CheckedArchive,
}
impl PreparedArchive{
    pub fn open(path:&Path)->io::Result<Self>{Self::open_origin(path,ArchiveOrigin::Local)}
    pub(crate) fn open_origin(path:&Path,origin:ArchiveOrigin)->io::Result<Self>{
        Self::open_mode(path,origin,false)
    }
    pub(crate) fn open_mode(path:&Path,origin:ArchiveOrigin,index_only:bool)->io::Result<Self>{
        let (summary,_,archive)=inspect_origin(path,Some(false),&origin,index_only)?;
        let archive=archive.ok_or_else(||invalid("missing prepared manifest"))?;
        Ok(Self{index_only,origin,summary,archive})
    }
    pub fn summary(&self)->ManifestSummary{self.summary}
    pub(crate) fn index_digest(&mut self)->io::Result<crate::disk_cache::Key>{self.archive.index.sha256()}
    pub fn declared_volumes(&self)->Vec<(std::path::PathBuf,u64)>{
        self.archive.volumes.iter().map(|v|(v.path.clone(),v.size)).collect()
    }
    pub(crate) fn stage_index(&mut self,root:&Path)->io::Result<crate::persistent_index::StagedIndex>{
        let (file,info)=crate::persistent_index::stage(&mut self.archive.index,root)?;
        self.archive.index=file;
        Ok(info)
    }
    /// Bounded page of the validated logical catalogue; loose records are
    /// represented separately and are never mistaken for packed blocks.
    pub fn member_page(&mut self,start:u64,limit:usize)->io::Result<Vec<crate::offline_archive::ArchiveMember>>{
        use crate::offline_archive::ArchiveMember;
        if !(1..=64).contains(&limit)||start>self.summary.files{
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"catalogue page bounds"));
        }
        let a=&mut self.archive;
        a.index.validate_length()?;
        let end=start.saturating_add(limit as u64).min(a.files);
        let mut out=Vec::with_capacity((end-start)as usize);
        for ordinal in start..end{
            let mut r=[0;48];a.index.read_exact_at(add(HEADER as u64,mul(ordinal,48)?)?,&mut r)?;
            let name=name_at(&mut a.index,a.strings_at,a.strings_len,
                u64::from(u32_at(&r,32)),u64::from(u32_at(&r,36)))?;
            if name.len()<=6||!name[..6].eq_ignore_ascii_case(b"/app0/")||
                !safe_relative(&name[6..])||path_hash(&name)!=u64_at(&r,0){
                return Err(invalid("invalid catalogue name"));
            }
            let name=String::from_utf8(name[6..].to_vec()).map_err(|_|invalid("invalid catalogue encoding"))?;
            out.push(ArchiveMember{ordinal,name,length:u64_at(&r,8),packed:u32_at(&r,40)&1!=0});
        }
        a.index.validate_length()?;
        Ok(out)
    }
    pub fn member_length(&mut self,name:&str)->io::Result<Option<u64>>{
        if !safe_relative(name.as_bytes()){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"invalid member name"));
        }
        Ok(self.archive.lookup(name.as_bytes())?.map(|m|m.length))
    }
    /// Legacy single-volume geometry.
    pub fn member_layout(&mut self,name:&str,record_budget:usize)
        ->io::Result<(std::path::PathBuf,Vec<crate::prepared_file::BlockLayout>)>{
        self.physical_member_layout(name,record_budget)?.into_single_volume()
    }
    /// Logical-order physical extents across all referenced packs.
    /// Loose members remain explicitly separate.
    pub fn physical_member_layout(&mut self,name:&str,record_budget:usize)
        ->io::Result<crate::offline_archive::PhysicalMemberLayout>{
        if !safe_relative(name.as_bytes()){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"invalid member name"));
        }
        let member=self.archive.lookup(name.as_bytes())?
            .ok_or_else(||io::Error::new(io::ErrorKind::NotFound,"archive file not found"))?;
        self.layout_for_member(member,record_budget)
    }
    /// The catalogue traverses already validated records by ordinal rather
    /// than performing a linear name search for each LZ4 entry.
    pub(crate) fn catalogue_member_layout(&mut self,entry:&crate::offline_archive::ArchiveMember,
        record_budget:usize)->io::Result<crate::offline_archive::PhysicalMemberLayout>{
        let a=&mut self.archive;
        if entry.ordinal>=a.files{return Err(invalid("member ordinal outside bounds"));}
        a.index.validate_length()?;
        let mut r=[0;48];
        a.index.read_exact_at(add(HEADER as u64,mul(entry.ordinal,48)?)?,&mut r)?;
        let name=name_at(&mut a.index,a.strings_at,a.strings_len,
            u64::from(u32_at(&r,32)),u64::from(u32_at(&r,36)))?;
        let length=u64_at(&r,8);
        let first=u64::from(u32_at(&r,24));let count=u64::from(u32_at(&r,28));
        let flags=u32_at(&r,40);let shift=r[44];
        if name.len()<=6||!name[..6].eq_ignore_ascii_case(b"/app0/")||
            !safe_relative(&name[6..])||&name[6..]!=entry.name.as_bytes()||
            path_hash(&name)!=u64_at(&r,0)||entry.length!=length||!entry.packed||
            flags&1==0||flags&!0x1f!=0||flags&4!=0&&flags&16!=0||
            r[46..48]!=[0;2]||!(14..=20).contains(&shift){
            return Err(invalid("catalogue member changed"));
        }
        let block=1u64<<shift;
        if count!=length.div_ceil(block){return Err(invalid("incorrect logical chunk count"));}
        self.layout_for_member(SelectedFile{length,first,count,block,flags},record_budget)
    }
    fn layout_for_member(&mut self,member:SelectedFile,record_budget:usize)
        ->io::Result<crate::offline_archive::PhysicalMemberLayout>{
        use crate::{decoder::Codec,prepared_file::BlockLayout,
            offline_archive::{PhysicalBlock,PhysicalVolume,PhysicalMemberLayout}};
        if !(1..=1_000_000).contains(&record_budget){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"invalid record budget"));
        }
        if member.flags&1==0||member.count==0{
            return Err(io::Error::new(io::ErrorKind::Unsupported,"member has no packed blocks"));
        }
        if member.count>record_budget as u64{
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"member exceeds record budget"));
        }
        let mut blocks=Vec::with_capacity(member.count as usize);
        let mut selected=std::collections::BTreeSet::new();
        for local in 0..member.count{
            let c=checked_chunk(&mut self.archive.index,self.archive.chunks_at,
                &self.archive.volumes,member,local)?;
            selected.insert(c.id);
            blocks.push(PhysicalBlock{ordinal:add(member.first,local)?,volume:c.id as u32,block:BlockLayout{
                offset:c.offset,packed_len:c.stored,decoded_len:c.raw,
                codec:if c.codec==0{Codec::Raw}else{Codec::Lz4Block}}});
        }
        let mut volumes=Vec::with_capacity(selected.len());
        for id in selected{
            let vol=&self.archive.volumes[id];
            if !self.index_only&&!self.origin.is_network(){
                check_volume(&vol.path,id as u32,&self.archive.build,vol.flags,vol.size,vol.payload)?;
            }
            volumes.push(PhysicalVolume{id:id as u32,path:vol.path.clone(),bytes:vol.size});
        }
        self.archive.index.validate_length()?;
        Ok(PhysicalMemberLayout{logical_bytes:member.length,volumes,blocks})
    }
    pub fn open_member(mut self,name:&str,loose:Option<&Path>)->io::Result<OfflineFileReader>{
        if self.index_only||self.origin.is_network(){return Err(io::Error::new(io::ErrorKind::Unsupported,"network members use the verified controller"));}
        use crate::decoder::{Decoder,Limits};
        if !safe_relative(name.as_bytes()){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"invalid member name"));
        }
        let member=self.archive.lookup(name.as_bytes())?
            .ok_or_else(||io::Error::new(io::ErrorKind::NotFound,"archive file not found"))?;
        let length=member.length;
        let data=if member.flags&1==0{
            let path=loose.ok_or_else(||io::Error::new(io::ErrorKind::Unsupported,
                "loose member requires explicitly selected file"))?;
            let file=FileSource::open(path)?;
            if file.len()!=length{return Err(invalid("loose member length mismatch"));}
            ReaderData::Loose(file)
        }else{
            if loose.is_some(){return Err(io::Error::new(io::ErrorKind::InvalidInput,"packed member does not need loose file"));}
            let block=member.block as usize;
            ReaderData::Packed(Box::new(PackedRead{archive:self.archive,member,
                decoder:Decoder::new(Limits{max_input:block,max_output:block})?,
                input:vec![0;block],output:vec![0;block],handle:None}))
        };
        Ok(OfflineFileReader{data,length,failed:false})
    }
}
impl OfflineFileReader{
    pub fn open(path:&Path,name:&str)->io::Result<Self>{
        Self::open_with_loose(path,name,None)
    }
    pub fn open_with_loose(path:&Path,name:&str,loose:Option<&Path>)->io::Result<Self>{
        PreparedArchive::open(path)?.open_member(name,loose)
    }
    /// Reuse an already prepared packed archive session for another member.
    /// A separately selected loose file still requires an explicit open.
    pub fn select_member(&mut self,name:&str)->io::Result<()>{
        use crate::decoder::{Decoder,Limits};
        if self.failed{return Err(io::Error::new(io::ErrorKind::NotConnected,"offline reader requires reopening"));}
        if !safe_relative(name.as_bytes()){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"invalid member name"));
        }
        let ReaderData::Packed(reader)=&mut self.data else{
            return Err(io::Error::new(io::ErrorKind::Unsupported,"loose session requires explicit reopen"));
        };
        let member=match reader.archive.lookup(name.as_bytes()){
            Ok(Some(member))=>member,
            Ok(None)=>return Err(io::Error::new(io::ErrorKind::NotFound,"archive file not found")),
            Err(e)=>{self.failed=true;reader.handle=None;return Err(e);}
        };
        if member.flags&1==0{
            return Err(io::Error::new(io::ErrorKind::Unsupported,"loose member requires explicitly selected file"));
        }
        let block=member.block as usize;
        if block!=reader.input.len(){
            let decoder=Decoder::new(Limits{max_input:block,max_output:block})?;
            reader.input.resize(block,0);
            reader.output.resize(block,0);
            reader.decoder=decoder;
        }
        reader.member=member;
        self.length=member.length;
        Ok(())
    }
    pub fn len(&self)->u64{self.length}
    pub fn is_empty(&self)->bool{self.length==0}
    pub fn failed(&self)->bool{self.failed}
    pub fn read(&mut self,offset:u64,length:usize)->io::Result<Vec<u8>>{
        let end=self.validate_request(offset,length)?;
        let mut bytes=vec![0;length];
        self.complete_read(offset,end,&mut bytes)?;
        Ok(bytes)
    }
    /// Caller-owned scratch is unspecified after failure.
    pub fn read_into(&mut self,offset:u64,bytes:&mut[u8])->io::Result<()>{
        let end=self.validate_request(offset,bytes.len())?;
        self.complete_read(offset,end,bytes)
    }
    fn validate_request(&self,offset:u64,length:usize)->io::Result<u64>{
        if self.failed{return Err(io::Error::new(io::ErrorKind::NotConnected,"offline reader requires reopening"));}
        if length>MAX_READ{return Err(io::Error::new(io::ErrorKind::InvalidInput,"offline range limit"));}
        offset.checked_add(length as u64).filter(|n|*n<=self.length)
            .ok_or_else(||io::Error::new(io::ErrorKind::InvalidInput,"file range outside bounds"))
    }
    fn complete_read(&mut self,offset:u64,end:u64,bytes:&mut[u8])->io::Result<()>{
        let result=match &mut self.data{
            ReaderData::Packed(reader)=>reader.read_into(offset,end,bytes),
            ReaderData::Loose(file)=>(||{
                file.validate_length()?;
                crate::storage::read_bounded_into(file,offset,bytes,MAX_READ)?;
                file.validate_length()
            })(),
        };
        if result.is_err(){
            self.failed=true;
            if let ReaderData::Packed(reader)=&mut self.data{reader.handle=None;}
        }
        result
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use std::{fs,path::PathBuf,sync::atomic::{AtomicU64,Ordering}};
    static NEXT:AtomicU64=AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
    fn temp()->Temp{
        let p=std::env::temp_dir().join(format!("monkey-lz4-audit-{}-{}-{}",
            std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
            NEXT.fetch_add(1,Ordering::Relaxed)));
        fs::create_dir(&p).unwrap();Temp(p)
    }
    fn empty()->[u8;128]{
        let mut h=[0;128];h[..8].copy_from_slice(b"AMPRPAK4");
        for (i,n) in [(8,4u32),(12,128),(20,0x0102_0304),(60,48),(64,12),(68,32)]{
            h[i..i+4].copy_from_slice(&n.to_le_bytes());
        }
        for i in [72,80,88,96]{h[i..i+8].copy_from_slice(&128u64.to_le_bytes());}
        let crc=crc32fast::hash(&h);h[116..120].copy_from_slice(&crc.to_le_bytes());h
    }
    fn fixture(dir:&Path)->std::path::PathBuf{
        let name=b"/app0/ordinary.bin\0";
        let pack=b"volume.bin\0";
        let mut h=empty();
        let data=vec![42u8;16384];
        let packed=lz4_flex::block::compress(&data);
        let mut v=vec![0u8;8192];
        v[..8].copy_from_slice(b"AMPRDAT3");
        for (i,n) in [(8,3u32),(12,64),(20,2)]{v[i..i+4].copy_from_slice(&n.to_le_bytes());}
        v[40..48].copy_from_slice(&4096u64.to_le_bytes());
        v[48..56].copy_from_slice(&4096u64.to_le_bytes());
        let crc=crc32fast::hash(&v[..64]);
        v[56..60].copy_from_slice(&crc.to_le_bytes());
        v[4096..4096+packed.len()].copy_from_slice(&packed);
        fs::write(dir.join("volume.bin"),v).unwrap();
        h[40..48].copy_from_slice(&1u64.to_le_bytes());
        h[48..56].copy_from_slice(&1u64.to_le_bytes());
        h[56..60].copy_from_slice(&1u32.to_le_bytes());
        for (i,n) in [(72,128u64),(80,176),(88,188),(96,220),
            (104,(name.len()+pack.len())as u64)]{h[i..i+8].copy_from_slice(&n.to_le_bytes());}
        let mut r=[0u8;48];
        r[..8].copy_from_slice(&path_hash(&name[..name.len()-1]).to_le_bytes());
        r[8..16].copy_from_slice(&16384u64.to_le_bytes());
        r[28..32].copy_from_slice(&1u32.to_le_bytes());
        r[36..40].copy_from_slice(&((name.len()-1)as u32).to_le_bytes());
        r[40..44].copy_from_slice(&1u32.to_le_bytes());r[44]=14;
        let mut body=r.to_vec();
        body.extend_from_slice(&4096u64.to_le_bytes());
        let desc=(packed.len()as u32-1)|(1<<20)|(4<<22);
        body.extend_from_slice(&desc.to_le_bytes());
        let mut p=[0u8;32];
        p[..8].copy_from_slice(&4096u64.to_le_bytes());
        p[8..16].copy_from_slice(&8192u64.to_le_bytes());
        p[16..20].copy_from_slice(&(name.len()as u32).to_le_bytes());
        p[20..24].copy_from_slice(&((pack.len()-1)as u32).to_le_bytes());
        p[24..28].copy_from_slice(&2u32.to_le_bytes());
        p[28..32].copy_from_slice(&4096u32.to_le_bytes());
        body.extend_from_slice(&p);body.extend_from_slice(name);body.extend_from_slice(pack);
        h[112..116].copy_from_slice(&crc32fast::hash(&body).to_le_bytes());
        h[116..120].fill(0);
        let crc=crc32fast::hash(&h);h[116..120].copy_from_slice(&crc.to_le_bytes());
        let path=dir.join("manifest");let mut bytes=h.to_vec();bytes.extend_from_slice(&body);
        fs::write(&path,bytes).unwrap();path
    }
    #[test]fn aggregate_audit_work_is_bounded(){
        assert!(check_audit_work(10,40,1<<30).is_ok());
        assert_eq!(check_audit_work(10,41,1<<30).unwrap_err().kind(),io::ErrorKind::InvalidInput);
        assert!(check_audit_work(0,0,0).is_ok());
        assert!(check_audit_work(1,1,(16u64<<40)+1).is_err());
    }
    #[test]fn local_lz4_volume_and_block_audit(){
        let t=temp();let p=fixture(&t.0);
        let (s,a)=audit(&p,true).unwrap();
        assert_eq!((s.packed_files,s.min_block_bytes),(1,Some(16384)));
        assert_eq!((a.raw_blocks,a.lz4_blocks,a.decoded_bytes,a.volumes_checked),(0,1,16384,1));
        assert!(a.decode_checked);
        let volume=t.0.join("volume.bin");
        let mut checked=open_checked_volume(&volume,0,&[0;16],2,8192,4096).unwrap();
        let mut header=[0;8];checked.read_exact_at(0,&mut header).unwrap();
        assert_eq!(&header,b"AMPRDAT3");drop(checked);
        let mut data=fs::read(&volume).unwrap();data[56]^=1;fs::write(&volume,data).unwrap();
        assert!(audit(&p,false).is_err());
        assert!(inspect(&p).is_ok());
        fs::remove_file(volume).unwrap();assert!(audit(&p,true).is_err());
    }
    #[test]fn physical_lz4_layout_preserves_pack_and_codec(){
        let t=temp();let p=fixture(&t.0);
        let mut archive=crate::offline_archive::PreparedArchive::open(&p).unwrap();
        let layout=archive.physical_member_layout("ordinary.bin",1).unwrap();
        assert_eq!(layout.logical_bytes,16384);
        assert_eq!(layout.volumes.len(),1);
        assert_eq!(layout.volumes[0].id,0);
        assert_eq!(layout.volumes[0].bytes,8192);
        assert_eq!(layout.blocks[0].volume,0);
        assert_eq!(layout.blocks[0].block.offset,4096);
        assert_eq!(layout.blocks[0].block.codec,crate::decoder::Codec::Lz4Block);
        let expected=layout.blocks[0].block;
        let (path,blocks)=archive.member_layout("ordinary.bin",1).unwrap();
        assert_eq!(path,t.0.join("volume.bin"));
        assert_eq!(blocks,vec![expected]);
        assert!(archive.physical_member_layout("ordinary.bin",0).is_err());
    }
    #[test]fn ordinary_lz4_session_catalogue_selection(){
        let t=temp();let p=fixture(&t.0);
        let mut s=crate::offline_archive::ArchiveSession::open(&p).unwrap();
        let report=s.prepare_catalogue(10,10).unwrap();
        assert_eq!(report.mapped_files,1);
        assert_eq!(report.block_references,1);
        assert_eq!(report.mapped_logical_bytes,16384);
        let entries=s.page(0,3).unwrap();
        assert_eq!(entries.len(),1);
        assert_eq!(entries[0].name,"ordinary.bin");
        assert!(entries[0].packed);
        let selected=s.select(0,1).unwrap();
        assert_eq!(selected.layout.as_ref().unwrap().blocks.len(),1);
        assert_eq!(selected.entry.length,16384);
    }
    #[test]fn bounded_offline_lz4_read(){
        let t=temp();let p=fixture(&t.0);
        assert_eq!(read_file_range(&p,"ordinary.bin",23,8192).unwrap(),vec![42;8192]);
        assert_eq!(read_file_range(&p,"ORDINARY.BIN",16383,1).unwrap(),vec![42]);
        assert!(read_file_range(&p,"ordinary.bin",16384,0).unwrap().is_empty());
        assert!(read_file_range(&p,"ordinary.bin",16384,1).is_err());
        assert!(read_file_range(&p,"ordinary.bin",0,usize::MAX).is_err());
        assert!(read_file_range(&p,"../ordinary.bin",0,1).is_err());
        assert_eq!(read_file_range(&p,"missing.bin",0,1).unwrap_err().kind(),io::ErrorKind::NotFound);
    }
    #[test]fn ordinary_lz4_member_source(){
        let t=temp();let p=fixture(&t.0);
        let mut source=crate::offline_archive::MemberSource::open(&p,"ordinary.bin",None).unwrap();
        assert_eq!(source.len(),16384);
        assert!(source.connected());
        let mut out=[0;4];source.read_exact_at(16380,&mut out).unwrap();
        assert_eq!(out,[42;4]);
        assert!(source.read_exact_at(16384,&mut out).is_err());
        assert!(source.connected());
        source.reopen().unwrap();
        source.read_exact_at(0,&mut out).unwrap();assert_eq!(out,[42;4]);
    }
    #[test]fn common_prepared_lz4_original_comparison(){
        use crate::offline_archive::{PreparedArchive,Format,compare_member};
        let t=temp();let p=fixture(&t.0);
        let mut prepared=PreparedArchive::open(&p).unwrap();
        assert_eq!(prepared.summary().format,Format::Lz4);
        assert_eq!(prepared.member_length("ORDINARY.BIN").unwrap(),Some(16384));
        let mut reader=prepared.open_member("ordinary.bin",None).unwrap();
        let original=t.0.join("original.bin");
        fs::write(&original,vec![42;16384]).unwrap();
        let report=compare_member(&mut reader,&original,4096).unwrap();
        assert_eq!(report.bytes,16384);assert_eq!(report.windows,4);
        fs::write(&original,vec![42;16383]).unwrap();
        assert!(compare_member(&mut reader,&original,4096).is_err());
        assert!(!reader.failed());
    }
    #[test]fn common_lz4_audit_report(){
        use crate::offline_archive::{audit_archive,Format,AuditMode};
        let t=temp();let p=fixture(&t.0);
        let report=audit_archive(&p,AuditMode::Structure).unwrap();
        assert_eq!(report.summary.format,Format::Lz4);
        assert_eq!(report.compressed_blocks,1);
        assert_eq!(report.referenced_logical_bytes,16384);
        assert!(!report.decode_checked);
        let decoded=audit_archive(&p,AuditMode::Decode).unwrap();
        assert_eq!(decoded.summary,report.summary);
        assert!(decoded.decode_checked);
    }
    #[test]fn repeated_lz4_packed_member_comparisons(){
        use crate::offline_archive::compare_members;
        let t=temp();let p=fixture(&t.0);
        let original=t.0.join("original.bin");
        fs::write(&original,vec![42;16384]).unwrap();
        let pairs=[("ordinary.bin",original.as_path()),("ORDINARY.BIN",original.as_path())];
        let reports=compare_members(&p,&pairs,4096).unwrap();
        assert_eq!(reports.len(),2);
        assert!(reports.iter().all(|r|r.bytes==16384&&r.windows==4));
    }
    #[test]fn prepare_without_selected_member(){
        let t=temp();let p=fixture(&t.0);
        let mut prepared=PreparedArchive::open(&p).unwrap();
        assert_eq!(prepared.summary().packed_files,1);
        assert_eq!(prepared.member_length("missing.bin").unwrap(),None);
        assert_eq!(prepared.member_length("ORDINARY.BIN").unwrap(),Some(16384));
        let mut reader=prepared.open_member("ordinary.bin",None).unwrap();
        assert_eq!(reader.read(100,4).unwrap(),vec![42;4]);
        let mut scratch=[0;4];reader.read_into(100,&mut scratch).unwrap();
        assert_eq!(scratch,[42;4]);
        assert!(reader.read_into(reader.len(),&mut []).is_ok());
        assert!(reader.read_into(reader.len(),&mut scratch).is_err());
        assert!(!reader.failed());
    }
    #[test]fn reusable_session_and_explicit_loose_member(){
        let t=temp();let p=fixture(&t.0);
        let mut reader=OfflineFileReader::open(&p,"ordinary.bin").unwrap();
        assert_eq!(reader.len(),16384);
        assert!(reader.select_member("missing.bin").is_err());
        assert!(!reader.failed());
        reader.select_member("ORDINARY.BIN").unwrap();
        assert_eq!(reader.read(100,4096).unwrap(),vec![42;4096]);
        assert!(reader.read(16384,1).is_err());
        assert!(!reader.failed());
        assert_eq!(reader.read(16380,4).unwrap(),vec![42;4]);
        let volume=t.0.join("volume.bin");
        let file=fs::OpenOptions::new().write(true).open(volume).unwrap();
        file.set_len(4096).unwrap();
        assert!(reader.read(0,1).is_err());
        assert!(reader.failed());
        assert_eq!(reader.read(0,1).unwrap_err().kind(),io::ErrorKind::NotConnected);

        let name=b"/app0/loose.bin\0";
        let mut h=empty();
        h[40..48].copy_from_slice(&1u64.to_le_bytes());
        for i in [80,88,96]{h[i..i+8].copy_from_slice(&176u64.to_le_bytes());}
        h[104..112].copy_from_slice(&(name.len()as u64).to_le_bytes());
        let mut r=[0u8;48];
        r[..8].copy_from_slice(&path_hash(&name[..name.len()-1]).to_le_bytes());
        r[8..16].copy_from_slice(&3u64.to_le_bytes());
        r[36..40].copy_from_slice(&((name.len()-1)as u32).to_le_bytes());
        let mut body=r.to_vec();body.extend_from_slice(name);
        h[112..116].copy_from_slice(&crc32fast::hash(&body).to_le_bytes());
        h[116..120].fill(0);
        let crc=crc32fast::hash(&h);h[116..120].copy_from_slice(&crc.to_le_bytes());
        let mut bytes=h.to_vec();bytes.extend_from_slice(&body);
        fs::write(&p,bytes).unwrap();
        let direct=t.0.join("loose.bin");fs::write(&direct,b"abc").unwrap();
        let mut session=crate::offline_archive::ArchiveSession::open(&p).unwrap();
        session.prepare_catalogue(64,64).unwrap();session.select(0,64).unwrap();
        let mut controller=crate::controller::Controller::new(crate::settings::Settings::default(),crate::source_catalog::SourceCatalog::new(1),None).unwrap();
        assert!(session.read_selected(&mut controller,0,1,false).is_err());
        session.initialize_selected_loose().unwrap();
        assert_eq!(session.read_selected(&mut controller,1,2,false).unwrap(),b"bc");
        assert_eq!(controller.stats().completed_batches,0);
        fs::write(&direct,b"axc").unwrap();
        assert!(session.read_selected(&mut controller,0,3,false).is_err());
        fs::write(&direct,b"abc").unwrap();
        assert_eq!(session.read_selected(&mut controller,0,3,false).unwrap(),b"abc");
        let loose=t.0.join("explicit.bin");fs::write(&loose,b"abc").unwrap();
        assert!(OfflineFileReader::open(&p,"loose.bin").is_err());
        let mut reader=OfflineFileReader::open_with_loose(&p,"loose.bin",Some(&loose)).unwrap();
        assert_eq!(reader.read(1,2).unwrap(),b"bc");
        let mut scratch=[0;2];reader.read_into(1,&mut scratch).unwrap();
        assert_eq!(&scratch,b"bc");
        fs::write(&loose,b"ab").unwrap();
        assert!(reader.read(0,1).is_err());
        assert!(reader.failed());
    }
    #[test]fn empty_manifest_and_rejection(){
        let t=temp();let p=t.0.join("manifest");
        let h=empty();fs::write(&p,h).unwrap();
        let s=inspect(&p).unwrap();
        assert_eq!((s.files,s.chunks,s.packs,s.logical_bytes),(0,0,0,0));
        assert_eq!(s.min_block_bytes,None);
        let mut bad=h;bad[116]^=1;fs::write(&p,bad).unwrap();assert!(inspect(&p).is_err());
        let mut bad=h;bad[40..48].copy_from_slice(&u64::MAX.to_le_bytes());
        fs::write(&p,bad).unwrap();assert!(inspect(&p).is_err());
        fs::write(&p,&h[..127]).unwrap();assert!(inspect(&p).is_err());
    }
}
