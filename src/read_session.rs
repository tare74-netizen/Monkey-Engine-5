// SPDX-License-Identifier: GPL-3.0-or-later
//! Explicit lifecycle for ordinary read-only host data sessions.
//! No platform operations, automatic source switching or background I/O.
use crate::{source_catalog::{SourceCatalog,SourceHealth,SourceKind,SourceStatus},storage::ReadSource};
use std::io;
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum State { Idle, Ready, Paused, NeedsRecovery }
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct Status {
    pub state:State,
    pub source:Option<String>,
    pub length:Option<u64>,
    pub health:Option<SourceHealth>,
    /// Bytes returned by the direct source read API, before any caller-side
    /// content verification. Does not include separate cache delivery.
    pub delivered:u64,
    /// Advances after successful selection or explicit recovery.
    pub generation:u64,
}
pub struct Session<'a>{
    sources:SourceCatalog<'a>,
    selected:Option<String>,
    length:Option<u64>,
    state:State,
    delivered:u64,
    generation:u64,
    max_read:usize,
}
fn err(kind:io::ErrorKind,message:&str)->io::Error{io::Error::new(kind,message)}
impl<'a> Session<'a>{
    pub fn new(sources:SourceCatalog<'a>,max_read:usize)->io::Result<Self>{
        if !(1..=16*1024*1024).contains(&max_read){
            return Err(err(io::ErrorKind::InvalidInput,"read budget"));
        }
        Ok(Self{sources,selected:None,length:None,state:State::Idle,delivered:0,generation:0,max_read})
    }
    pub fn describe(&self,id:&str)->Option<(SourceKind,u64)>{self.sources.describe(id)}
    fn require_idle(&self)->io::Result<()>{
        if self.state!=State::Idle{
            return Err(err(io::ErrorKind::InvalidInput,"close previous session first"));
        }
        Ok(())
    }
    /// Explicit catalogue changes between ordinary read sessions only.
    pub fn register_source(&mut self,id:String,kind:SourceKind,source:impl ReadSource+'a)->io::Result<()>{
        self.require_idle()?;
        self.sources.register(id,kind,source)
    }
    pub fn replace_source(&mut self,id:&str,kind:SourceKind,source:impl ReadSource+'a)->io::Result<()>{
        self.require_idle()?;
        self.sources.replace(id,kind,source)
    }
    pub fn remove_source(&mut self,id:&str)->io::Result<bool>{
        self.require_idle()?;
        Ok(self.sources.remove(id))
    }
    pub fn source_status(&self,id:&str)->Option<SourceStatus>{self.sources.status(id)}
    pub fn source_occupancy(&self)->(usize,usize){(self.sources.len(),self.sources.capacity())}
    /// Snapshot of the selected adapter, including its ordinary read counters.
    pub fn selected_source_status(&self)->Option<SourceStatus>{
        self.selected.as_deref().and_then(|id|self.sources.status(id))
    }
    pub fn read_limit(&self)->usize{self.max_read}
    pub fn source_statuses(&self)->Vec<SourceStatus>{self.sources.statuses()}
    pub fn status(&self)->Status{
        Status{state:self.state,source:self.selected.clone(),length:self.length,
            health:self.selected.as_deref().and_then(|id|self.sources.health(id)),
            delivered:self.delivered,generation:self.generation}
    }
    pub fn select(&mut self,id:&str)->io::Result<()>{
        if self.state!=State::Idle{return Err(err(io::ErrorKind::InvalidInput,"close previous session first"));}
        let (_,length)=self.sources.describe(id).ok_or_else(||err(io::ErrorKind::NotFound,"source"))?;
        self.selected=Some(id.to_owned());self.length=Some(length);self.delivered=0;
        self.generation=self.generation.saturating_add(1);self.state=State::Ready;Ok(())
    }
    pub fn close(&mut self){
        self.selected=None;self.length=None;self.state=State::Idle;self.delivered=0;
    }
    pub fn pause(&mut self)->io::Result<()>{
        if self.state!=State::Ready{return Err(err(io::ErrorKind::NotConnected,"not ready"));}
        self.state=State::Paused;Ok(())
    }
    pub fn resume(&mut self)->io::Result<()>{
        if self.state!=State::Paused{return Err(err(io::ErrorKind::NotConnected,"not paused"));}
        // A paused session retains its original source length contract.
        // Do not report Ready when the adapter already reports a change.
        let current=self.selected.as_deref().and_then(|id|self.sources.describe(id)).map(|(_,n)|n);
        if current.is_none()||current!=self.length{
            self.state=State::NeedsRecovery;
            return Err(err(io::ErrorKind::InvalidData,"source unavailable or length changed"));
        }
        self.state=State::Ready;Ok(())
    }
    pub(crate) fn validate_read(&mut self,offset:u64,count:usize)->io::Result<()>{
        if self.state!=State::Ready{return Err(err(io::ErrorKind::NotConnected,"session not ready"));}
        let id=self.selected.as_deref().ok_or_else(||err(io::ErrorKind::NotConnected,"no source"))?;
        let length=self.length.ok_or_else(||err(io::ErrorKind::NotConnected,"no length"))?;
        if count>self.max_read||offset.checked_add(count as u64).is_none_or(|end|end>length){
            return Err(err(io::ErrorKind::InvalidInput,"read range"));
        }
        if self.sources.describe(id).map(|(_,n)|n)!=Some(length){
            self.state=State::NeedsRecovery;
            return Err(err(io::ErrorKind::InvalidData,"source length changed"));
        }
        Ok(())
    }
    pub fn read(&mut self,offset:u64,count:usize)->io::Result<Vec<u8>>{
        self.validate_read(offset,count)?;
        let id=self.selected.as_deref().ok_or_else(||err(io::ErrorKind::NotConnected,"no source"))?;
        match self.sources.read(id,offset,count,self.max_read){
            Ok(bytes)=>{self.delivered=self.delivered.saturating_add(bytes.len() as u64);Ok(bytes)}
            Err(e)=>{self.state=State::NeedsRecovery;Err(e)}
        }
    }
    /// Reuse caller-owned scratch within the same lifecycle and read budget.
    /// A failed buffer is not a completed result.
    pub fn read_into(&mut self,offset:u64,out:&mut[u8])->io::Result<()>{
        self.validate_read(offset,out.len())?;
        let id=self.selected.as_deref().ok_or_else(||err(io::ErrorKind::NotConnected,"no source"))?;
        match self.sources.read_into(id,offset,out,self.max_read){
            Ok(())=>{self.delivered=self.delivered.saturating_add(out.len()as u64);Ok(())}
            Err(e)=>{self.state=State::NeedsRecovery;Err(e)}
        }
    }
    /// Explicit attempt to reopen the same ordinary source. Matching length
    /// does not prove identity. Caller must independently verify returned data.
    /// No cached bytes are held here across recovery.
    pub fn recover(&mut self)->io::Result<()>{
        if self.state!=State::NeedsRecovery{return Err(err(io::ErrorKind::InvalidInput,"recovery not required"));}
        let id=self.selected.as_deref().ok_or_else(||err(io::ErrorKind::NotConnected,"no source"))?;
        let length=self.length.ok_or_else(||err(io::ErrorKind::NotConnected,"no length"))?;
        self.sources.reopen_checked(id,Some(length))?;
        self.generation=self.generation.saturating_add(1);
        self.state=State::Ready;Ok(())
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use crate::{storage::MemorySource,mounted_file::MountedFile};
    #[test]fn lifecycle(){
        let mut c=SourceCatalog::new(1);
        c.register("data".into(),SourceKind::Local,MemorySource(b"ordinary")).unwrap();
        let mut s=Session::new(c,8).unwrap();
        assert!(s.read(0,1).is_err());s.select("data").unwrap();
        assert!(s.select("data").is_err());assert!(s.read(8,1).is_err());
        assert_eq!(s.status().state,State::Ready);
        assert_eq!(s.read(0,3).unwrap(),b"ord");
        s.pause().unwrap();assert!(s.read(0,1).is_err());s.resume().unwrap();
        let mut scratch=[0;5];s.read_into(3,&mut scratch).unwrap();
        assert_eq!(&scratch,b"inary");
        assert_eq!(s.status().delivered,8);
        assert_eq!(s.selected_source_status().unwrap().metrics.delivered_bytes,8);
        assert_eq!(s.read_limit(),8);
        s.close();assert!(s.selected_source_status().is_none());
        assert_eq!(s.status().state,State::Idle);
    }
    #[test]fn catalogue_changes_require_idle(){
        let mut s=Session::new(SourceCatalog::new(2),8).unwrap();
        s.register_source("a".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        assert_eq!(s.source_occupancy(),(1,2));
        s.select("a").unwrap();
        assert!(s.register_source("b".into(),SourceKind::Local,MemorySource(b"b")).is_err());
        assert!(s.replace_source("a",SourceKind::Local,MemorySource(b"x")).is_err());
        assert!(s.remove_source("a").is_err());
        s.pause().unwrap();assert!(s.remove_source("a").is_err());s.resume().unwrap();
        assert_eq!(s.read(0,3).unwrap(),b"abc");
        s.close();
        s.replace_source("a",SourceKind::Local,MemorySource(b"xy")).unwrap();
        assert_eq!(s.source_status("a").unwrap().reads,SourceHealth::default());
        s.select("a").unwrap();
        assert_eq!(s.status().generation,2);
        assert_eq!(s.read(0,2).unwrap(),b"xy");
        s.close();assert!(s.remove_source("a").unwrap());
        assert_eq!(s.source_occupancy(),(0,2));
    }
    #[test]fn changed_length_does_not_publish_or_advance_generation(){
        struct Changing{length:u64}
        impl crate::storage::ReadSource for Changing{
            fn len(&self)->u64{self.length}
            fn read_exact_at(&mut self,_:u64,b:&mut[u8])->io::Result<()>{
                b.fill(1);self.length=5;Ok(())
            }
            fn reopen(&mut self)->io::Result<()>{Ok(())}
        }
        let mut c=SourceCatalog::new(1);
        c.register("data".into(),SourceKind::Local,Changing{length:4}).unwrap();
        let mut s=Session::new(c,4).unwrap();s.select("data").unwrap();
        assert!(s.read(0,1).is_err());
        assert_eq!(s.status().delivered,0);
        assert_eq!(s.status().state,State::NeedsRecovery);
        assert!(s.recover().is_err());
        assert_eq!(s.status().generation,1);
        assert_eq!(s.source_statuses()[0].recovery.failures,1);
    }
    #[test]fn explicit_recovery(){
        let p=std::env::temp_dir().join(format!("monkey-session-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::write(&p,b"abcd").unwrap();
        let mut c=SourceCatalog::new(1);
        c.register("data".into(),SourceKind::Local,MountedFile::open(&p).unwrap()).unwrap();
        let mut s=Session::new(c,4).unwrap();s.select("data").unwrap();
        assert_eq!(s.read(0,4).unwrap(),b"abcd");
        std::fs::write(&p,b"a").unwrap();
        assert!(s.read(0,4).is_err());assert_eq!(s.status().state,State::NeedsRecovery);
        assert!(s.recover().is_err());
        std::fs::write(&p,b"abcd").unwrap();s.recover().unwrap();
        let health=s.source_statuses()[0].recovery;
        assert_eq!((health.attempts,health.failures,health.successes),(2,1,1));
        assert_eq!(health.last_error,None);
        assert_eq!(s.status().generation,2);assert_eq!(s.read(0,4).unwrap(),b"abcd");
        drop(s);std::fs::remove_file(p).unwrap();
    }
}
