// SPDX-License-Identifier: GPL-3.0-or-later
//! Persistent metadata-only copy of an already checked ordinary archive index.
//! No packed data, executables, or source files are modified.
use crate::{disk_cache::Key,storage::{FileSource,ReadSource}};
use sha2::{Digest,Sha256};
use std::{fs::{self,File,OpenOptions},io::{self,Write},path::{Path,PathBuf}};
const MAX_INDEX:u64=512*1024*1024;
#[derive(Debug,Clone)]
pub struct StagedIndex{pub path:PathBuf,pub bytes:u64,pub reused:bool}
fn invalid()->io::Error{io::Error::new(io::ErrorKind::InvalidData,"persistent index mismatch")}
fn open_checked(path:&Path,len:u64,key:&Key)->io::Result<FileSource>{
    if !fs::symlink_metadata(path)?.is_file(){return Err(invalid());}
    let mut f=FileSource::open(path)?;
    if f.len()!=len||f.sha256()?!=*key{return Err(invalid());}
    Ok(f)
}
/// The directory must be private, already exist and be outside source trees.
/// Identical index bytes share one immutable content-addressed file.
pub(crate) fn stage(source:&mut FileSource,root:&Path)->io::Result<(FileSource,StagedIndex)>{
    if !fs::symlink_metadata(root)?.is_dir()||!(128..=MAX_INDEX).contains(&source.len()){return Err(invalid());}
    let key=source.sha256()?;
    stage_verified(source,root,key)
}
pub(crate) fn stage_verified(source:&mut dyn ReadSource,root:&Path,key:Key)->io::Result<(FileSource,StagedIndex)>{
    if !fs::symlink_metadata(root)?.is_dir(){return Err(invalid());}
    let root=root.canonicalize()?;
    // The private directory itself is the publication lock; no additional
    // persistent lock file or hard-link support is needed.
    let lock=File::open(&root)?;lock.try_lock().map_err(io::Error::from)?;
    crate::atomic_storage::clean_pending_files(&root,".index-")?;
    let len=source.len();
    if !(128..=MAX_INDEX).contains(&len){return Err(invalid());}
    use std::fmt::Write as _;
    let mut name=String::with_capacity(70);
    for b in key{write!(&mut name,"{b:02x}").expect("write string");}
    name.push_str(".index");
    let path=root.join(name);
    match fs::symlink_metadata(&path){
        Ok(_)=>return Ok((open_checked(&path,len,&key)?,StagedIndex{path,bytes:len,reused:true})),
        Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
        Err(e)=>return Err(e),
    }
    let nonce=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(io::Error::other)?.as_nanos();
    let pending=root.join(format!(".index-{}-{nonce}.pending",std::process::id()));
    let mut out=OpenOptions::new().create_new(true).write(true).open(&pending)?;
    let result=(||->io::Result<(FileSource,StagedIndex)>{
        let mut buffer=vec![0;1024*1024];let mut offset=0;
        let mut hash=Sha256::new();
        while offset<len{
            let n=(len-offset).min(buffer.len()as u64)as usize;
            source.read_exact_at(offset,&mut buffer[..n])?;
            hash.update(&buffer[..n]);out.write_all(&buffer[..n])?;offset+=n as u64;
        }
        source.validate_length()?;
        let observed:Key=hash.finalize().into();
        if observed!=key{return Err(invalid());}
        out.sync_all()?;
        crate::atomic_storage::absent(&path)?;
        fs::rename(&pending,&path)?;
        lock.sync_all()?;
        Ok((open_checked(&path,len,&key)?,StagedIndex{path,bytes:len,reused:false}))
    })();
    drop(out);
    match fs::remove_file(&pending){
        Ok(())=>lock.sync_all()?,
        Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
        Err(e)=>return Err(e),
    }
    result
}


