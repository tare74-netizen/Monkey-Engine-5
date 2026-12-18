// SPDX-License-Identifier: GPL-3.0-or-later
//! Versioned local settings for the portable library. Private single-writer directory.
use std::{fs::{self,File,OpenOptions},io::{self,Read,Write},path::Path,sync::atomic::{AtomicU64,Ordering}};
static SEQ:AtomicU64=AtomicU64::new(0);
const MAX_FILE:u64=4096;
fn invalid(s:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidData,s)}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Settings {
    pub max_workers:usize,
    pub initial_workers:usize,
    pub max_jobs:usize,
    pub max_block_bytes:usize,
    pub max_batch_bytes:usize,
    pub memory_bytes:usize,
    pub memory_entries:usize,
    pub disk_bytes:u64,
    pub write_budget:u64,
    pub local_writes_allowed:bool,
}
impl Default for Settings {
    fn default()->Self{Self{max_workers:4,initial_workers:2,max_jobs:16,max_block_bytes:4*1024*1024,
        max_batch_bytes:32*1024*1024,memory_bytes:64*1024*1024,memory_entries:1024,
        disk_bytes:1024*1024*1024,write_budget:128*1024*1024,local_writes_allowed:false}}
}
impl Settings {
    pub fn validate(self)->io::Result<Self>{
        if self.max_workers==0 || self.max_workers>64 || self.initial_workers==0 ||
            self.initial_workers>self.max_workers || self.max_jobs==0 || self.max_jobs>4096 ||
            self.max_block_bytes==0 || self.max_block_bytes>64*1024*1024 ||
            self.max_batch_bytes<self.max_block_bytes || self.max_batch_bytes>512*1024*1024 ||
            self.memory_entries>1_000_000 {
            return Err(invalid("settings bounds"));
        }
        Ok(self)
    }
    fn encode(self)->String{
        format!("MONKEY-SETTINGS-1\nmax_workers={}\ninitial_workers={}\nmax_jobs={}\nmax_block_bytes={}\nmax_batch_bytes={}\nmemory_bytes={}\nmemory_entries={}\ndisk_bytes={}\nwrite_budget={}\nlocal_writes_allowed={}\n",
            self.max_workers,self.initial_workers,self.max_jobs,self.max_block_bytes,self.max_batch_bytes,
            self.memory_bytes,self.memory_entries,self.disk_bytes,self.write_budget,self.local_writes_allowed)
    }
    fn decode(input:&str)->io::Result<Self>{
        let mut lines=input.lines();
        if lines.next()!=Some("MONKEY-SETTINGS-1"){return Err(invalid("settings version"));}
        fn field<'a>(lines:&mut impl Iterator<Item=&'a str>,name:&str)->io::Result<&'a str>{
            let (k,v)=lines.next().and_then(|s|s.split_once('=')).ok_or_else(||invalid("missing field"))?;
            if k!=name{return Err(invalid("unexpected field"));}
            Ok(v)
        }
        macro_rules! read {($name:ident)=>{field(&mut lines,stringify!($name))?.parse().map_err(|_|invalid("field value"))?}}
        let value=Self{max_workers:read!(max_workers),initial_workers:read!(initial_workers),
            max_jobs:read!(max_jobs),max_block_bytes:read!(max_block_bytes),max_batch_bytes:read!(max_batch_bytes),
            memory_bytes:read!(memory_bytes),memory_entries:read!(memory_entries),disk_bytes:read!(disk_bytes),
            write_budget:read!(write_budget),local_writes_allowed:read!(local_writes_allowed)};
        if lines.next().is_some(){return Err(invalid("unexpected extra fields"));}
        value.validate()
    }
    pub fn load(path:&Path)->io::Result<Self>{
        let m=fs::symlink_metadata(path)?;
        if !m.file_type().is_file() || m.len()>MAX_FILE {return Err(invalid("settings file"));}
        let mut text=String::new();
        let file=File::open(path)?;
        let opened=file.metadata()?;
        if !opened.is_file()||opened.len()!=m.len(){return Err(invalid("settings file changed"));}
        (&file).take(MAX_FILE+1).read_to_string(&mut text)?;
        if text.len() as u64!=opened.len()||file.metadata()?.len()!=opened.len(){
            return Err(invalid("settings size changed"));
        }
        Self::decode(&text)
    }
    /// Initialize a new settings file without replacing an existing path.
    /// The caller owns the destination directory and must serialize writes.
    pub fn create(self,path:&Path)->io::Result<()>{
        self.validate()?;
        let mut options=OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file=options.open(path)?;
        let result=file.write_all(self.encode().as_bytes()).and_then(|_|file.sync_all());
        drop(file);
        if result.is_err(){let _=fs::remove_file(path);}
        result
    }
    /// Explicit replacement of a local regular settings file, not a budget reset.
    pub fn save(self,path:&Path)->io::Result<()>{
        self.validate()?;
        match fs::symlink_metadata(path){
            Ok(m) if !m.file_type().is_file()=>return Err(invalid("settings destination")),
            Ok(_)=>{},
            Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
            Err(e)=>return Err(e),
        }
        let filename=path.file_name().and_then(|n|n.to_str()).ok_or_else(||invalid("settings filename"))?;
        let temp=path.with_file_name(format!(".{filename}-{}-{}.pending",std::process::id(),SEQ.fetch_add(1,Ordering::Relaxed)));
        let mut options=OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut f=options.open(&temp)?;
        let result=(||->io::Result<()>{f.write_all(self.encode().as_bytes())?;f.sync_all()?;drop(f);fs::rename(&temp,path)})();
        if result.is_err(){let _=fs::remove_file(&temp);}
        result
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test] fn roundtrip_and_invalid(){
        let s=Settings::default();assert_eq!(Settings::decode(&s.encode()).unwrap(),s);
        assert!(Settings::decode(&s.encode().replace("max_workers=4","max_workers=0")).is_err());
        assert!(Settings::decode(&(s.encode()+"extra=1\n")).is_err());
    }
    #[test] fn initialization_never_replaces_existing_settings(){
        let dir=std::env::temp_dir().join(format!("monkey-settings-init-{}-{}",std::process::id(),SEQ.fetch_add(1,Ordering::Relaxed)));
        fs::create_dir(&dir).unwrap();
        let p=dir.join("settings");
        let s=Settings{initial_workers:1,..Settings::default()};
        s.create(&p).unwrap();
        assert_eq!(Settings::load(&p).unwrap(),s);
        assert_eq!(Settings::default().create(&p).unwrap_err().kind(),io::ErrorKind::AlreadyExists);
        assert_eq!(Settings::load(&p).unwrap(),s);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test] fn persisted_settings(){
        let dir=std::env::temp_dir().join(format!("monkey-settings-{}-{}",std::process::id(),SEQ.fetch_add(1,Ordering::Relaxed)));
        fs::create_dir(&dir).unwrap();let p=dir.join("settings");
        let s=Settings::default();s.save(&p).unwrap();assert_eq!(Settings::load(&p).unwrap(),s);
        let s=Settings{initial_workers:1,..s};s.save(&p).unwrap();assert_eq!(Settings::load(&p).unwrap(),s);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&p).unwrap().permissions().mode()&0o077,0);
        }
        assert!(Settings::load(&dir).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
