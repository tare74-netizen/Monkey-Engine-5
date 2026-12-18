// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only inspection of the documented AMPRZPK1 archive envelope.
//! Checks index layout, CRCs and volume headers for caller-authorized data.
//! Includes bounded offline file-range reads without exposing physical offsets.
//! No mounting, execution or source modification.
//! See tools/legacy_index_probe.py for the existing reference diagnostic.

use crate::{archive_origin::ArchiveOrigin,storage::{FileSource,ReadSource}};
use std::{io,path::Path};

const HEADER:usize=128;
const VOLUME_HEADER:usize=64;
const MAX_INDEX:u64=512*1024*1024;
const MAX_VOLUME:u64=4_294_901_760;

#[derive(Debug,Clone,PartialEq,Eq)]
pub struct VolumeInfo{
    pub bytes:u64,
    pub header_crc32:u32,
}

#[derive(Debug,Clone,PartialEq,Eq)]
pub struct Envelope{
    pub compression_level:u8,
    pub index_bytes:u64,
    pub index_body_crc32:u32,
    pub index_header_crc32:u32,
    pub archive_id:[u8;16],
    pub files:u64,
    pub chunks:u64,
    pub logical_bytes:u64,
    pub packed_bytes:u64,
    pub volumes:Vec<VolumeInfo>,
}

fn invalid(message:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidData,message)}
fn u32_at(b:&[u8],i:usize)->u32{u32::from_le_bytes(b[i..i+4].try_into().unwrap())}
fn u64_at(b:&[u8],i:usize)->u64{u64::from_le_bytes(b[i..i+8].try_into().unwrap())}
fn add(a:u64,b:u64)->io::Result<u64>{a.checked_add(b).ok_or_else(||invalid("table size overflow"))}
fn mul(a:u64,b:u64)->io::Result<u64>{a.checked_mul(b).ok_or_else(||invalid("table size overflow"))}

fn volume_info(path:&Path,id:u32,count:u32,archive_id:&[u8;16],size:u64)->io::Result<VolumeInfo>{
    let (_,info)=open_checked_volume(path,id,count,archive_id,size)?;
    Ok(info)
}
/// Return the same read-only handle whose header and length were checked.
fn open_checked_volume(path:&Path,id:u32,count:u32,archive_id:&[u8;16],size:u64)
    ->io::Result<(FileSource,VolumeInfo)>{
    let mut file=FileSource::open(path)?;
    let info=check_volume_handle(&mut file,id,count,archive_id,size)?;
    Ok((file,info))
}
fn check_volume_handle(file:&mut dyn ReadSource,id:u32,count:u32,archive_id:&[u8;16],size:u64)->io::Result<VolumeInfo>{
    if !(VOLUME_HEADER as u64..=MAX_VOLUME).contains(&size){
        return Err(invalid("volume size outside bounds"));
    }
    if file.len()!=size{return Err(invalid("volume size mismatch"));}
    let mut h=[0;VOLUME_HEADER];
    file.read_exact_at(0,&mut h)?;
    if &h[..8]!=b"AMPRZDT1"||u32_at(&h,8)!=1||u32_at(&h,12)!=64||
        u32_at(&h,16)!=id||u32_at(&h,20)!=count||h[24..40]!=archive_id[..]||
        u64_at(&h,40)!=size-64||h[48..60].iter().any(|b|*b!=0){
        return Err(invalid("incompatible volume header"));
    }
    let expected=u32_at(&h,60);
    h[60..64].fill(0);
    if crc32fast::hash(&h)!=expected{return Err(invalid("volume header CRC mismatch"));}
    file.validate_length()?;
    Ok(VolumeInfo{bytes:size,header_crc32:expected})
}

/// Validate the index envelope and every referenced volume header.
/// The caller must keep the archive stable for the entire inspection.
/// CRC and matching identifiers detect accidental inconsistency; they are
/// not cryptographic authentication. Payload bytes and individual records
/// are not validated by this function.
pub fn inspect(path:&Path)->io::Result<Envelope>{inspect_origin(path,&ArchiveOrigin::Local,false)}
fn inspect_origin(path:&Path,origin:&ArchiveOrigin,index_only:bool)->io::Result<Envelope>{
    let index=if path.is_dir(){path.join("ampr_zstd.index")}else{path.to_path_buf()};
    let mut file=FileSource::open(&index)?;
    let size=file.len();
    if !(HEADER as u64..=MAX_INDEX).contains(&size){return Err(invalid("index size outside bounds"));}
    let mut h=[0;HEADER];
    file.read_exact_at(0,&mut h)?;
    if &h[..8]!=b"AMPRZPK1"||u32_at(&h,8)!=1||u32_at(&h,12)!=128||
        h[16]!=18||!(1..=22).contains(&h[17])||h[18..20]!=[0;2]||
        u64_at(&h,104)!=0||u64_at(&h,120)!=0{
        return Err(invalid("unsupported index header"));
    }
    let count=u32_at(&h,20);
    let files=u64_at(&h,40);
    let chunks=u64_at(&h,48);
    let files_off=u64_at(&h,56);
    let chunks_off=u64_at(&h,64);
    let volumes_off=u64_at(&h,72);
    let strings_off=u64_at(&h,80);
    let strings_len=u64_at(&h,88);
    if count>4096||chunks>u64::from(u32::MAX)||(chunks==0)!=(count==0)||
        files_off!=128||chunks_off!=add(files_off,mul(files,32)?)?||
        volumes_off!=add(chunks_off,mul(chunks,8)?)?||
        strings_off!=add(volumes_off,mul(u64::from(count),8)?)?||
        size!=add(strings_off,strings_len)?{
        return Err(invalid("invalid index table layout"));
    }
    let body_crc=u32_at(&h,112);
    let header_crc=u32_at(&h,116);
    let mut crc_header=h;
    crc_header[112..120].fill(0);
    if crc32fast::hash(&crc_header)!=header_crc{return Err(invalid("index header CRC mismatch"));}
    let mut hasher=crc32fast::Hasher::new();
    let mut buffer=vec![0;1024*1024];
    let mut offset=HEADER as u64;
    while offset<size{
        let n=(size-offset).min(buffer.len()as u64)as usize;
        file.read_exact_at(offset,&mut buffer[..n])?;
        hasher.update(&buffer[..n]);
        offset+=n as u64;
    }
    if hasher.finalize()!=body_crc{return Err(invalid("index body CRC mismatch"));}
    let archive_id:[u8;16]=h[24..40].try_into().unwrap();
    let parent=index.parent().unwrap_or_else(||Path::new("."));
    let mut volumes=Vec::with_capacity(count as usize);
    let mut packed=0u64;
    for id in 0..count{
        let mut bytes=[0;8];
        file.read_exact_at(add(volumes_off,mul(u64::from(id),8)?)?,&mut bytes)?;
        let expected=u64::from_le_bytes(bytes);
        let path=parent.join(format!("ampr_zstd-{id:03}.pak"));
        let info=if index_only{
            if !(VOLUME_HEADER as u64..=MAX_VOLUME).contains(&expected){return Err(invalid("volume size"));}
            VolumeInfo{bytes:expected,header_crc32:0}
        }else if origin.is_network(){
            check_volume_handle(&mut origin.open(&path)?,id,count,&archive_id,expected)?
        }else{volume_info(&path,id,count,&archive_id,expected)?};
        packed=add(packed,expected-64)?;
        volumes.push(info);
    }
    file.validate_length()?;
    Ok(Envelope{compression_level:h[17],index_bytes:size,index_body_crc32:body_crc,
        index_header_crc32:header_crc,archive_id,files,chunks,logical_bytes:u64_at(&h,96),
        packed_bytes:packed,volumes})
}