/// Inspect or clear interrupted index publications in the private map directory.
/// Published content-addressed indexes have no ownership census yet; retain
/// all of them. Caller must hold the application maintenance guard.
pub fn maintain_pending(root:&Path,clear:bool)->io::Result<(usize,u64)>{
    if !fs::symlink_metadata(root)?.is_dir(){return Err(invalid());}
    let root=root.canonicalize()?;
    let lock=File::open(&root)?;lock.try_lock().map_err(io::Error::from)?;
    let mut entries=Vec::new();let mut bytes=0u64;
    for item in fs::read_dir(&root)?{
        let item=item?;
        if !item.file_name().to_str().is_some_and(|s|crate::atomic_storage::numbered_pending(s,".index-")){continue;}
        let m=fs::symlink_metadata(item.path())?;
        if !m.is_file()||m.len()>MAX_INDEX||entries.len()>=4096{return Err(invalid());}
        bytes=bytes.checked_add(m.len()).ok_or_else(invalid)?;
        entries.push(item.path());
    }
    if clear{
        for path in &entries{fs::remove_file(path)?;}
        if !entries.is_empty(){lock.sync_all()?;}
    }
    Ok((entries.len(),bytes))
}

/// Separate network-only metadata generations. The lifetime lock prevents
/// another cooperating application instance from deleting an open map.
/// Legacy shared map directories are deliberately outside this namespace.
pub struct NetworkGenerations{
    root:PathBuf,indexes:PathBuf,_owner:File,
}
const MAX_GENERATIONS:usize=4096;
const MAX_REGISTRY:u64=1024*1024;
type GenerationRegistry=(std::collections::BTreeMap<String,String>,std::collections::BTreeSet<String>);
fn digest_name(s:&str)->bool{s.len()==64&&s.bytes().all(|b|b.is_ascii_digit()||matches!(b,b'a'..=b'f'))}
fn private_subdir(parent:&Path,name:&str)->io::Result<PathBuf>{
    let p=parent.join(name);
    match fs::create_dir(&p){Ok(())=>{},Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>{},Err(e)=>return Err(e)}
    if !fs::symlink_metadata(&p)?.is_dir(){return Err(invalid());}
    Ok(p)
}
fn hex_key(key:&Key)->String{
    use std::fmt::Write as _;
    let mut name=String::with_capacity(64);
    for b in key{write!(&mut name,"{b:02x}").expect("write string");}name
}
impl NetworkGenerations{
    pub fn open(parent:&Path)->io::Result<Self>{
        if !fs::symlink_metadata(parent)?.is_dir(){return Err(invalid());}
        let root=private_subdir(&parent.canonicalize()?,"network-generations-v1")?;
        let owner=File::open(&root)?;owner.try_lock().map_err(io::Error::from)?;
        let indexes=private_subdir(&root,"indexes")?;
        let result=Self{root,indexes,_owner:owner};
        result.load()?;
        Ok(result)
    }
    pub fn indexes(&self)->&Path{&self.indexes}
    /// Both local and LAN readers resolve the same title identity here.
    pub fn shared_title_map_root(&self)->io::Result<PathBuf>{
        Ok(self.root.parent().ok_or_else(invalid)?.join("title-read-maps-v1"))
    }
    fn load(&self)->io::Result<GenerationRegistry>{
        use std::io::Read;
        let path=self.root.join("registry.json");
        let m=match fs::symlink_metadata(&path){
            Ok(m) if m.is_file()&&m.len()<=MAX_REGISTRY=>m,
            Ok(_)=>return Err(invalid()),
            Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(Default::default()),
            Err(e)=>return Err(e),
        };
        let mut bytes=Vec::new();File::open(path)?.take(MAX_REGISTRY+1).read_to_end(&mut bytes)?;
        if bytes.len()as u64!=m.len(){return Err(invalid());}
        let v:serde_json::Value=serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        let obj=v.as_object().ok_or_else(invalid)?;
        if obj.len()!=3||obj.get("version").and_then(|v|v.as_u64())!=Some(1){return Err(invalid());}
        let current=obj.get("current").and_then(|v|v.as_object()).ok_or_else(invalid)?;
        let known=obj.get("known").and_then(|v|v.as_array()).ok_or_else(invalid)?;
        if current.len()>MAX_GENERATIONS||known.len()>MAX_GENERATIONS{return Err(invalid());}
        let mut out:GenerationRegistry=Default::default();
        for v in known{
            let s=v.as_str().filter(|s|digest_name(s)).ok_or_else(invalid)?;
            if !out.1.insert(s.to_owned()){return Err(invalid());}
        }
        for (k,v) in current{
            let s=v.as_str().filter(|s|out.1.contains(*s)).ok_or_else(invalid)?;
            if !digest_name(k){return Err(invalid());}
            out.0.insert(k.clone(),s.to_owned());
        }
        Ok(out)
    }
    fn save(&self,registry:&GenerationRegistry)->io::Result<()>{
        if registry.0.len()>MAX_GENERATIONS||registry.1.len()>MAX_GENERATIONS{return Err(invalid());}
        let path=self.root.join("registry.json");
        match fs::symlink_metadata(&path){
            Ok(m) if !m.is_file()=>return Err(invalid()),
            Ok(_)=>{},Err(e) if e.kind()==io::ErrorKind::NotFound=>{},Err(e)=>return Err(e),
        }
        let bytes=serde_json::to_vec(&serde_json::json!({"version":1,"current":registry.0,"known":registry.1})).map_err(io::Error::other)?;
        if bytes.len()as u64>MAX_REGISTRY{return Err(invalid());}
        let nonce=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(io::Error::other)?.as_nanos();
        let pending=self.root.join(format!(".registry-{}-{nonce}.pending",std::process::id()));
        let mut f=OpenOptions::new().create_new(true).write(true).open(&pending)?;
        let result=(||->io::Result<()>{f.write_all(&bytes)?;f.sync_all()?;drop(f);fs::rename(&pending,&path)?;self._owner.sync_all()})();
        if result.is_err(){let _=fs::remove_file(pending);}
        result
    }
    /// Called only after the archive catalogue and geometry have verified.
    /// A failed or unregistered stage never supersedes a current generation.
    pub fn record(&self,address:std::net::SocketAddrV4,path:&str,index:&StagedIndex)->io::Result<()>{
        if index.path.parent()!=Some(self.indexes.as_path()){return Err(invalid());}
        let name=index.path.file_name().and_then(|n|n.to_str()).and_then(|n|n.strip_suffix(".index"))
            .filter(|s|digest_name(s)).ok_or_else(invalid)?;
        let m=fs::symlink_metadata(&index.path)?;
        if !m.is_file()||m.len()!=index.bytes||!(128..=MAX_INDEX).contains(&m.len()){return Err(invalid());}
        let key=hex_key(&crate::disk_cache::key(format!("{address}/{path}").as_bytes()));
        let mut registry=self.load()?;
        if registry.0.get(&key).is_some_and(|s|s==name){return Ok(());}
        registry.1.insert(name.to_owned());
        registry.0.insert(key,name.to_owned());
        self.save(&registry)
    }
    // A check may stage a new index without making it the active source.
    // Track only files created here; legacy and unrelated indexes stay protected.
    pub(crate) fn track_check(&self,index:&StagedIndex)->io::Result<()>{
        if index.reused{return Ok(());}
        if index.path.parent()!=Some(self.indexes.as_path()){return Err(invalid());}
        let name=index.path.file_name().and_then(|n|n.to_str()).and_then(|n|n.strip_suffix(".index"))
            .filter(|s|digest_name(s)).ok_or_else(invalid)?;
        let mut registry=self.load()?;
        if registry.1.insert(name.to_owned()){self.save(&registry)?;}
        Ok(())
    }
    /// Only known superseded maps without any current owner are reclaimable.
    /// Unknown files, legacy indexes, and current maps remain untouched.
    pub fn maintain_old(&self,clear:bool)->io::Result<(usize,u64)>{
        let lock=File::open(&self.indexes)?;lock.try_lock().map_err(io::Error::from)?;
        let mut registry=self.load()?;
        let mut current:std::collections::BTreeSet<_>=registry.0.values().cloned().collect();
        current.extend(crate::network_preparation::current_indexes(self)?);
        // Fail closed on missing/current malformed files before deleting anything.
        for name in &current{
            let m=fs::symlink_metadata(self.indexes.join(format!("{name}.index")))?;
            if !m.is_file()||!(128..=MAX_INDEX).contains(&m.len()){return Err(invalid());}
        }
        let mut entries=Vec::new();let mut absent=Vec::new();let mut bytes=0u64;
        for name in registry.1.difference(&current){
            let path=self.indexes.join(format!("{name}.index"));
            let m=match fs::symlink_metadata(&path){
                Ok(m) if m.is_file()&&(128..=MAX_INDEX).contains(&m.len())=>m,
                Ok(_)=>return Err(invalid()),
                Err(e) if e.kind()==io::ErrorKind::NotFound=>{absent.push(name.clone());continue;},
                Err(e)=>return Err(e),
            };
            bytes=bytes.checked_add(m.len()).ok_or_else(invalid)?;
            entries.push((name.clone(),path));
        }
        if clear{
            for (_,p) in &entries{fs::remove_file(p)?;}
            if !entries.is_empty(){lock.sync_all()?;}
            for (name,_) in &entries{registry.1.remove(name);}
            for name in absent{registry.1.remove(&name);}
            self.save(&registry)?;
        }
        Ok((entries.len(),bytes))
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn network_generations_reclaim_only_superseded_unshared_maps(){
        let root=std::env::temp_dir().join(format!("network-generations-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&root).unwrap();
        let g=NetworkGenerations::open(&root).unwrap();
        assert!(NetworkGenerations::open(&root).is_err());
        let addr="127.0.0.1:18773".parse().unwrap();
        let make=|n:u8| {
            let bytes=vec![n;256];let key=crate::disk_cache::key(&bytes);
            let path=g.indexes().join(format!("{}.index",hex_key(&key)));
            fs::write(&path,&bytes).unwrap();
            StagedIndex{path,bytes:256,reused:false}
        };
        let old=make(1);let new=make(2);let unknown=make(3);
        g.record(addr,"A/index",&old).unwrap();
        g.record(addr,"B/index",&old).unwrap();
        g.record(addr,"A/index",&new).unwrap();
        assert_eq!(g.maintain_old(false).unwrap(),(0,0));
        g.record(addr,"B/index",&new).unwrap();
        assert_eq!(g.maintain_old(false).unwrap(),(1,256));
        assert!(old.path.exists());
        drop(g);
        let g=NetworkGenerations::open(&root).unwrap();
        assert_eq!(g.maintain_old(true).unwrap(),(1,256));
        assert!(!old.path.exists()&&new.path.exists()&&unknown.path.exists());
        assert_eq!(g.maintain_old(false).unwrap(),(0,0));
        drop(g);fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn maintenance_preserves_published_indexes_and_unknown_files(){
        let root=std::env::temp_dir().join(format!("index-maintenance-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&root).unwrap();
        let pending=root.join(".index-123-456.pending");
        let published=root.join(format!("{}.index","a".repeat(64)));
        let unknown=root.join(".index-unknown.pending");
        fs::write(&pending,b"partial").unwrap();
        fs::write(&published,b"keep published").unwrap();
        fs::write(&unknown,b"keep unknown").unwrap();
        assert_eq!(maintain_pending(&root,false).unwrap(),(1,7));
        assert!(pending.exists());
        fs::create_dir(root.join(".index-123-789.pending")).unwrap();
        assert!(maintain_pending(&root,true).is_err());
        assert!(pending.exists());
        fs::remove_dir(root.join(".index-123-789.pending")).unwrap();
        assert_eq!(maintain_pending(&root,true).unwrap(),(1,7));
        assert!(!pending.exists());
        assert_eq!(fs::read(&published).unwrap(),b"keep published");
        assert_eq!(fs::read(&unknown).unwrap(),b"keep unknown");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn interrupted_index_publication_is_recoverable_without_hard_links(){
        let root=std::env::temp_dir().join(format!("index-publication-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&root).unwrap();
        let source=root.join("original");fs::write(&source,[7u8;256]).unwrap();
        let maps=root.join("maps");fs::create_dir(&maps).unwrap();
        let pending=maps.join(".index-123-456.pending");fs::write(&pending,b"partial").unwrap();
        let unknown=maps.join(".index-not-ours.pending");fs::write(&unknown,b"keep").unwrap();
        let mut f=FileSource::open(&source).unwrap();
        let (_,first)=stage(&mut f,&maps).unwrap();
        assert!(!first.reused&&!pending.exists());
        assert_eq!(fs::read(&unknown).unwrap(),b"keep");
        let (_,second)=stage(&mut f,&maps).unwrap();
        assert!(second.reused);assert_eq!(first.path,second.path);
        assert_eq!(fs::read(&first.path).unwrap(),fs::read(&source).unwrap());
        fs::write(&first.path,[8u8;256]).unwrap();
        assert!(stage(&mut f,&maps).is_err());
        assert_eq!(fs::read(&first.path).unwrap(),vec![8u8;256]);
        fs::remove_dir_all(root).unwrap();
    }
}
