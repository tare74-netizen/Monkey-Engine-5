// SPDX-License-Identifier: GPL-3.0-or-later
//! Private restart hint for an already installed application.
//! A persisted identity is not proof of ownership or permission to launch.
//! Never records source paths, executable data, or platform database state.
use crate::home_lifecycle::ApplicationId;
use std::{fs::{self,File,OpenOptions},io::{self,Read,Write},path::Path,sync::atomic::{AtomicU64,Ordering}};
const HEADER:&str="MONKEY-HOME-HINT-1";
const MAX:u64=256;
static NEXT:AtomicU64=AtomicU64::new(0);
fn invalid()->io::Error{io::Error::new(io::ErrorKind::InvalidData,"invalid Home restart hint")}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct RestartHint{application:ApplicationId}
impl RestartHint{
    pub fn new(application:ApplicationId)->Self{Self{application}}
    pub fn application(&self)->&ApplicationId{&self.application}
    pub fn load(path:&Path)->io::Result<Option<Self>>{
        let m=match fs::symlink_metadata(path){
            Ok(m) if m.is_file()&&m.len()<=MAX=>m,
            Ok(_)=>return Err(invalid()),
            Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(None),
            Err(e)=>return Err(e),
        };
        let f=File::open(path)?;
        if !f.metadata()?.is_file()||f.metadata()?.len()!=m.len(){return Err(invalid());}
        let mut s=String::new();(&f).take(MAX+1).read_to_string(&mut s)?;
        if s.len()as u64!=m.len()||f.metadata()?.len()!=m.len()||!s.ends_with('\n'){return Err(invalid());}
        let mut lines=s.lines();
        if lines.next()!=Some(HEADER){return Err(invalid());}
        let id=ApplicationId::new(lines.next().ok_or_else(invalid)?)?;
        if lines.next().is_some(){return Err(invalid());}
        Ok(Some(Self::new(id)))
    }
    /// Clear only the exact private hint that the caller has reconciled.
    /// No source files or platform data are removed. A failed directory
    /// sync after removal is an uncertain durability result.
    pub fn clear_matching(&self,path:&Path)->io::Result<bool>{
        let parent=path.parent().filter(|p|!p.as_os_str().is_empty()).ok_or_else(invalid)?;
        if !fs::symlink_metadata(parent)?.is_dir(){return Err(invalid());}
        match Self::load(path)?{
            None=>Ok(false),
            Some(current) if current==*self=>{
                fs::remove_file(path)?;
                File::open(parent)?.sync_all()?;
                Ok(true)
            }
            Some(_)=>Err(invalid()),
        }
    }
    /// Single private writer. A failed directory sync after rename is an
    /// uncertain durability result; do not roll back or remove the final file.
    pub fn save(&self,path:&Path)->io::Result<()>{
        let parent=path.parent().filter(|p|!p.as_os_str().is_empty()).ok_or_else(invalid)?;
        if !fs::symlink_metadata(parent)?.is_dir(){return Err(invalid());}
        match fs::symlink_metadata(path){
            Ok(m) if !m.is_file()=>return Err(invalid()),
            Ok(_)=>{},
            Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
            Err(e)=>return Err(e),
        }
        let name=path.file_name().and_then(|n|n.to_str()).ok_or_else(invalid)?;
        let tmp=path.with_file_name(format!(".{name}-{}-{}.pending",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
        let mut options=OpenOptions::new();options.create_new(true).write(true);
        #[cfg(unix)]{use std::os::unix::fs::OpenOptionsExt;options.mode(0o600);}
        let mut f=options.open(&tmp)?;
        let result=(||->io::Result<()>{
            writeln!(f,"{HEADER}\n{}",self.application.as_str())?;
            f.sync_all()?;drop(f);fs::rename(&tmp,path)?;
            File::open(parent)?.sync_all()
        })();
        if result.is_err(){let _=fs::remove_file(tmp);}result
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn roundtrip_and_fail_closed(){
        let dir=std::env::temp_dir().join(format!("monkey-home-hint-{}-{}",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
        fs::create_dir(&dir).unwrap();let path=dir.join("home-hint");
        assert_eq!(RestartHint::load(&path).unwrap(),None);
        let hint=RestartHint::new(ApplicationId::new("sample.app").unwrap());
        hint.save(&path).unwrap();assert_eq!(RestartHint::load(&path).unwrap(),Some(hint.clone()));
        fs::write(&path,format!("{HEADER}\nsample.app\nowned\n")).unwrap();
        assert!(RestartHint::load(&path).is_err());
        hint.save(&path).unwrap();
        assert_eq!(RestartHint::load(&path).unwrap(),Some(hint.clone()));
        let other=RestartHint::new(ApplicationId::new("other.app").unwrap());
        assert!(other.clear_matching(&path).is_err());
        assert_eq!(RestartHint::load(&path).unwrap(),Some(hint.clone()));
        assert!(hint.clear_matching(&path).unwrap());
        assert!(!hint.clear_matching(&path).unwrap());
        assert_eq!(RestartHint::load(&path).unwrap(),None);
        fs::remove_dir_all(dir).unwrap();
    }
}