/// Aggregate result of inspecting ordinary file metadata, without publishing
/// a path list, chunk locations or payload contents.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct FileAudit{
    pub files:u64,
    pub empty_files:u64,
    pub max_directory_depth:usize,
    pub logical_bytes:u64,
}
/// Inspect file-record ordering, names, flags and aggregate logical coverage.
/// Physical chunk records and payload contents remain outside this check.
/// The archive must stay unchanged between envelope and record inspection.
pub fn inspect_file_records(path:&Path)->io::Result<FileAudit>{
    let envelope=inspect(path)?;
    inspect_file_records_with(path,&envelope)
}
fn inspect_file_records_with(path:&Path,envelope:&Envelope)->io::Result<FileAudit>{
    Ok(scan_file_records(path,envelope,None)?.0)
}
#[derive(Clone,Copy)]
struct SelectedFile{length:u64,first:u64,flags:u16}
fn scan_file_records(path:&Path,envelope:&Envelope,wanted:Option<&str>)
    ->io::Result<(FileAudit,Option<SelectedFile>)>{
    let index=index_path(path);
    let mut file=FileSource::open(&index)?;
    scan_open_file_records(&mut file,envelope,wanted)
}
fn scan_open_file_records(file:&mut FileSource,envelope:&Envelope,wanted:Option<&str>)
    ->io::Result<(FileAudit,Option<SelectedFile>)>{
    file.validate_length()?;
    if file.len()!=envelope.index_bytes{return Err(invalid("index length changed"));}
    let mut h=[0;HEADER];file.read_exact_at(0,&mut h)?;
    let mut checked=h;
    checked[112..120].fill(0);
    if crc32fast::hash(&checked)!=envelope.index_header_crc32||
        u32_at(&h,116)!=envelope.index_header_crc32||u32_at(&h,112)!=envelope.index_body_crc32{
        return Err(invalid("index header changed"));
    }
    let strings_off=u64_at(&h,80);
    let strings_len=u64_at(&h,88);
    let mut audit=FileAudit{files:envelope.files,empty_files:0,max_directory_depth:0,logical_bytes:0};
    let mut expected_chunk=0u64;
    let mut expected_path=0u64;
    let mut previous:Option<(u64,Vec<u8>)>=None;
    let mut selected=None;
    let mut record=[0;32];
    let mut name=[0;1024];
    for i in 0..envelope.files{
        file.read_exact_at(add(HEADER as u64,mul(i,32)?)?,&mut record)?;
        let hash=u64_at(&record,0);
        let length=u64_at(&record,8);
        let first=u64::from(u32_at(&record,16));
        let path_off=u64::from(u32_at(&record,20));
        let path_len=u16::from_le_bytes(record[24..26].try_into().unwrap()) as usize;
        let flags=u16::from_le_bytes(record[26..28].try_into().unwrap());
        if path_len==0||path_len>=name.len()||path_off!=expected_path||
            add(path_off,path_len as u64)?>strings_len||flags&!1!=0||u32_at(&record,28)!=0{
            return Err(invalid("invalid file record"));
        }
        let bytes=&mut name[..path_len];
        file.read_exact_at(add(strings_off,path_off)?,bytes)?;
        let text=std::str::from_utf8(bytes).map_err(|_|invalid("invalid path encoding"))?;
        if text.contains(['\0','\\'])||text.split('/').any(|p|p.is_empty()||p=="."||p==".."){
            return Err(invalid("invalid relative path"));
        }
        let actual=bytes.iter().fold(14695981039346656037u64,|h,b|
            (h^u64::from(*b)).wrapping_mul(1099511628211));
        if actual!=hash{return Err(invalid("file name hash mismatch"));}
        if previous.as_ref().is_some_and(|(h,p)|(*h,p.as_slice())>=(hash,&bytes[..])){
            return Err(invalid("unordered or duplicate file record"));
        }
        previous=Some((hash,bytes.to_vec()));
        let count=length/262144+u64::from(!length.is_multiple_of(262144));
        if first!=expected_chunk||add(first,count)?>envelope.chunks{
            return Err(invalid("inconsistent logical file coverage"));
        }
        if wanted==Some(text){selected=Some(SelectedFile{length,first,flags});}
        expected_chunk=add(expected_chunk,count)?;
        expected_path=add(expected_path,path_len as u64)?;
        audit.logical_bytes=add(audit.logical_bytes,length)?;
        audit.empty_files+=u64::from(length==0);
        audit.max_directory_depth=audit.max_directory_depth.max(text.split('/').count()-1);
    }
    if expected_chunk!=envelope.chunks||expected_path!=strings_len||
        audit.logical_bytes!=envelope.logical_bytes{
        return Err(invalid("file record totals mismatch"));
    }
    file.validate_length()?;
    Ok((audit,selected))
}


// The complete initial file audit established strict (hash, name) ordering.
// Reuse that ordering for local immutable archive member lookup.
fn lookup_member(file:&mut FileSource,envelope:&Envelope,wanted:&str)
    ->io::Result<Option<SelectedFile>>{
    if wanted.is_empty()||wanted.len()>=1024||wanted.contains(['\0','\\'])||
        wanted.split('/').any(|p|p.is_empty()||p=="."||p==".."){
        return Ok(None);
    }
    file.validate_length()?;
    let mut h=[0;HEADER];file.read_exact_at(0,&mut h)?;
    let mut checked=h;checked[112..120].fill(0);
    if crc32fast::hash(&checked)!=envelope.index_header_crc32||
        u32_at(&h,116)!=envelope.index_header_crc32||u32_at(&h,112)!=envelope.index_body_crc32{
        return Err(invalid("index header changed"));
    }
    let strings_off=u64_at(&h,80);
    let strings_len=u64_at(&h,88);
    let wanted_hash=wanted.bytes().fold(14695981039346656037u64,|h,b|
        (h^u64::from(b)).wrapping_mul(1099511628211));
    let(mut lo,mut hi)=(0,envelope.files);
    let mut name=[0u8;1024];
    while lo<hi{
        let mid=lo+(hi-lo)/2;
        let mut r=[0;32];file.read_exact_at(add(HEADER as u64,mul(mid,32)?)?,&mut r)?;
        let hash=u64_at(&r,0);
        let order=if hash==wanted_hash{
            let off=u64::from(u32_at(&r,20));
            let n=u16::from_le_bytes(r[24..26].try_into().unwrap())as usize;
            if n==0||n>=name.len()||add(off,n as u64)?>strings_len{
                return Err(invalid("invalid file record name"));
            }
            file.read_exact_at(add(strings_off,off)?,&mut name[..n])?;
            name[..n].cmp(wanted.as_bytes())
        }else{hash.cmp(&wanted_hash)};
        match order{
            std::cmp::Ordering::Less=>lo=mid+1,
            std::cmp::Ordering::Greater=>hi=mid,
            std::cmp::Ordering::Equal=>{
                let length=u64_at(&r,8);
                let first=u64::from(u32_at(&r,16));
                let flags=u16::from_le_bytes(r[26..28].try_into().unwrap());
                let count=length/262144+u64::from(!length.is_multiple_of(262144));
                if add(first,count)?>envelope.chunks||flags&!1!=0||u32_at(&r,28)!=0{
                    return Err(invalid("invalid selected member"));
                }
                file.validate_length()?;
                return Ok(Some(SelectedFile{length,first,flags}));
            }
        }
    }
    file.validate_length()?;
    Ok(None)
}

