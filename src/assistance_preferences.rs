// SPDX-License-Identifier: GPL-3.0-or-later
//! Local opt-in preferences for ordinary external datasets.
//! No saved write permissions. Private single-writer settings directory.
use std::{collections::BTreeSet,fs::{self,File,OpenOptions},io::{self,Read,Write},
    path::Path,sync::atomic::{AtomicU64,Ordering}};
const HEADER:&str="MONKEY-ASSISTANCE-1";
const MAX_IDS:usize=4096;
const MAX_FILE:u64=1024*1024;
static NEXT:AtomicU64=AtomicU64::new(0);
fn invalid(s:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidData,s)}
fn valid_id(id:&str)->bool{
    !id.is_empty()&&id.len()<=128&&!id.chars().any(char::is_control)
}
#[derive(Debug,Default,Clone,PartialEq,Eq)]
pub struct Preferences{enabled:BTreeSet<String>}
impl Preferences{
    pub fn enabled(&self,id:&str)->bool{self.enabled.contains(id)}
    pub fn set(&mut self,id:&str,on:bool)->io::Result<()>{
        if !valid_id(id){return Err(invalid("invalid source identifier"));}
        if on{
            if !self.enabled.contains(id)&&self.enabled.len()>=MAX_IDS{return Err(invalid("too many preferences"));}
            self.enabled.insert(id.to_owned());
        }else{self.enabled.remove(id);}
        Ok(())
    }
    pub fn count(&self)->usize{self.enabled.len()}
    pub fn load(path:&Path)->io::Result<Self>{
        let metadata=match fs::symlink_metadata(path){
            Ok(m)=>m,
            Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(Self::default()),
            Err(e)=>return Err(e),
        };
        if !metadata.file_type().is_file()||metadata.len()>MAX_FILE{return Err(invalid("preferences file"));}
        let mut input=String::new();
        let file=File::open(path)?;
        let opened=file.metadata()?;
        if !opened.is_file()||opened.len()!=metadata.len(){return Err(invalid("preferences file changed"));}
        (&file).take(MAX_FILE+1).read_to_string(&mut input)?;
        if input.len()as u64!=opened.len()||file.metadata()?.len()!=opened.len(){
            return Err(invalid("preferences size changed"));
        }
        if !input.ends_with('\n'){return Err(invalid("incomplete preferences file"));}
        let mut lines=input.lines();
        if lines.next()!=Some(HEADER){return Err(invalid("preferences version"));}
        let mut result=Self::default();
        for line in lines{
            if result.enabled(line){return Err(invalid("duplicate preference"));}
            result.set(line,true)?;
        }
        Ok(result)
    }
    /// Explicit local save. On error the prior settings are retained whenever
    /// atomic replacement is supported. Never writes to a dataset path.
    pub fn save(&self,path:&Path)->io::Result<()>{
        match fs::symlink_metadata(path){
            Ok(m) if !m.file_type().is_file()=>return Err(invalid("preferences destination")),
            Ok(_)=>{},
            Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
            Err(e)=>return Err(e),
        }
        let filename=path.file_name().and_then(|n|n.to_str()).ok_or_else(||invalid("preferences filename"))?;
        let temp=path.with_file_name(format!(".{filename}-{}-{}.pending",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
        let mut options=OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut f=options.open(&temp)?;
        let result=(||->io::Result<()>{
            writeln!(f,"{HEADER}")?;
            for id in &self.enabled{writeln!(f,"{id}")?;}
            f.sync_all()?;drop(f);
            fs::rename(&temp,path)
        })();
        if result.is_err(){let _=fs::remove_file(&temp);}
        result
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn roundtrip_and_fail_closed(){
        let dir=std::env::temp_dir().join(format!("monkey-assistance-{}-{}",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
        fs::create_dir(&dir).unwrap();
        let p=dir.join("settings");
        let mut a=Preferences::load(&p).unwrap();assert_eq!(a.count(),0);
        a.set("external dataset",true).unwrap();a.set("other",true).unwrap();
        assert!(a.set("bad\nname",true).is_err());
        a.save(&p).unwrap();assert_eq!(Preferences::load(&p).unwrap(),a);
        a.set("other",false).unwrap();a.save(&p).unwrap();
        assert_eq!(Preferences::load(&p).unwrap().count(),1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&p).unwrap().permissions().mode()&0o077,0);
        }
        assert!(Preferences::load(&dir).is_err());
        fs::write(&p,"MONKEY-ASSISTANCE-1\nx").unwrap();
        assert!(Preferences::load(&p).is_err());
        fs::write(&p,"MONKEY-ASSISTANCE-1\nx\nx\n").unwrap();
        assert!(Preferences::load(&p).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
