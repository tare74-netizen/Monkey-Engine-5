// SPDX-License-Identifier: GPL-3.0-or-later
//! Persistent, paged inventory of ordinary host directory metadata.
//! Not an archive payload map, runtime registration or source identity.
use std::{fs::{self, File, OpenOptions},io::{self, BufWriter, Read, Seek, SeekFrom, Write},path::{Path,PathBuf}};
const MAGIC:&[u8;8]=b"MNKLIB01";
const CREATE_FILES:&[&str]=&["files.idx","files.dat","complete"];
const HEADER:u64=16;
const MAX_RECORD:u64=16384;
const MAX_ITEMS:u64=1_000_000;
fn invalid(s:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidData,s)}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct Entry{pub path:PathBuf,pub bytes:Option<u64>}
pub struct DiskInventory{index:File,data:File,count:u64,data_len:u64}
impl DiskInventory{
    /// Write a new caller-owned directory outside the inventoried sources.
    /// No source files are copied or modified. Publish the completion marker last.
    pub fn save(items:&[crate::library_inventory::Item],dest:&Path)->io::Result<()>{
        if items.len() as u64>MAX_ITEMS{return Err(invalid("inventory count"));}
        let parent=dest.parent().filter(|p|!p.as_os_str().is_empty()).unwrap_or(Path::new(".")).canonicalize()?;
        let name=dest.file_name().ok_or_else(||invalid("destination name"))?;
        let dest=parent.join(name);
        for item in items{
            if item.bytes.is_none() && dest.starts_with(item.path.canonicalize()?){
                return Err(invalid("destination overlaps inventoried directory"));
            }
            if item.path.to_str().is_none_or(|s|s.is_empty()||s.len() as u64>MAX_RECORD-9){
                return Err(invalid("inventory path encoding or length"));
            }
        }
        // Serialize staging and recovery in the destination parent.
        let lock=File::open(&parent)?;lock.try_lock().map_err(io::Error::from)?;
        let pending=crate::atomic_storage::pending_dir(&dest)?;
        match fs::symlink_metadata(&pending){
            Ok(_)=>crate::atomic_storage::remove_known_dir(&pending,CREATE_FILES)?,
            Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
            Err(e)=>return Err(e),
        }
        // Only a legacy directory without a completion marker and containing
        // exclusively inventory files can be an interrupted old save.
        match fs::symlink_metadata(&dest){
            Ok(m) if m.is_dir()=>{
                let files=crate::atomic_storage::known_files(&dest,CREATE_FILES)?;
                if files.iter().any(|p|p.file_name().is_some_and(|n|n=="complete")){
                    return Err(io::Error::new(io::ErrorKind::AlreadyExists,"inventory already exists"));
                }
                // The destination is explicit but may still contain unrelated
                // user files with familiar names. Require an initial inventory
                // signature, or an entirely empty set of files.
                let nonempty=files.iter().try_fold(false,|any,p|Ok::<_,io::Error>(any||fs::metadata(p)?.len()!=0))?;
                if nonempty{
                    let mut prefix=Vec::new();
                    let index=dest.join("files.idx");
                    File::open(index)?.take(MAGIC.len() as u64).read_to_end(&mut prefix)?;
                    if prefix.is_empty()||!MAGIC.starts_with(&prefix){
                        return Err(invalid("ambiguous incomplete inventory; preserve for inspection"));
                    }
                }
                crate::atomic_storage::remove_known_dir(&dest,CREATE_FILES)?;
            }
            Ok(_)=>return Err(invalid("invalid inventory destination")),
            Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
            Err(e)=>return Err(e),
        }
        crate::atomic_storage::publish_dir(&dest,CREATE_FILES,|dest|{
        let mut index=BufWriter::new(OpenOptions::new().write(true).create_new(true).open(dest.join("files.idx"))?);
        let mut data=BufWriter::new(OpenOptions::new().write(true).create_new(true).open(dest.join("files.dat"))?);
        index.write_all(MAGIC)?;
        index.write_all(&(items.len() as u64).to_le_bytes())?;
        let mut offset=0u64;
        for item in items{
            let path=item.path.to_str().ok_or_else(||invalid("path encoding"))?.as_bytes();
            let length=9+path.len() as u64;
            index.write_all(&offset.to_le_bytes())?;
            data.write_all(&[u8::from(item.bytes.is_some())])?;
            data.write_all(&item.bytes.unwrap_or(0).to_le_bytes())?;
            data.write_all(path)?;
            offset=offset.checked_add(length).ok_or_else(||invalid("inventory length"))?;
        }
        index.write_all(&offset.to_le_bytes())?;
        index.flush()?;data.flush()?;
        index.get_ref().sync_all()?;data.get_ref().sync_all()?;
        let mut marker=OpenOptions::new().write(true).create_new(true).open(dest.join("complete"))?;
        marker.write_all(MAGIC)?;marker.sync_all()?;
        Ok(())
        })
    }
    /// Reopen a completed private inventory; do not infer source freshness.
    pub fn open(dest:&Path)->io::Result<Self>{
        if !fs::symlink_metadata(dest)?.is_dir(){return Err(invalid("inventory directory"));}
        for name in CREATE_FILES{
            if !fs::symlink_metadata(dest.join(name))?.is_file(){return Err(invalid("inventory file type"));}
        }
        if fs::metadata(dest.join("complete"))?.len()!=8 || fs::read(dest.join("complete"))?!=MAGIC{
            return Err(invalid("incomplete inventory"));
        }
        let mut index=File::open(dest.join("files.idx"))?;
        let mut header=[0;16];index.read_exact(&mut header)?;
        if &header[..8]!=MAGIC{return Err(invalid("inventory version"));}
        let count=u64::from_le_bytes(header[8..].try_into().unwrap());
        if count>MAX_ITEMS||index.metadata()?.len()!=HEADER+(count+1)*8{
            return Err(invalid("inventory count or length"));
        }
        let data=File::open(dest.join("files.dat"))?;
        let data_len=data.metadata()?.len();
        let mut this=Self{index,data,count,data_len};
        if this.offset(0)?!=0||this.offset(count)?!=data_len{return Err(invalid("inventory bounds"));}
        Ok(this)
    }
    pub fn len(&self)->u64{self.count}
    pub fn is_empty(&self)->bool{self.count==0}
    fn offset(&mut self,n:u64)->io::Result<u64>{
        if n>self.count{return Err(invalid("inventory ordinal"));}
        self.index.seek(SeekFrom::Start(HEADER+n*8))?;
        let mut b=[0;8];self.index.read_exact(&mut b)?;Ok(u64::from_le_bytes(b))
    }
    /// At most 64 records per call; never load the whole inventory.
    pub fn page(&mut self,start:u64,limit:usize)->io::Result<Vec<Entry>>{
        if start>self.count||!(1..=64).contains(&limit){return Err(invalid("inventory page bounds"));}
        let end=(start+limit as u64).min(self.count);
        let mut out=Vec::with_capacity((end-start)as usize);
        let mut first=self.offset(start)?;
        for n in start..end{
            let next=self.offset(n+1)?;
            let length=next.checked_sub(first).filter(|n|(10..=MAX_RECORD).contains(n))
                .ok_or_else(||invalid("record length"))?;
            if next>self.data_len{return Err(invalid("record bounds"));}
            let mut raw=vec![0;length as usize];
            self.data.seek(SeekFrom::Start(first))?;
            self.data.read_exact(&mut raw)?;
            let size=u64::from_le_bytes(raw[1..9].try_into().unwrap());
            let bytes=match raw[0]{0 if size==0=>None,1=>Some(size),_=>return Err(invalid("record kind"))};
            let path=std::str::from_utf8(&raw[9..]).map_err(|_|invalid("record path"))?;
            if path.contains('\0'){return Err(invalid("record path"));}
            out.push(Entry{path:PathBuf::from(path),bytes});
            first=next;
        }
        Ok(out)
    }
}