/// Aggregate structural and optional decode audit. No payloads are returned.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct ChunkAudit{
    pub raw_chunks:u64,
    pub zstd_chunks:u64,
    pub packed_bytes:u64,
    pub logical_bytes:u64,
    /// When enabled, compressed frames are decoded and discarded.
    /// RAW data has no frame checksum and is not authenticated.
    pub decode_checked:bool,
}
fn index_path(path:&Path)->std::path::PathBuf{
    if path.is_dir(){path.join("ampr_zstd.index")}else{path.to_path_buf()}
}
/// Validate physical coverage against the existing format specification.
/// Optional payload audit checks complete checksum-bearing ZSTD frames and
/// expected decoded lengths without extracting files. Source data must stay
/// stable throughout; this is not a content-authentication mechanism.
pub fn audit_chunks(path:&Path,decode:bool)->io::Result<ChunkAudit>{
    Ok(audit_with_summary(path,decode)?.1)
}
/// Read-only structural audit with the already validated envelope.
pub fn audit_with_summary(path:&Path,decode:bool)->io::Result<(Envelope,ChunkAudit)>{
    let envelope=inspect(path)?;
    inspect_file_records_with(path,&envelope)?;
    let report=audit_chunks_with(path,&envelope,decode)?;
    Ok((envelope,report))
}
fn decode_checked_zstd(decoder:&mut crate::decoder::Decoder,input:&[u8],output:&mut[u8])->io::Result<()>{
    crate::decoder::Decoder::check_zstd_frame(input)?;
    decoder.decode_into(crate::decoder::Codec::Zstd,input,output)?;
    Ok(())
}
fn audit_chunks_with(path:&Path,envelope:&Envelope,decode:bool)->io::Result<ChunkAudit>{
    use crate::decoder::{Decoder,Limits};
    const BLOCK:usize=262144;
    let index=index_path(path);
    let parent=index.parent().unwrap_or_else(||Path::new("."));
    let mut file=FileSource::open(&index)?;
    if file.len()!=envelope.index_bytes{return Err(invalid("index length changed"));}
    let mut header=[0;HEADER];file.read_exact_at(0,&mut header)?;
    let mut checked=header;checked[112..120].fill(0);
    if crc32fast::hash(&checked)!=envelope.index_header_crc32||
        u32_at(&header,112)!=envelope.index_body_crc32||
        u32_at(&header,116)!=envelope.index_header_crc32{
        return Err(invalid("index header changed"));
    }
    let chunks_off=u64_at(&header,64);
    let mut decoder=if decode{Some(Decoder::new(Limits{max_input:BLOCK,max_output:BLOCK})?)}else{None};
    let mut packed=vec![0;BLOCK];
    let mut decoded=vec![0;BLOCK];
    let mut open:Option<(usize,FileSource)>=None;
    let mut result=ChunkAudit{raw_chunks:0,zstd_chunks:0,packed_bytes:0,logical_bytes:0,decode_checked:decode};
    let mut volume=0usize;
    let mut expected_offset=64u64;
    let mut number=0u64;
    for i in 0..envelope.files{
        let mut record=[0;32];
        file.read_exact_at(add(HEADER as u64,mul(i,32)?)?,&mut record)?;
        let length=u64_at(&record,8);
        let first=u64::from(u32_at(&record,16));
        let flags=u16::from_le_bytes(record[26..28].try_into().unwrap());
        let count=length/BLOCK as u64+u64::from(!length.is_multiple_of(BLOCK as u64));
        if first!=number||add(first,count)?>envelope.chunks||flags&!1!=0||
            u32_at(&record,28)!=0{return Err(invalid("invalid logical chunk range"));}
        let mut remaining=length;
        for _ in 0..count{
            let mut word=[0;8];file.read_exact_at(add(chunks_off,mul(number,8)?)?,&mut word)?;
            let word=u64::from_le_bytes(word);
            let offset=word&0xffff_ffff;
            let vid=((word>>32)&0xfff) as usize;
            let stored=((word>>44)&0x3ffff)+1;
            let codec=word>>62;
            let output=remaining.min(BLOCK as u64);
            while envelope.volumes.get(volume).is_some_and(|v|expected_offset==v.bytes){
                volume+=1;expected_offset=64;
            }
            let size=envelope.volumes.get(volume).ok_or_else(||invalid("chunk exceeds volume count"))?.bytes;
            if vid!=volume||offset!=expected_offset||add(offset,stored)?>size||
                !((codec==0&&stored==output)||(codec==1&&stored<output&&flags&1==0)){
                return Err(invalid("invalid physical chunk range or codec"));
            }
            if let Some(decoder)=decoder.as_mut(){
                if open.as_ref().is_none_or(|(id,_)|*id!=volume){
                    if let Some((_,old))=open.take(){old.validate_length()?;}
                    let path=parent.join(format!("ampr_zstd-{volume:03}.pak"));
                    let (handle,observed)=open_checked_volume(&path,volume as u32,
                        envelope.volumes.len()as u32,&envelope.archive_id,size)?;
                    if observed!=envelope.volumes[volume]{return Err(invalid("volume header changed"));}
                    open=Some((volume,handle));
                }
                let input=&mut packed[..stored as usize];
                open.as_mut().expect("opened volume").1.read_exact_at(offset,input)?;
                if codec==1{
                    decode_checked_zstd(decoder,input,&mut decoded[..output as usize])?;
                }
            }
            result.raw_chunks+=u64::from(codec==0);
            result.zstd_chunks+=u64::from(codec==1);
            result.packed_bytes=add(result.packed_bytes,stored)?;
            expected_offset=add(expected_offset,stored)?;
            remaining-=output;
            number+=1;
        }
        result.logical_bytes=add(result.logical_bytes,length)?;
    }
    while envelope.volumes.get(volume).is_some_and(|v|expected_offset==v.bytes){
        volume+=1;expected_offset=64;
    }
    if volume!=envelope.volumes.len()||number!=envelope.chunks||
        result.packed_bytes!=envelope.packed_bytes||result.logical_bytes!=envelope.logical_bytes{
        return Err(invalid("chunk coverage totals mismatch"));
    }
    if let Some((_,handle))=open{handle.validate_length()?;}
    file.validate_length()?;
    Ok(result)
}


const OFFLINE_BLOCK:u64=262144;
const OFFLINE_MAX_READ:usize=16*1024*1024;

/// Reusable offline reader for a single explicitly selected ordinary file.
/// Full archive structure is validated at open; later reads reuse the
/// selected metadata, index handle, decoder and scratch buffers.
/// The caller must keep the archive immutable until the reader is dropped.
/// Observed length changes or I/O/decode errors invalidate the session.
/// No mounting, execution, runtime callbacks or source combination.
pub struct OfflineFileReader{
    envelope:Envelope,
    selected:SelectedFile,
    parent:std::path::PathBuf,
    index:FileSource,
    chunks_off:u64,
    decoder:crate::decoder::Decoder,
    packed:Vec<u8>,
    decoded:Vec<u8>,
    volume:Option<(usize,FileSource)>,
    failed:bool,
}

