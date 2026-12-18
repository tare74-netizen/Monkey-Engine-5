// SPDX-License-Identifier: GPL-3.0-or-later
//! Sparse ordinary-volume cache, inspired by the earlier hybrid-mirror-core.
//! BMIR0002 journals only resident ranges, rather than duplicating the archive
//! block map. The caller owns the cache lock, shared capacity and write ledger.
use crate::disk_cache::{key,Key};
use std::{collections::BTreeMap,fs::{self,File,OpenOptions},
    io::{self,Read,Seek,SeekFrom,Write},path::{Path,PathBuf}};
const MAGIC:&[u8;8]=b"BMIR0002";
const CREATE_FILES:&[&str]=&["mirror.data","mirror.map"];
const HEADER:u64=48;
const RECORD:usize=48;
const MAX_RECORDS:usize=262_144;
const MAX_VOLUMES:usize=512;
const MAX_BLOCK:u32=256*1024;
fn invalid()->io::Error{io::Error::new(io::ErrorKind::InvalidData,"invalid sparse mirror")}
fn regular(path:&Path)->io::Result<()>{
    if !fs::symlink_metadata(path)?.is_file(){return Err(invalid());}Ok(())
}
fn dirname(k:&Key)->String{k.iter().map(|b|format!("{b:02x}")).collect()}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct Location{pub volume:Key,pub volume_len:u64,pub offset:u64}
#[derive(Clone,Copy)]
struct Entry{len:u32,digest:Key}
struct Volume{data:File,map:File,len:u64,entries:BTreeMap<u64,Entry>}
pub struct MirrorPool{root:PathBuf,volumes:BTreeMap<Key,Volume>,used:u64,records:usize,failed:bool}
impl Volume{
    fn open(dir:&Path,id:Key)->io::Result<Self>{
        if !fs::symlink_metadata(dir)?.is_dir(){return Err(invalid());}
        let dp=dir.join("mirror.data");let mp=dir.join("mirror.map");
        regular(&dp)?;regular(&mp)?;
        let data=OpenOptions::new().read(true).write(true).open(dp)?;
        let mut map=OpenOptions::new().read(true).append(true).open(mp)?;
        let size=map.metadata()?.len();
        if !(HEADER..=HEADER+MAX_RECORDS as u64*RECORD as u64).contains(&size){return Err(invalid());}
        let mut h=[0;HEADER as usize];map.read_exact(&mut h)?;
        if &h[..8]!=MAGIC||h[8..40]!=id{return Err(invalid());}
        let len=u64::from_le_bytes(h[40..48].try_into().unwrap());
        if len==0||data.metadata()?.len()!=len{return Err(invalid());}
        let mut v=Self{data,map,len,entries:BTreeMap::new()};
        let complete=(size-HEADER)/RECORD as u64;
        for i in 0..complete{
            let mut r=[0;RECORD];v.map.read_exact(&mut r)?;
            if crc32fast::hash(&r[..44])!=u32::from_le_bytes(r[44..].try_into().unwrap()){
                // Only a damaged final record may be an interrupted publication.
                if i+1!=complete||!(size-HEADER).is_multiple_of(RECORD as u64){return Err(invalid());}
                v.map.set_len(HEADER+i*RECORD as u64)?;v.map.sync_all()?;return Ok(v);
            }
            let at=u64::from_le_bytes(r[..8].try_into().unwrap());
            let e=Entry{len:u32::from_le_bytes(r[8..12].try_into().unwrap()),digest:r[12..44].try_into().unwrap()};
            if !v.free(at,e.len){return Err(invalid());}v.entries.insert(at,e);
        }
        let valid=HEADER+complete*RECORD as u64;
        if size!=valid{v.map.set_len(valid)?;v.map.sync_all()?;}
        Ok(v)
    }
    fn create(dir:&Path,id:Key,len:u64)->io::Result<Self>{
        crate::atomic_storage::publish_dir(dir,CREATE_FILES,|dir|{
        let data=OpenOptions::new().read(true).write(true).create_new(true).open(dir.join("mirror.data"))?;
        data.set_len(len)?;data.sync_all()?;
        let mut map=OpenOptions::new().read(true).append(true).create_new(true).open(dir.join("mirror.map"))?;
        map.write_all(MAGIC)?;map.write_all(&id)?;map.write_all(&len.to_le_bytes())?;map.sync_all()?;
        File::open(dir)?.sync_all()?;
        Ok(Self{data,map,len,entries:BTreeMap::new()})
        })
    }
    fn free(&self,at:u64,len:u32)->bool{
        if len==0||len>MAX_BLOCK||at.checked_add(u64::from(len)).is_none_or(|end|end>self.len){return false;}
        if self.entries.range(..=at).next_back().is_some_and(|(&p,e)|p+u64::from(e.len)>at){return false;}
        self.entries.range(at..).next().is_none_or(|(&p,_)|p>=at+u64::from(len))
    }
}
// The old creator published the directory before its header. Recover only
// an empty directory or a short/missing header with no allocated payload.
fn legacy_incomplete(dir:&Path,id:Key)->io::Result<bool>{
    let files=match crate::atomic_storage::known_files(dir,CREATE_FILES){
        Ok(f)=>f,Err(e) if e.kind()==io::ErrorKind::InvalidData=>return Ok(false),Err(e)=>return Err(e),
    };
    let mut prefix=Vec::from(MAGIC.as_slice());prefix.extend_from_slice(&id);
    for p in files{
        if p.file_name().is_some_and(|n|n=="mirror.map"){
            if !crate::atomic_storage::short_prefix(&p,&prefix,HEADER)?{return Ok(false);}
        }else{
            let m=fs::symlink_metadata(&p)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if m.blocks()!=0{return Ok(false);}
            }
            #[cfg(not(unix))]
            if m.len()!=0{return Ok(false);}
        }
    }
    Ok(true)
}
impl MirrorPool{
    /// Must be held under the existing BananaCache exclusive lock.
    pub(crate) fn open(root:&Path)->io::Result<Self>{
        let mut pool=Self{root:root.to_path_buf(),volumes:BTreeMap::new(),used:0,records:0,failed:false};
        match fs::symlink_metadata(root){
            Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(pool),
            Ok(m) if m.is_dir()=>{},
            Ok(_)=>return Err(invalid()),
            Err(e)=>return Err(e),
        }
        for item in fs::read_dir(root)?{
            let item=item?;
            let name=item.file_name();let name=name.to_str().ok_or_else(invalid)?;
            if name.strip_prefix(".creating-").and_then(crate::inventory::parse_key).is_some(){
                crate::atomic_storage::remove_known_dir(&item.path(),CREATE_FILES)?;continue;
            }
            let id=crate::inventory::parse_key(name).ok_or_else(invalid)?;
            if legacy_incomplete(&item.path(),id)?{
                crate::atomic_storage::remove_known_dir(&item.path(),CREATE_FILES)?;continue;
            }
            if pool.volumes.len()>=MAX_VOLUMES{return Err(invalid());}
            let v=Volume::open(&item.path(),id)?;
            pool.records=pool.records.checked_add(v.entries.len()).filter(|n|*n<=MAX_RECORDS).ok_or_else(invalid)?;
            for e in v.entries.values(){pool.used=pool.used.checked_add(u64::from(e.len)).ok_or_else(invalid)?;}
            if pool.volumes.insert(id,v).is_some(){return Err(invalid());}
        }
        Ok(pool)
    }
    pub fn used(&self)->u64{self.used}
    pub fn records(&self)->usize{self.records}
    pub fn read(&mut self,loc:Location,digest:Key,len:usize)->io::Result<Option<Vec<u8>>>{
        let Some(v)=self.volumes.get_mut(&loc.volume)else{return Ok(None);};
        if v.len!=loc.volume_len{return Err(invalid());}
        let Some(e)=v.entries.get(&loc.offset)else{return Ok(None);};
        if e.len as usize!=len||e.digest!=digest{return Ok(None);}
        let mut bytes=vec![0;len];
        v.data.seek(SeekFrom::Start(loc.offset))?;v.data.read_exact(&mut bytes)?;
        if key(&bytes)!=digest{return Err(invalid());}Ok(Some(bytes))
    }
    pub fn can_store(&self,loc:Location,len:usize)->bool{
        let Ok(len)=u32::try_from(len)else{return false;};
        if self.failed||len==0||len>MAX_BLOCK||self.records>=MAX_RECORDS||
            loc.offset.checked_add(u64::from(len)).is_none_or(|n|n>loc.volume_len){return false;}
        match self.volumes.get(&loc.volume){
            Some(v)=>v.len==loc.volume_len&&v.free(loc.offset,len),
            None=>self.volumes.len()<MAX_VOLUMES,
        }
    }
    /// Caller has verified digest, reserved the shared persistent budget and
    /// checked combined cache capacity. Data is synced before journal publication.
    pub(crate) fn store(&mut self,loc:Location,digest:Key,bytes:&[u8])->io::Result<()>{
        if key(bytes)!=digest||!self.can_store(loc,bytes.len()){return Err(invalid());}
        let result=(||->io::Result<()>{
            if let std::collections::btree_map::Entry::Vacant(entry)=self.volumes.entry(loc.volume){
                fs::create_dir_all(&self.root)?;
                if !fs::symlink_metadata(&self.root)?.is_dir(){return Err(invalid());}
                let v=Volume::create(&self.root.join(dirname(&loc.volume)),loc.volume,loc.volume_len)?;
                File::open(&self.root)?.sync_all()?;
                entry.insert(v);
            }
            let v=self.volumes.get_mut(&loc.volume).expect("opened volume");
            let len=bytes.len()as u32;
            v.data.seek(SeekFrom::Start(loc.offset))?;v.data.write_all(bytes)?;v.data.sync_data()?;
            let mut record=[0;RECORD];record[..8].copy_from_slice(&loc.offset.to_le_bytes());
            record[8..12].copy_from_slice(&len.to_le_bytes());record[12..44].copy_from_slice(&digest);
            let crc=crc32fast::hash(&record[..44]);record[44..].copy_from_slice(&crc.to_le_bytes());
            v.map.write_all(&record)?;v.map.sync_data()?;
            v.entries.insert(loc.offset,Entry{len,digest});self.used+=u64::from(len);self.records+=1;
            Ok(())
        })();
        if result.is_err(){self.failed=true;}
        result
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn interrupted_creation_recovers_without_discarding_committed_payload(){
        let root=std::env::temp_dir().join(format!("mirror-create-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&root).unwrap();
        let loc=Location{volume:[7;32],volume_len:4096,offset:0};
        let dir=root.join(dirname(&loc.volume));
        let pending=crate::atomic_storage::pending_dir(&dir).unwrap();
        fs::create_dir(&pending).unwrap();fs::write(pending.join("mirror.map"),b"BMIR").unwrap();
        fs::create_dir(&dir).unwrap();
        let f=File::create(dir.join("mirror.data")).unwrap();f.set_len(4096).unwrap();drop(f);
        fs::write(dir.join("mirror.map"),b"BMIR").unwrap();
        let mut p=MirrorPool::open(&root).unwrap();
        assert!(!pending.exists()&&!dir.exists());assert_eq!(p.used(),0);
        p.store(loc,key(b"abcd"),b"abcd").unwrap();drop(p);
        let mut p=MirrorPool::open(&root).unwrap();
        assert_eq!(p.read(loc,key(b"abcd"),4).unwrap().unwrap(),b"abcd");drop(p);
        fs::remove_file(dir.join("mirror.map")).unwrap();
        assert!(MirrorPool::open(&root).is_err());
        assert_eq!(&fs::read(dir.join("mirror.data")).unwrap()[..4],b"abcd");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]fn persistence_sparse_offsets_and_torn_tail(){
        let root=std::env::temp_dir().join(format!("mirror-v2-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let loc=Location{volume:[7;32],volume_len:16*1024*1024,offset:8192};
        let mut p=MirrorPool::open(&root).unwrap();
        p.store(loc,key(b"abcd"),b"abcd").unwrap();
        assert_eq!(p.used(),4);assert_eq!(p.records(),1);
        assert!(!p.can_store(Location{offset:8193,..loc},4));
        drop(p);
        let dir=root.join(dirname(&loc.volume));
        OpenOptions::new().append(true).open(dir.join("mirror.map")).unwrap().write_all(b"torn").unwrap();
        let mut p=MirrorPool::open(&root).unwrap();
        assert_eq!(p.read(loc,key(b"abcd"),4).unwrap().unwrap(),b"abcd");
        assert_eq!(p.used(),4);
        assert!(p.read(loc,key(b"wxyz"),4).unwrap().is_none());
        drop(p);
        let mut f=OpenOptions::new().write(true).open(dir.join("mirror.data")).unwrap();
        f.seek(SeekFrom::Start(loc.offset)).unwrap();f.write_all(b"bad!").unwrap();drop(f);
        let mut p=MirrorPool::open(&root).unwrap();
        assert!(p.read(loc,key(b"abcd"),4).is_err());
        drop(p);fs::remove_dir_all(root).unwrap();
    }
}
