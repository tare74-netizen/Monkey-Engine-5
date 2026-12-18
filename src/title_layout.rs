// SPDX-License-Identifier: GPL-3.0-or-later
//! Whole-archive structural comparison of ordinary immutable copies.
//! Reads the complete index, lengths and 64-byte headers, not packed payloads.
//! A match is a candidate for verified reading, not payload authentication.
use crate::{archive_origin::ArchiveOrigin,bananapipe::{Bnp2File,Bnp2Location},disk_cache::Key,
    offline_archive::Summary,storage::{FileSource,ReadSource}};
use std::{io,net::SocketAddrV4,path::{Path,PathBuf}};

#[derive(Debug,Clone)]
struct Volume{
    relative:PathBuf,
    bytes:u64,
    header:[u8;64],
}
#[derive(Debug,Clone)]
pub struct TitleLayout{
    name:PathBuf,
    index_bytes:u64,
    index_digest:Key,
    volumes:Vec<Volume>,
}
fn mismatch()->io::Error{io::Error::new(io::ErrorKind::InvalidData,"archive layout differs")}
fn local_file(root:&Path,relative:&Path)->io::Result<FileSource>{
    let path=root.join(relative);
    let canonical=path.canonicalize()?;
    if !canonical.starts_with(root)||!std::fs::symlink_metadata(&path)?.is_file(){return Err(mismatch());}
    FileSource::open(&canonical)
}
impl TitleLayout{
    pub(crate) fn read(index:&Path,summary:Summary,volumes:&[(PathBuf,u64)])->io::Result<Self>{
        Self::read_origin(index,summary,volumes,&ArchiveOrigin::Local)
    }
    pub(crate) fn read_origin(index:&Path,summary:Summary,volumes:&[(PathBuf,u64)],origin:&ArchiveOrigin)->io::Result<Self>{
        let index=index.canonicalize()?;
        let root=index.parent().ok_or_else(mismatch)?;
        let name=origin.index_name(&index)?.to_path_buf();
        if volumes.len()!=summary.volumes as usize||volumes.len()>4096||
            summary.index_bytes>512*1024*1024{return Err(mismatch());}
        let mut f=FileSource::open(&index)?;
        if f.len()!=summary.index_bytes{return Err(mismatch());}
        let index_digest=f.sha256()?;
        let mut rows=Vec::with_capacity(volumes.len());
        let mut names=std::collections::BTreeSet::new();
        for (path,bytes) in volumes{
            let path=if origin.is_network(){path.clone()}else{path.canonicalize()?};
            let relative=path.strip_prefix(root).map_err(|_|mismatch())?.to_path_buf();
            if !names.insert(relative.clone()){return Err(mismatch());}
            let mut f=origin.open(&path)?;
            if f.len()!=*bytes{return Err(mismatch());}
            let mut header=[0;64];f.read_exact_at(0,&mut header)?;
            f.validate_length()?;
            rows.push(Volume{relative,bytes:*bytes,header});
        }
        Ok(Self{name,index_bytes:summary.index_bytes,index_digest,volumes:rows})
    }
    pub fn volume_count(&self)->usize{self.volumes.len()}
    /// Existing immutable volume names, for the application to distinguish packed
    /// data from ordinary loose files during source preparation.
    pub fn volume_paths(&self)->impl Iterator<Item=&Path>{self.volumes.iter().map(|v|v.relative.as_path())}
    pub fn index_bytes(&self)->u64{self.index_bytes}
    pub fn compare_local(&self,root:&Path)->io::Result<bool>{
        let root=root.canonicalize()?;
        let mut index=local_file(&root,&self.name)?;
        if index.len()!=self.index_bytes||index.sha256()?!=self.index_digest{return Ok(false);}
        for v in &self.volumes{
            let mut f=local_file(&root,&v.relative)?;
            if f.len()!=v.bytes{return Ok(false);}
            let mut h=[0;64];f.read_exact_at(0,&mut h)?;f.validate_length()?;
            if h!=v.header{return Ok(false);}
        }
        Ok(true)
    }
    pub fn compare_network(&self,address:SocketAddrV4,root:&str)->io::Result<bool>{
        fn open(address:SocketAddrV4,root:&str,path:&Path)->io::Result<Bnp2File>{
            let path=path.to_str().ok_or_else(mismatch)?;
            let path=if root.is_empty(){path.to_owned()}else{format!("{root}/{path}")};
            Bnp2File::open(&Bnp2Location::new(address,path)?)
        }
        let mut index=open(address,root,&self.name)?;
        if index.len()!=self.index_bytes||index.sha256()?!=self.index_digest{return Ok(false);}
        for v in &self.volumes{
            let mut f=open(address,root,&v.relative)?;
            if f.len()!=v.bytes{return Ok(false);}
            let mut h=[0;64];f.read_exact_at(0,&mut h)?;
            if h!=v.header{return Ok(false);}
        }
        Ok(true)
    }
}