/// Validated ordinary local archive, independent of any selected member.
/// Keeps the original index handle and immutable envelope; no payload cache.
pub struct PreparedArchive{
    index_only:bool,
    origin:ArchiveOrigin,
    envelope:Envelope,
    parent:std::path::PathBuf,
    index:FileSource,
    chunks_off:u64,
}
impl PreparedArchive{
    pub fn open(path:&Path)->io::Result<Self>{Self::open_origin(path,ArchiveOrigin::Local)}
    pub(crate) fn open_origin(path:&Path,origin:ArchiveOrigin)->io::Result<Self>{
        Self::open_mode(path,origin,false)
    }
    pub(crate) fn open_mode(path:&Path,origin:ArchiveOrigin,index_only:bool)->io::Result<Self>{
        let envelope=inspect_origin(path,&origin,index_only)?;
        inspect_file_records_with(path,&envelope)?;
        audit_chunks_with(path,&envelope,false)?;
        let path=index_path(path);
        let parent=path.parent().unwrap_or_else(||Path::new(".")).to_path_buf();
        let mut index=FileSource::open(&path)?;
        if index.len()!=envelope.index_bytes{return Err(invalid("index length changed"));}
        let mut h=[0;HEADER];index.read_exact_at(0,&mut h)?;
        let mut checked=h;checked[112..120].fill(0);
        if crc32fast::hash(&checked)!=envelope.index_header_crc32||
            u32_at(&h,112)!=envelope.index_body_crc32||u32_at(&h,116)!=envelope.index_header_crc32{
            return Err(invalid("index header changed"));
        }
        Ok(Self{index_only,origin,envelope,parent,index,chunks_off:u64_at(&h,64)})
    }
    pub fn summary(&self)->&Envelope{&self.envelope}
    pub(crate) fn index_digest(&mut self)->io::Result<crate::disk_cache::Key>{self.index.sha256()}
    /// All declared volume paths and lengths, including unused volumes.
    pub fn declared_volumes(&self)->Vec<(std::path::PathBuf,u64)>{
        self.envelope.volumes.iter().enumerate().map(|(i,v)|
            (self.parent.join(format!("ampr_zstd-{i:03}.pak")),v.bytes)).collect()
    }
    pub(crate) fn stage_index(&mut self,root:&Path)->io::Result<crate::persistent_index::StagedIndex>{
        let (file,info)=crate::persistent_index::stage(&mut self.index,root)?;
        self.index=file;
        Ok(info)
    }
    /// Bounded logical catalogue page from the already prepared index.
    pub fn member_page(&mut self,start:u64,limit:usize)->io::Result<Vec<crate::offline_archive::ArchiveMember>>{
        use crate::offline_archive::ArchiveMember;
        if !(1..=64).contains(&limit)||start>self.envelope.files{
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"catalogue page bounds"));
        }
        self.index.validate_length()?;
        let mut h=[0;HEADER];self.index.read_exact_at(0,&mut h)?;
        let mut checked=h;checked[112..120].fill(0);
        if crc32fast::hash(&checked)!=self.envelope.index_header_crc32||
            u32_at(&h,112)!=self.envelope.index_body_crc32||u32_at(&h,116)!=self.envelope.index_header_crc32{
            return Err(invalid("index header changed"));
        }
        let strings_off=u64_at(&h,80);let strings_len=u64_at(&h,88);
        let end=start.saturating_add(limit as u64).min(self.envelope.files);
        let mut out=Vec::with_capacity((end-start)as usize);
        for ordinal in start..end{
            let mut r=[0;32];self.index.read_exact_at(add(HEADER as u64,mul(ordinal,32)?)?,&mut r)?;
            let n=u16::from_le_bytes(r[24..26].try_into().unwrap())as usize;
            let off=u64::from(u32_at(&r,20));
            if n==0||n>=1024||add(off,n as u64)?>strings_len{return Err(invalid("invalid catalogue name"));}
            let mut bytes=vec![0;n];self.index.read_exact_at(add(strings_off,off)?,&mut bytes)?;
            let name=String::from_utf8(bytes).map_err(|_|invalid("invalid catalogue encoding"))?;
            let observed=lookup_member(&mut self.index,&self.envelope,&name)?
                .ok_or_else(||invalid("catalogue member changed"))?;
            if observed.length!=u64_at(&r,8)||observed.first!=u64::from(u32_at(&r,16)){
                return Err(invalid("catalogue record changed"));
            }
            out.push(ArchiveMember{ordinal,name,length:observed.length,packed:true});
        }
        self.index.validate_length()?;
        Ok(out)
    }
    /// Read-only metadata lookup using the original validated index.
    pub fn member_length(&mut self,name:&str)->io::Result<Option<u64>>{
        Ok(lookup_member(&mut self.index,&self.envelope,name)?.map(|m|m.length))
    }
    /// Legacy single-volume geometry; a multi-volume member must use
    /// the physical layout API instead of losing its volume identity.
    pub fn member_layout(&mut self,name:&str,record_budget:usize)
        ->io::Result<(std::path::PathBuf,Vec<crate::prepared_file::BlockLayout>)>{
        self.physical_member_layout(name,record_budget)?.into_single_volume()
    }
    /// Logical-order physical extents across all referenced volumes.
    /// Checks geometry and volume headers, not payload identity.
    pub fn physical_member_layout(&mut self,name:&str,record_budget:usize)
        ->io::Result<crate::offline_archive::PhysicalMemberLayout>{
        use crate::{decoder::Codec,prepared_file::BlockLayout,
            offline_archive::{PhysicalBlock,PhysicalVolume,PhysicalMemberLayout}};
        if !(1..=1_000_000).contains(&record_budget){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"invalid record budget"));
        }
        let member=lookup_member(&mut self.index,&self.envelope,name)?
            .ok_or_else(||io::Error::new(io::ErrorKind::NotFound,"archive file not found"))?;
        let count=member.length.div_ceil(OFFLINE_BLOCK);
        if count==0{return Err(io::Error::new(io::ErrorKind::Unsupported,"empty member has no volume"));}
        if count>record_budget as u64{
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"member exceeds record budget"));
        }
        let mut blocks=Vec::with_capacity(count as usize);
        let mut selected=std::collections::BTreeSet::new();
        for block in 0..count{
            let number=add(member.first,block)?;
            if number>=self.envelope.chunks{return Err(invalid("chunk number outside bounds"));}
            let mut word=[0;8];self.index.read_exact_at(add(self.chunks_off,mul(number,8)?)?,&mut word)?;
            let word=u64::from_le_bytes(word);
            let offset=word&0xffff_ffff;
            let volume=((word>>32)&0xfff) as usize;
            let stored=((word>>44)&0x3ffff)+1;
            let codec=word>>62;
            let expected=(member.length-mul(block,OFFLINE_BLOCK)?).min(OFFLINE_BLOCK);
            let info=self.envelope.volumes.get(volume).ok_or_else(||invalid("missing volume"))?;
            if offset<64||add(offset,stored)?>info.bytes||
                !((codec==0&&stored==expected)||(codec==1&&stored<expected&&member.flags&1==0)){
                return Err(invalid("invalid selected chunk"));
            }
            selected.insert(volume);
            blocks.push(PhysicalBlock{ordinal:number,volume:volume as u32,block:BlockLayout{
                offset,packed_len:stored as usize,decoded_len:expected as usize,
                codec:if codec==0{Codec::Raw}else{Codec::Zstd}}});
        }
        let mut volumes=Vec::with_capacity(selected.len());
        for volume in selected{
            let info=&self.envelope.volumes[volume];
            let path=self.parent.join(format!("ampr_zstd-{volume:03}.pak"));
            // The staged remote index and all volume headers were checked
            // when opening the archive. Do not reconnect per catalogue member.
            // Source payload identity is established independently on admission.
            if !self.index_only&&!self.origin.is_network(){
                let (_,observed)=open_checked_volume(&path,volume as u32,
                    self.envelope.volumes.len()as u32,&self.envelope.archive_id,info.bytes)?;
                if &observed!=info{return Err(invalid("volume header changed"));}
            }
            volumes.push(PhysicalVolume{id:volume as u32,path,bytes:info.bytes});
        }
        self.index.validate_length()?;
        Ok(PhysicalMemberLayout{logical_bytes:member.length,volumes,blocks})
    }
    /// Consume the preparation into an ordinary local member reader.
    pub fn open_member(mut self,name:&str)->io::Result<OfflineFileReader>{
        if self.index_only||self.origin.is_network(){return Err(io::Error::new(io::ErrorKind::Unsupported,"network members use the verified controller"));}
        use crate::decoder::{Decoder,Limits};
        let selected=lookup_member(&mut self.index,&self.envelope,name)?
            .ok_or_else(||io::Error::new(io::ErrorKind::NotFound,"archive file not found"))?;
        let block=OFFLINE_BLOCK as usize;
        Ok(OfflineFileReader{envelope:self.envelope,selected,parent:self.parent,
            index:self.index,chunks_off:self.chunks_off,
            decoder:Decoder::new(Limits{max_input:block,max_output:block})?,
            packed:vec![0;block],decoded:vec![0;block],volume:None,failed:false})
    }
}
impl OfflineFileReader{
    pub fn open(path:&Path,name:&str)->io::Result<Self>{
        PreparedArchive::open(path)?.open_member(name)
    }

    /// Select another ordinary member of the same immutable local archive.
    /// Retain the prepared envelope, open index, decoder and scratch buffers.
    /// No new physical coverage audit or payload read is performed.
    pub fn select_member(&mut self,name:&str)->io::Result<()>{
        if self.failed{return Err(io::Error::new(io::ErrorKind::NotConnected,"offline reader requires reopening"));}
        let result=lookup_member(&mut self.index,&self.envelope,name);
        match result{
            Ok(Some(member))=>{self.selected=member;Ok(())}
            Ok(None)=>Err(io::Error::new(io::ErrorKind::NotFound,"archive file not found")),
            Err(e)=>{self.failed=true;self.volume=None;Err(e)}
        }
    }
    pub fn len(&self)->u64{self.selected.length}
    pub fn is_empty(&self)->bool{self.len()==0}
    pub fn failed(&self)->bool{self.failed}

    /// Bad caller ranges do not invalidate an otherwise healthy reader.
    /// Actual read, validation or decode errors require a fresh open.
    pub fn read(&mut self,offset:u64,length:usize)->io::Result<Vec<u8>>{
        let end=self.validate_request(offset,length)?;
        let mut output=vec![0;length];
        self.complete_read(offset,end,&mut output)?;
        Ok(output)
    }
    /// Read into caller-owned scratch. On failure it may contain partial data
    /// and must not be used. The allocating read API returns no partial result.
    pub fn read_into(&mut self,offset:u64,output:&mut[u8])->io::Result<()>{
        let end=self.validate_request(offset,output.len())?;
        self.complete_read(offset,end,output)
    }
    fn validate_request(&self,offset:u64,length:usize)->io::Result<u64>{
        if self.failed{
            return Err(io::Error::new(io::ErrorKind::NotConnected,"offline reader requires reopening"));
        }
        if length>OFFLINE_MAX_READ{
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"read length exceeds offline limit"));
        }
        offset.checked_add(length as u64).filter(|n|*n<=self.selected.length)
            .ok_or_else(||io::Error::new(io::ErrorKind::InvalidInput,"file range outside bounds"))
    }
    fn complete_read(&mut self,offset:u64,end:u64,output:&mut[u8])->io::Result<()>{
        let result=self.read_validated(offset,end,output);
        if result.is_err(){self.failed=true;self.volume=None;}
        result
    }

    fn read_validated(&mut self,offset:u64,end:u64,output:&mut[u8])->io::Result<()>{
        use crate::decoder::Codec;
        self.index.validate_length()?;
        if let Some((_,handle))=&self.volume{handle.validate_length()?;}
        if output.is_empty(){return Ok(());}
        let mut written=0usize;
        for block in offset/OFFLINE_BLOCK..=(end-1)/OFFLINE_BLOCK{
            let number=add(self.selected.first,block)?;
            if number>=self.envelope.chunks{return Err(invalid("chunk number outside bounds"));}
            let mut word=[0;8];self.index.read_exact_at(add(self.chunks_off,mul(number,8)?)?,&mut word)?;
            let word=u64::from_le_bytes(word);
            let physical=word&0xffff_ffff;
            let volume=((word>>32)&0xfff) as usize;
            let stored=((word>>44)&0x3ffff)+1;
            let codec=word>>62;
            let base=mul(block,OFFLINE_BLOCK)?;
            let expected=(self.selected.length-base).min(OFFLINE_BLOCK);
            let info=self.envelope.volumes.get(volume).ok_or_else(||invalid("missing volume"))?;
            if physical<64||add(physical,stored)?>info.bytes||
                !((codec==0&&stored==expected)||(codec==1&&stored<expected&&self.selected.flags&1==0)){
                return Err(invalid("invalid selected chunk"));
            }
            if self.volume.as_ref().is_none_or(|(id,_)|*id!=volume){
                if let Some((_,old))=self.volume.take(){old.validate_length()?;}
                let path=self.parent.join(format!("ampr_zstd-{volume:03}.pak"));
                let (handle,observed)=open_checked_volume(&path,volume as u32,
                    self.envelope.volumes.len()as u32,&self.envelope.archive_id,info.bytes)?;
                if &observed!=info{return Err(invalid("volume header changed"));}
                self.volume=Some((volume,handle));
            }
            let input=&mut self.packed[..stored as usize];
            self.volume.as_mut().expect("opened volume").1.read_exact_at(physical,input)?;
            let bytes=&mut self.decoded[..expected as usize];
            if codec==0{self.decoder.decode_into(Codec::Raw,input,bytes)?;}
            else{decode_checked_zstd(&mut self.decoder,input,bytes)?;}
            let lo=offset.saturating_sub(base)as usize;
            let hi=(end-base).min(expected)as usize;
            let part=&bytes[lo..hi];
            let next=written.checked_add(part.len()).filter(|n|*n<=output.len())
                .ok_or_else(||invalid("range exceeds output"))?;
            output[written..next].copy_from_slice(part);
            written=next;
        }
        if let Some((_,handle))=&self.volume{handle.validate_length()?;}
        self.index.validate_length()?;
        if written!=output.len(){return Err(invalid("incomplete range read"));}
        Ok(())
    }
}

/// Compatibility wrapper for a single bounded offline range read.
/// Repeated reads of one immutable file can use OfflineFileReader instead.
/// RAW chunks have no independent checksum in this format.
pub fn read_file_range(path:&Path,name:&str,offset:u64,length:usize)->io::Result<Vec<u8>>{
    if length>OFFLINE_MAX_READ{
        return Err(io::Error::new(io::ErrorKind::InvalidInput,"read length exceeds offline limit"));
    }
    OfflineFileReader::open(path,name)?.read(offset,length)
}

/// Compare stable, caller-selected archives by exact stored bytes.
/// This reports equality at comparison time; it does not authorize or combine
/// sources, publish a read map, or prove authenticity.
pub fn compare_copies(first:&Path,second:&Path)->io::Result<bool>{
    let a=inspect(first)?;
    let b=inspect(second)?;
    if a!=b{return Ok(false);}
    let ai=index_path(first);
    let bi=index_path(second);
    let ap=ai.parent().unwrap_or_else(||Path::new("."));
    let bp=bi.parent().unwrap_or_else(||Path::new("."));
    let mut left=vec![0;1024*1024];
    let mut right=vec![0;1024*1024];
    let mut equal=|a:&Path,b:&Path,expected:u64|->io::Result<bool>{
        let mut a=FileSource::open(a)?;
        let mut b=FileSource::open(b)?;
        if a.len()!=expected||b.len()!=expected{return Err(invalid("copy length changed"));}
        let mut offset=0;
        while offset<expected{
            let n=(expected-offset).min(left.len()as u64)as usize;
            crate::storage::read_file_pair(&mut a,offset,&mut left[..n],
                &mut b,offset,&mut right[..n])?;
            if left[..n]!=right[..n]{return Ok(false);}
            offset+=n as u64;
        }
        a.validate_length()?;b.validate_length()?;
        Ok(true)
    };
    if !equal(&ai,&bi,a.index_bytes)?{return Ok(false);}
    for (i,v) in a.volumes.iter().enumerate(){
        let name=format!("ampr_zstd-{i:03}.pak");
        if !equal(&ap.join(&name),&bp.join(&name),v.bytes)?{return Ok(false);}
    }
    Ok(true)
}

#[cfg(test)]
mod tests{
    use super::*;
    use std::{fs,path::PathBuf,sync::atomic::{AtomicU64,Ordering}};
    static NEXT:AtomicU64=AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp{
        fn new()->Self{
            let path=std::env::temp_dir().join(format!("monkey-envelope-{}-{}-{}",
                std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
                NEXT.fetch_add(1,Ordering::Relaxed)));
            fs::create_dir(&path).unwrap();Self(path)
        }
    }
    impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
    fn empty_index()->[u8;HEADER]{
        let mut h=[0;HEADER];
        h[..8].copy_from_slice(b"AMPRZPK1");
        h[8..12].copy_from_slice(&1u32.to_le_bytes());
        h[12..16].copy_from_slice(&128u32.to_le_bytes());
        h[16]=18;h[17]=3;
        for i in [56,64,72,80]{h[i..i+8].copy_from_slice(&128u64.to_le_bytes());}
        let crc=crc32fast::hash(&h);
        h[116..120].copy_from_slice(&crc.to_le_bytes());
        h
    }
    #[test]fn empty_envelope_and_invalid_headers(){
        let t=Temp::new();
        let p=t.0.join("ampr_zstd.index");
        let h=empty_index();
        fs::write(&p,h).unwrap();
        let result=inspect(&t.0).unwrap();
        assert_eq!((result.files,result.chunks,result.packed_bytes),(0,0,0));
        assert!(result.volumes.is_empty());
        assert_eq!(audit_chunks(&t.0,false).unwrap(),ChunkAudit{raw_chunks:0,zstd_chunks:0,
            packed_bytes:0,logical_bytes:0,decode_checked:false});
        assert!(audit_chunks(&t.0,true).unwrap().decode_checked);
        let other=Temp::new();
        fs::write(other.0.join("ampr_zstd.index"),h).unwrap();
        assert!(compare_copies(&t.0,&other.0).unwrap());
        assert_eq!(inspect_file_records(&t.0).unwrap(),FileAudit{
            files:0,empty_files:0,max_directory_depth:0,logical_bytes:0});
        let mut damaged=h;damaged[24]^=1;
        fs::write(&p,damaged).unwrap();
        assert!(inspect(&p).is_err());
        let mut damaged=h;damaged[40..48].copy_from_slice(&u64::MAX.to_le_bytes());
        fs::write(&p,damaged).unwrap();
        assert!(inspect(&p).is_err());
        fs::write(&p,&h[..127]).unwrap();
        assert!(inspect(&p).is_err());
    }
    // Entirely synthetic ordinary byte data; no platform files or executables.
    fn synthetic_archive(dir:&Path){
        use std::io::Write;
        let name=b"sample/data.bin";
        let raw=vec![42u8;262144];
        let tail=vec![17u8;8192];
        let mut encoder=zstd::stream::Encoder::new(Vec::new(),3).unwrap();
        encoder.include_checksum(true).unwrap();
        encoder.write_all(&tail).unwrap();
        let compressed=encoder.finish().unwrap();
        assert!(compressed.len()<tail.len());
        let archive_id=[7u8;16];
        let mut sizes=Vec::new();
        for (i,payload) in [raw.as_slice(),compressed.as_slice()].into_iter().enumerate(){
            let mut h=[0u8;64];h[..8].copy_from_slice(b"AMPRZDT1");
            for (at,value) in [(8,1u32),(12,64),(16,i as u32),(20,2)]{
                h[at..at+4].copy_from_slice(&value.to_le_bytes());
            }
            h[24..40].copy_from_slice(&archive_id);
            h[40..48].copy_from_slice(&(payload.len()as u64).to_le_bytes());
            let crc=crc32fast::hash(&h);
            h[60..64].copy_from_slice(&crc.to_le_bytes());
            let mut data=h.to_vec();data.extend_from_slice(payload);
            sizes.push(data.len()as u64);
            fs::write(dir.join(format!("ampr_zstd-{i:03}.pak")),data).unwrap();
        }
        let logical=(raw.len()+tail.len())as u64;
        let mut h=[0u8;128];h[..8].copy_from_slice(b"AMPRZPK1");
        h[8..12].copy_from_slice(&1u32.to_le_bytes());
        h[12..16].copy_from_slice(&128u32.to_le_bytes());
        h[16]=18;h[17]=3;h[20..24].copy_from_slice(&2u32.to_le_bytes());
        h[24..40].copy_from_slice(&archive_id);
        for (at,value) in [(40,1u64),(48,2),(56,128),(64,160),(72,176),(80,192),
            (88,name.len()as u64),(96,logical)]{
            h[at..at+8].copy_from_slice(&value.to_le_bytes());
        }
        let hash=name.iter().fold(14695981039346656037u64,|h,b|
            (h^u64::from(*b)).wrapping_mul(1099511628211));
        let mut record=[0u8;32];
        record[..8].copy_from_slice(&hash.to_le_bytes());
        record[8..16].copy_from_slice(&logical.to_le_bytes());
        record[24..26].copy_from_slice(&(name.len()as u16).to_le_bytes());
        let mut body=record.to_vec();
        let first=64u64|((raw.len()as u64-1)<<44);
        let second=64u64|(1u64<<32)|((compressed.len()as u64-1)<<44)|(1u64<<62);
        body.extend_from_slice(&first.to_le_bytes());
        body.extend_from_slice(&second.to_le_bytes());
        for size in sizes{body.extend_from_slice(&size.to_le_bytes());}
        body.extend_from_slice(name);
        let header_crc=crc32fast::hash(&h);
        h[112..116].copy_from_slice(&crc32fast::hash(&body).to_le_bytes());
        h[116..120].copy_from_slice(&header_crc.to_le_bytes());
        let mut bytes=h.to_vec();bytes.extend_from_slice(&body);
        fs::write(dir.join("ampr_zstd.index"),bytes).unwrap();
    }
    #[test]fn synthetic_multivolume_audit_and_copy_comparison(){
        let a=Temp::new();let b=Temp::new();
        synthetic_archive(&a.0);synthetic_archive(&b.0);
        let info=inspect(&a.0).unwrap();
        assert_eq!((info.files,info.chunks,info.volumes.len()),(1,2,2));
        let records=inspect_file_records(&a.0).unwrap();
        assert_eq!(records.max_directory_depth,1);
        assert_eq!(records.logical_bytes,270336);
        let structural=audit_chunks(&a.0,false).unwrap();
        assert_eq!((structural.raw_chunks,structural.zstd_chunks),(1,1));
        assert_eq!(structural.packed_bytes,info.packed_bytes);
        let decoded=audit_chunks(&a.0,true).unwrap();
        assert_eq!(decoded,ChunkAudit{decode_checked:true,..structural});
        assert!(compare_copies(&a.0,&b.0).unwrap());
        // RAW changes cannot be detected by the envelope or frame checksum.
        let path=b.0.join("ampr_zstd-000.pak");
        let mut bytes=fs::read(&path).unwrap();bytes[64]^=1;fs::write(&path,bytes).unwrap();
        assert!(audit_chunks(&b.0,true).is_ok());
        assert!(!compare_copies(&a.0,&b.0).unwrap());
        // Damage a compressed frame checksum, leaving metadata unchanged.
        let path=b.0.join("ampr_zstd-001.pak");
        let mut bytes=fs::read(&path).unwrap();*bytes.last_mut().unwrap()^=1;
        fs::write(&path,bytes).unwrap();
        assert!(audit_chunks(&b.0,false).is_ok());
        assert!(audit_chunks(&b.0,true).is_err());
    }
    #[test]fn physical_member_layout_preserves_volume_and_logical_order(){
        use crate::{decoder::Codec,offline_archive::PreparedArchive};
        let a=Temp::new();synthetic_archive(&a.0);
        let mut archive=PreparedArchive::open(&a.0).unwrap();
        let layout=archive.physical_member_layout("sample/data.bin",2).unwrap();
        assert_eq!(layout.logical_bytes,270336);
        assert_eq!(layout.volumes.len(),2);
        assert_eq!(layout.volumes[0].path,a.0.join("ampr_zstd-000.pak"));
        assert_eq!(layout.volumes[1].path,a.0.join("ampr_zstd-001.pak"));
        assert_eq!((layout.blocks[0].volume,layout.blocks[0].block.offset,
            layout.blocks[0].block.decoded_len,layout.blocks[0].block.codec),(0,64,262144,Codec::Raw));
        assert_eq!((layout.blocks[1].volume,layout.blocks[1].block.offset,
            layout.blocks[1].block.decoded_len,layout.blocks[1].block.codec),(1,64,8192,Codec::Zstd));
        assert!(archive.physical_member_layout("sample/data.bin",1).is_err());
        assert_eq!(archive.member_layout("sample/data.bin",2).unwrap_err().kind(),io::ErrorKind::Unsupported);
        fs::remove_file(a.0.join("ampr_zstd-001.pak")).unwrap();
        assert!(archive.physical_member_layout("sample/data.bin",2).is_err());
    }
    #[test]fn ordinary_archive_session_selects_physical_geometry(){
        let a=Temp::new();synthetic_archive(&a.0);
        let mut s=crate::offline_archive::ArchiveSession::open(&a.0).unwrap();
        assert!(s.prepare_catalogue(10,1).is_err());
        assert!(s.catalogue_summary().is_none());
        let report=s.prepare_catalogue(10,10).unwrap();
        assert_eq!(report.mapped_files,1);
        assert_eq!(report.block_references,2);
        assert_eq!(report.referenced_volumes,2);
        assert_eq!(report.mapped_logical_bytes,270336);
        let entries=s.page(0,3).unwrap();
        assert_eq!(entries.len(),1);
        assert_eq!(entries[0].name,"sample/data.bin");
        assert_eq!(entries[0].length,270336);
        assert!(entries[0].packed);
        assert!(s.page(1,3).unwrap().is_empty());
        let selected=s.select(0,2).unwrap();
        assert_eq!(selected.layout.as_ref().unwrap().volumes.len(),2);
        assert_eq!(selected.layout.as_ref().unwrap().blocks.len(),2);
        let previous=selected.clone();
        assert!(s.select(1,2).is_err());
        assert_eq!(s.selected(),Some(&previous));
        assert!(s.select(0,1).is_err());
        assert_eq!(s.selected(),Some(&previous));
        assert!(s.select_retaining_sources(1,2).is_err());
        assert_eq!(s.selected(),Some(&previous));
    }
    #[test]fn ordinary_session_shares_existing_controller_cache(){
        use crate::{controller::Controller,source_catalog::SourceCatalog,settings::Settings,storage::{CopyMode,CopyEndpoint},disk_cache::key};
        let a=Temp::new();synthetic_archive(&a.0);
        let mut session=crate::offline_archive::ArchiveSession::open(&a.0).unwrap();
        let layout=session.select(0,2).unwrap().layout.as_ref().unwrap();
        let expected=layout.volumes.iter().map(|v|(v.id,key(&fs::read(&v.path).unwrap()))).collect();
        let extra=layout.volumes.iter().map(|v|{
            let path=a.0.join(format!("replica-{}",v.id));
            fs::copy(&v.path,&path).unwrap();
            (v.id,vec![CopyEndpoint::Local(path)])
        }).collect();
        let settings=Settings::default();
        assert_eq!(session.initialize_selected(&expected,&extra,settings,2).unwrap(),CopyMode::Dual);
        let mut c=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
        c.enable_ram_tiers(1024*1024,2*1024*1024).unwrap();
        c.enable_learning(32,1000).unwrap();
        assert_eq!(session.read_selected(&mut c,262142,4,false).unwrap(),vec![42,42,17,17]);
        let before=c.stats().decoded_ram_hits;
        assert_eq!(session.read_selected(&mut c,262142,4,false).unwrap(),vec![42,42,17,17]);
        assert!(c.stats().decoded_ram_hits>before);
        session.select(0,2).unwrap();
        assert!(session.prepared_mode().is_none());
        assert!(session.read_selected(&mut c,0,1,false).is_err());
    }
    #[test]fn persistent_multivolume_map_from_independent_original(){
        use crate::{multivolume_manifest::MultiVolumeManifest,settings::Settings,disk_cache::key};
        let a=Temp::new();synthetic_archive(&a.0);
        let mut archive=crate::offline_archive::PreparedArchive::open(&a.0).unwrap();
        let layout=archive.physical_member_layout("sample/data.bin",2).unwrap();
        let expected=layout.volumes.iter().map(|v|(v.id,key(&fs::read(&v.path).unwrap()))).collect();
        let original=a.0.join("original.bin");
        let mut data=vec![42u8;262144];data.extend_from_slice(&[17u8;8192]);
        fs::write(&original,&data).unwrap();
        let settings=Settings::default();
        let manifest=MultiVolumeManifest::from_reference(&layout,&original,&expected,settings,2).unwrap();
        assert_eq!(manifest.logical_length,270336);
        assert_eq!(manifest.volumes.len(),2);
        assert_eq!(manifest.blocks[0].volume,0);
        assert_eq!(manifest.blocks[1].volume,1);
        assert_eq!(manifest.blocks[0].request.decoded_sha256,key(&data[..262144]));
        assert_eq!(manifest.blocks[1].request.decoded_sha256,key(&data[262144..]));
        let path=a.0.join("private.map");
        let digest=manifest.create(&path,settings,2).unwrap();
        assert!(manifest.create(&path,settings,2).is_err());
        assert!(MultiVolumeManifest::load(&path,digest,settings,1).is_err());
        let loaded=MultiVolumeManifest::load(&path,digest,settings,2).unwrap();
        assert_eq!(loaded.volumes,manifest.volumes);
        for (a,b) in loaded.blocks.iter().zip(&manifest.blocks){
            assert_eq!(a.volume,b.volume);
            assert_eq!(a.request.offset,b.request.offset);
            assert_eq!(a.request.codec,b.request.codec);
            assert_eq!(a.request.packed_sha256,b.request.packed_sha256);
            assert_eq!(a.request.decoded_sha256,b.request.decoded_sha256);
        }
        let mut wrong=data.clone();wrong[0]^=1;fs::write(&original,&wrong).unwrap();
        assert!(MultiVolumeManifest::from_reference(&layout,&original,&expected,settings,2).is_err());
        let mut bytes=fs::read(&path).unwrap();*bytes.last_mut().unwrap()^=1;fs::write(&path,bytes).unwrap();
        assert!(MultiVolumeManifest::load(&path,digest,settings,2).is_err());
    }
    #[test]fn generic_multivolume_controller_initialization(){
        use crate::{engine_registry::{EngineRegistry,RuntimeInitConfig},multivolume_manifest::MultiVolumeManifest,
            storage::{CopyEndpoint,CopyMode},disk_cache::key};
        let a=Temp::new();synthetic_archive(&a.0);
        let mut archive=crate::offline_archive::PreparedArchive::open(&a.0).unwrap();
        let layout=archive.physical_member_layout("sample/data.bin",2).unwrap();
        let expected=layout.volumes.iter().map(|v|(v.id,key(&fs::read(&v.path).unwrap()))).collect();
        let mut registry=EngineRegistry::initialize(RuntimeInitConfig{
            ram_tiers:Some((1024*1024,2*1024*1024)),..RuntimeInitConfig::default()}).unwrap();
        let manifest=MultiVolumeManifest::from_trusted_volumes(&layout,&expected,registry.settings(),2).unwrap();
        let endpoints=layout.volumes.iter().map(|v|{
            let other=a.0.join(format!("copy-{}",v.id));
            fs::copy(&v.path,&other).unwrap();
            (v.id,vec![CopyEndpoint::Local(v.path.clone()),CopyEndpoint::Local(other)])
        }).collect();
        registry.register_prepared_volumes("ordinary",&endpoints,manifest,2).unwrap();
        let mut engine=registry.build_controller().unwrap();
        assert_eq!(engine.prepared_status("ordinary").unwrap().mode,CopyMode::Dual);
        assert_eq!(engine.read_prepared("ordinary",262142,4,false).unwrap(),vec![42,42,17,17]);
        assert_eq!(engine.read_prepared("ordinary",262142,4,false).unwrap(),vec![42,42,17,17]);
        assert!(engine.status_json().contains("prepared_volumes"));
        assert!(engine.read_prepared("ordinary",270336,1,false).is_err());
    }
    #[test]fn offline_file_ranges_across_volumes_and_codecs(){
        let a=Temp::new();synthetic_archive(&a.0);
        let name="sample/data.bin";
        assert_eq!(read_file_range(&a.0,name,0,3).unwrap(),vec![42;3]);
        assert_eq!(read_file_range(&a.0,name,262142,4).unwrap(),vec![42,42,17,17]);
        assert_eq!(read_file_range(&a.0,name,262144,8192).unwrap(),vec![17;8192]);
        assert!(read_file_range(&a.0,name,270336,0).unwrap().is_empty());
        assert!(read_file_range(&a.0,name,270336,1).is_err());
        assert!(read_file_range(&a.0,name,u64::MAX,2).is_err());
        assert!(read_file_range(&a.0,name,0,usize::MAX).is_err());
        assert_eq!(read_file_range(&a.0,"missing.bin",0,1).unwrap_err().kind(),io::ErrorKind::NotFound);
        let path=a.0.join("ampr_zstd-001.pak");
        let mut bytes=fs::read(&path).unwrap();*bytes.last_mut().unwrap()^=1;
        fs::write(&path,bytes).unwrap();
        assert!(read_file_range(&a.0,name,262142,4).is_err());
    }
    #[test]fn ordinary_member_source_session_and_learning(){
        use crate::{offline_archive::MemberSource,source_catalog::{SourceCatalog,SourceKind},
            read_session::Session,host_workspace::Workspace,banana_maintenance::Maintenance,
            disk_cache::{DiskCache,key},budget_ledger::BudgetLedger};
        let a=Temp::new();synthetic_archive(&a.0);
        let source=MemberSource::open(&a.0,"sample/data.bin",None).unwrap();
        assert_eq!(source.len(),270336);
        let mut sources=SourceCatalog::new(1);
        sources.register("archive".into(),SourceKind::Local,source).unwrap();
        let cache=Maintenance::new(DiskCache::open(&a.0.join("private-cache"),64,16,64).unwrap(),
            BudgetLedger::create(&a.0.join("private-ledger"),64).unwrap());
        let mut workspace=Workspace::new(Session::new(sources,16).unwrap(),cache);
        workspace.enable_learning(8,1).unwrap();
        workspace.select("archive").unwrap();
        let expected=key(&[42,42,17,17]);
        assert_eq!(workspace.read_verified(262142,4,&expected).unwrap(),vec![42,42,17,17]);
        assert_eq!(workspace.learning_evidence(&expected).unwrap().reads,1);
        assert_eq!(workspace.status().cache.remaining_writes,64);
        assert!(!workspace.status().cache.enabled);
        workspace.pause_reads().unwrap();
        assert!(workspace.read(0,1).is_err());
        workspace.resume_reads().unwrap();
        assert_eq!(workspace.read(0,2).unwrap(),vec![42;2]);
        let path=a.0.join("ampr_zstd-001.pak");
        let original=fs::read(&path).unwrap();
        let mut damaged=original.clone();*damaged.last_mut().unwrap()^=1;
        fs::write(&path,damaged).unwrap();
        assert!(workspace.read(262144,1).is_err());
        assert_eq!(workspace.status().session.state,crate::read_session::State::NeedsRecovery);
        fs::write(&path,original).unwrap();
        workspace.recover().unwrap();
        assert_eq!(workspace.read(262144,1).unwrap(),vec![17]);
    }
    #[test]fn common_preparation_and_original_comparison(){
        use crate::offline_archive::{PreparedArchive,Format,compare_member};
        let a=Temp::new();synthetic_archive(&a.0);
        let mut prepared=PreparedArchive::open(&a.0).unwrap();
        assert_eq!(prepared.summary().format,Format::Zstd);
        assert_eq!(prepared.member_length("sample/data.bin").unwrap(),Some(270336));
        let mut reader=prepared.open_member("sample/data.bin",None).unwrap();
        let original=a.0.join("original.bin");
        let mut expected=vec![42;262144];expected.extend_from_slice(&[17;8192]);
        fs::write(&original,&expected).unwrap();
        let report=compare_member(&mut reader,&original,65536).unwrap();
        assert_eq!(report.bytes,270336);assert_eq!(report.windows,5);
        expected[262144]^=1;fs::write(&original,&expected).unwrap();
        let err=compare_member(&mut reader,&original,65536).unwrap_err();
        assert_eq!(err.kind(),io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("262144"));
        assert!(!reader.failed());
        assert!(compare_member(&mut reader,&original,0).is_err());
    }
    #[test]fn common_archive_audit_report(){
        use crate::offline_archive::{audit_archive,Format,AuditMode};
        let a=Temp::new();synthetic_archive(&a.0);
        let report=audit_archive(&a.0,AuditMode::Structure).unwrap();
        assert_eq!(report.summary.format,Format::Zstd);
        assert_eq!(report.summary.files,1);
        assert_eq!(report.raw_blocks,1);
        assert_eq!(report.compressed_blocks,1);
        assert_eq!(report.loose_files,0);
        assert!(!report.decode_checked);
        let decoded=audit_archive(&a.0,AuditMode::Decode).unwrap();
        assert!(decoded.decode_checked);
        assert_eq!(decoded.referenced_logical_bytes,270336);
        assert_eq!(decoded.summary,report.summary);
        let path=a.0.join("ampr_zstd-001.pak");
        let mut bytes=fs::read(&path).unwrap();
        *bytes.last_mut().unwrap()^=1;
        fs::write(&path,bytes).unwrap();
        assert!(audit_archive(&a.0,AuditMode::Decode).is_err());
    }
    #[test]fn repeated_packed_member_comparisons(){
        use crate::offline_archive::compare_members;
        let a=Temp::new();synthetic_archive(&a.0);
        let original=a.0.join("original.bin");
        let mut bytes=vec![42;262144];bytes.extend_from_slice(&[17;8192]);
        fs::write(&original,&bytes).unwrap();
        let pairs=[("sample/data.bin",original.as_path());2];
        let reports=compare_members(&a.0,&pairs,65536).unwrap();
        assert_eq!(reports.len(),2);
        assert!(reports.iter().all(|r|r.bytes==270336&&r.windows==5));
        assert!(compare_members(&a.0,&[],65536).is_err());
        let err=compare_members(&a.0,&[pairs[0],("missing.bin",&original)],65536).unwrap_err();
        assert!(err.to_string().contains("item 2"));
        assert_eq!(err.kind(),io::ErrorKind::NotFound);
    }
    #[test]fn preparation_without_member(){
        let a=Temp::new();synthetic_archive(&a.0);
        let mut prepared=PreparedArchive::open(&a.0).unwrap();
        assert_eq!(prepared.summary().files,1);
        assert_eq!(prepared.member_length("missing.bin").unwrap(),None);
        assert_eq!(prepared.member_length("sample/data.bin").unwrap(),Some(270336));
        let mut r=prepared.open_member("sample/data.bin").unwrap();
        assert_eq!(r.read(262142,4).unwrap(),vec![42,42,17,17]);
        let mut scratch=[0;4];r.read_into(262142,&mut scratch).unwrap();
        assert_eq!(scratch,[42,42,17,17]);
        assert!(r.read_into(r.len(),&mut []).is_ok());
        assert!(r.read_into(r.len(),&mut scratch).is_err());
        assert!(!r.failed());
    }
    #[test]fn reusable_offline_reader_and_failure_lifecycle(){
        let a=Temp::new();synthetic_archive(&a.0);
        let mut reader=OfflineFileReader::open(&a.0,"sample/data.bin").unwrap();
        assert_eq!(reader.len(),270336);
        assert!(reader.select_member("missing.bin").is_err());
        assert!(!reader.failed());
        reader.select_member("sample/data.bin").unwrap();
        assert!(reader.select_member("SAMPLE/DATA.BIN").is_err());
        assert!(reader.select_member("../sample/data.bin").is_err());
        assert_eq!(reader.len(),270336);
        assert!(!reader.is_empty());
        assert_eq!(reader.read(262142,4).unwrap(),vec![42,42,17,17]);
        assert_eq!(reader.read(0,8).unwrap(),vec![42;8]);
        assert_eq!(reader.read(262144,8).unwrap(),vec![17;8]);
        assert!(reader.read(reader.len(),1).is_err());
        assert!(!reader.failed());
        assert!(reader.read(reader.len(),0).unwrap().is_empty());
        let path=a.0.join("ampr_zstd-001.pak");
        let mut bytes=fs::read(&path).unwrap();*bytes.last_mut().unwrap()^=1;
        fs::write(&path,bytes).unwrap();
        assert!(reader.read(262144,1).is_err());
        assert!(reader.failed());
        assert_eq!(reader.read(0,1).unwrap_err().kind(),io::ErrorKind::NotConnected);
    }
    #[test]fn synthetic_missing_or_damaged_volume_is_rejected(){
        let a=Temp::new();synthetic_archive(&a.0);
        let path=a.0.join("ampr_zstd-001.pak");
        let mut bytes=fs::read(&path).unwrap();bytes.pop();fs::write(&path,bytes).unwrap();
        assert!(inspect(&a.0).is_err());
        assert!(audit_chunks(&a.0,true).is_err());
        fs::remove_file(path).unwrap();
        assert!(inspect(&a.0).is_err());
    }
    #[test]fn valid_volume_header_and_size_checks(){
        let t=Temp::new();let p=t.0.join("volume");
        let id=[7;16];let mut h=[0;64];
        h[..8].copy_from_slice(b"AMPRZDT1");
        for (i,n) in [(8,1u32),(12,64),(16,0),(20,1)]{h[i..i+4].copy_from_slice(&n.to_le_bytes());}
        h[24..40].copy_from_slice(&id);
        h[40..48].copy_from_slice(&1u64.to_le_bytes());
        let crc=crc32fast::hash(&h);h[60..64].copy_from_slice(&crc.to_le_bytes());
        let mut data=h.to_vec();data.push(0);fs::write(&p,&data).unwrap();
        assert_eq!(volume_info(&p,0,1,&id,65).unwrap().header_crc32,crc);
        let(mut handle,info)=open_checked_volume(&p,0,1,&id,65).unwrap();
        assert_eq!(info.header_crc32,crc);
        let mut payload=[1];handle.read_exact_at(64,&mut payload).unwrap();
        assert_eq!(payload,[0]);drop(handle);
        assert!(volume_info(&p,0,1,&id,64).is_err());
        assert!(volume_info(&p,0,1,&[8;16],65).is_err());
        data[60]^=1;fs::write(&p,&data).unwrap();
        assert!(volume_info(&p,0,1,&id,65).is_err());
    }
}
