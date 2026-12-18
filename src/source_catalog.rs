// SPDX-License-Identifier: GPL-3.0-or-later
//! Explicit selection of ordinary, caller-authorized data sources.
//! External sources are supplied as ReadSource adapters; no transport is included.
use crate::storage::{ReadSource,read_bounded_into};
use std::{collections::BTreeMap,io};

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum SourceKind { Local, External }
#[derive(Debug,Clone,Copy,Default,PartialEq,Eq)]
pub struct SourceHealth {
    pub successful_reads:u64,
    pub failed_reads:u64,
    pub consecutive_failures:u64,
    pub last_error:Option<io::ErrorKind>,
}
#[derive(Debug,Clone,Copy,Default,PartialEq,Eq)]
pub struct RecoveryHealth{
    pub attempts:u64,
    pub successes:u64,
    pub failures:u64,
    pub last_error:Option<io::ErrorKind>,
}
/// Read-only accounting for ordinary source I/O, not content verification.
#[derive(Debug,Clone,Copy,Default,PartialEq,Eq)]
pub struct SourceMetrics{
    pub delivered_bytes:u64,
    pub total_read_us:u64,
    pub last_read_us:Option<u64>,
}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct SourceStatus{
    pub id:String,
    pub kind:SourceKind,
    pub length:u64,
    pub reads:SourceHealth,
    pub recovery:RecoveryHealth,
    pub metrics:SourceMetrics,
}
struct Entry<'a> { kind:SourceKind, source:Box<dyn ReadSource+'a>, health:SourceHealth, recovery:RecoveryHealth, metrics:SourceMetrics }
pub struct SourceCatalog<'a> { entries:BTreeMap<String,Entry<'a>>, max_sources:usize, generation:u64 }
impl<'a> SourceCatalog<'a> {
    pub fn new(max_sources:usize)->Self{Self{entries:BTreeMap::new(),max_sources,generation:0}}
    pub fn register(&mut self,id:String,kind:SourceKind,source:impl ReadSource+'a)->io::Result<()>{
        if id.is_empty() || id.len()>128 || id.chars().any(char::is_control)
            || self.entries.contains_key(&id) || self.entries.len()>=self.max_sources {
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"invalid, duplicate or excessive source"));
        }
        self.entries.insert(id,Entry{kind,source:Box::new(source),health:SourceHealth::default(),recovery:RecoveryHealth::default(),metrics:SourceMetrics::default()});
        self.generation=self.generation.saturating_add(1);
        Ok(())
    }
    /// Changes only when registered source membership or adapters change.
    /// A generation is a local notification counter, not a content identity.
    pub fn generation(&self)->u64{self.generation}
    pub fn remove(&mut self,id:&str)->bool{
        if self.entries.remove(id).is_some(){
            self.generation=self.generation.saturating_add(1);
            true
        }else{false}
    }
    pub fn len(&self)->usize{self.entries.len()}
    pub fn is_empty(&self)->bool{self.entries.is_empty()}
    pub fn capacity(&self)->usize{self.max_sources}
    /// Replace an existing adapter explicitly. Failed validation does not
    /// alter the catalogue; a successful replacement resets its diagnostics.
    pub fn replace(&mut self,id:&str,kind:SourceKind,source:impl ReadSource+'a)->io::Result<()>{
        let entry=self.entries.get_mut(id).ok_or_else(||
            io::Error::new(io::ErrorKind::NotFound,"source unavailable"))?;
        *entry=Entry{kind,source:Box::new(source),health:SourceHealth::default(),recovery:RecoveryHealth::default(),metrics:SourceMetrics::default()};
        self.generation=self.generation.saturating_add(1);
        Ok(())
    }
    pub fn status(&self,id:&str)->Option<SourceStatus>{
        self.entries.get(id).map(|e|SourceStatus{id:id.to_owned(),kind:e.kind,
            length:e.source.len(),reads:e.health,recovery:e.recovery,metrics:e.metrics})
    }
    pub fn describe(&self,id:&str)->Option<(SourceKind,u64)>{
        self.entries.get(id).map(|e|(e.kind,e.source.len()))
    }
    pub fn reopen(&mut self,id:&str)->io::Result<()>{
        self.reopen_checked(id,None)
    }
    /// Recovery is counted as successful only after the optional length contract
    /// is satisfied. Matching lengths alone do not authenticate the content.
    pub(crate) fn reopen_checked(&mut self,id:&str,expected:Option<u64>)->io::Result<()>{
        let e=self.entries.get_mut(id).ok_or_else(||io::Error::new(io::ErrorKind::NotFound,"source unavailable"))?;
        e.recovery.attempts=e.recovery.attempts.saturating_add(1);
        let result=e.source.reopen().and_then(|_|{
            if expected.is_some_and(|n|n!=e.source.len()){
                return Err(io::Error::new(io::ErrorKind::InvalidData,"source length changed"));
            }
            Ok(())
        });
        match &result{
            Ok(())=>{e.recovery.successes=e.recovery.successes.saturating_add(1);e.recovery.last_error=None;}
            Err(err)=>{e.recovery.failures=e.recovery.failures.saturating_add(1);e.recovery.last_error=Some(err.kind());}
        }
        result
    }
    /// Snapshot of registered ordinary sources; no payload reads or reconnects.
    pub fn statuses(&self)->Vec<SourceStatus>{
        self.entries.iter().map(|(id,e)|SourceStatus{id:id.clone(),kind:e.kind,
            length:e.source.len(),reads:e.health,recovery:e.recovery,metrics:e.metrics}).collect()
    }
    /// Bounded status page. The generation protects membership and ordering,
    /// not live read counters, which can change without a catalogue mutation.
    pub fn status_page(&self,generation:u64,offset:usize,limit:usize)->io::Result<Vec<SourceStatus>>{
        if generation!=self.generation||offset>self.entries.len()||!(1..=1024).contains(&limit){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"stale source generation or page bounds"));
        }
        Ok(self.entries.iter().skip(offset).take(limit).map(|(id,e)|SourceStatus{
            id:id.clone(),kind:e.kind,length:e.source.len(),reads:e.health,
            recovery:e.recovery,metrics:e.metrics}).collect())
    }
    pub fn health(&self,id:&str)->Option<SourceHealth>{
        self.entries.get(id).map(|e|e.health)
    }
    /// Explicit source read; invalid caller ranges do not count as I/O.
    pub fn read(&mut self,id:&str,offset:u64,count:usize,max_bytes:usize)->io::Result<Vec<u8>>{
        self.validate_range(id,offset,count,max_bytes)?;
        let mut bytes=vec![0;count];
        self.read_into(id,offset,&mut bytes,max_bytes)?;
        Ok(bytes)
    }
    fn validate_range(&self,id:&str,offset:u64,count:usize,max_bytes:usize)->io::Result<()>{
        let e=self.entries.get(id).ok_or_else(||io::Error::new(io::ErrorKind::NotFound,"source unavailable"))?;
        if count>max_bytes||offset.checked_add(u64::try_from(count).map_err(|_|io::ErrorKind::InvalidInput)?)
            .filter(|end|*end<=e.source.len()).is_none(){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"source request bounds"));
        }
        Ok(())
    }
    /// Reuse caller-owned scratch. On failure its contents are unspecified.
    /// The caller must not consume the buffer before a successful return.
    pub fn read_into(&mut self,id:&str,offset:u64,out:&mut[u8],max_bytes:usize)->io::Result<()>{
        self.validate_range(id,offset,out.len(),max_bytes)?;
        let e=self.entries.get_mut(id).ok_or_else(||io::Error::new(io::ErrorKind::NotFound,"source unavailable"))?;
        let start=std::time::Instant::now();
        let result=read_bounded_into(e.source.as_mut(),offset,out,max_bytes);
        let elapsed=start.elapsed().as_micros().min(u64::MAX as u128)as u64;
        e.metrics.last_read_us=Some(elapsed);
        e.metrics.total_read_us=e.metrics.total_read_us.saturating_add(elapsed);
        match &result{
            Ok(())=>{
                e.metrics.delivered_bytes=e.metrics.delivered_bytes.saturating_add(out.len()as u64);
                e.health.successful_reads=e.health.successful_reads.saturating_add(1);
                e.health.consecutive_failures=0;e.health.last_error=None;
            }
            Err(err)=>{
                e.health.failed_reads=e.health.failed_reads.saturating_add(1);
                e.health.consecutive_failures=e.health.consecutive_failures.saturating_add(1);
                e.health.last_error=Some(err.kind());
            }
        }
        result
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use crate::{storage::MemorySource,source_view::CallbackSource};
    #[test] fn generation_tracks_successful_registry_changes_only(){
        let mut c=SourceCatalog::new(1);
        assert_eq!(c.generation(),0);
        c.register("a".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        assert_eq!(c.generation(),1);
        assert!(c.register("b".into(),SourceKind::Local,MemorySource(b"x")).is_err());
        assert!(c.replace("missing",SourceKind::Local,MemorySource(b"x")).is_err());
        assert!(!c.remove("missing"));
        assert_eq!(c.read("a",0,3,3).unwrap(),b"abc");
        assert_eq!(c.generation(),1);
        c.replace("a",SourceKind::Local,MemorySource(b"def")).unwrap();
        assert_eq!(c.generation(),2);
        assert!(c.remove("a"));
        assert_eq!(c.generation(),3);
        assert!(!c.remove("a"));
        assert_eq!(c.generation(),3);
    }
    #[test] fn bounded_source_status_pages_reject_stale_generation(){
        let mut c=SourceCatalog::new(3);
        for id in ["c","a","b"]{
            c.register(id.into(),SourceKind::Local,MemorySource(b"x")).unwrap();
        }
        let g=c.generation();
        let first=c.status_page(g,0,2).unwrap();
        assert_eq!(first.iter().map(|s|s.id.as_str()).collect::<Vec<_>>(),["a","b"]);
        assert_eq!(c.status_page(g,2,2).unwrap()[0].id,"c");
        assert!(c.status_page(g,3,1).unwrap().is_empty());
        assert!(c.status_page(g,4,1).is_err());
        assert!(c.status_page(g,0,1025).is_err());
        assert!(c.remove("b"));
        assert!(c.status_page(g,0,2).is_err());
    }
    #[test] fn selection_and_bounds(){
        let mut c=SourceCatalog::new(2);
        c.register("local".into(),SourceKind::Local,MemorySource(b"abcd")).unwrap();
        c.register("external".into(),SourceKind::External,CallbackSource::new(4,|_:u64,b:&mut[u8]|{b.fill(7);Ok(())})).unwrap();
        assert_eq!(c.describe("local"),Some((SourceKind::Local,4)));
        assert_eq!(c.read("local",1,2,2).unwrap(),b"bc");
        assert_eq!(c.read("external",0,2,2).unwrap(),vec![7;2]);
        assert!(c.read("external",3,2,2).is_err());
        assert!(c.read("local",0,3,2).is_err());
    }
    #[test] fn health_reports_failure_and_recovery(){
        let mut c=SourceCatalog::new(1);let mut calls=0;
        c.register("external".into(),SourceKind::External,CallbackSource::new(4,move |_:u64,b:&mut[u8]|{
            calls+=1;
            if calls==1{return Err(io::Error::new(io::ErrorKind::TimedOut,"synthetic"));}
            b.fill(7);Ok(())
        })).unwrap();
        assert!(c.read("external",0,5,5).is_err());
        assert_eq!(c.health("external").unwrap().failed_reads,0);
        assert!(c.read("external",0,4,4).is_err());
        assert_eq!(c.health("external").unwrap().last_error,Some(io::ErrorKind::TimedOut));
        assert_eq!(c.read("external",0,4,4).unwrap(),vec![7;4]);
        let h=c.health("external").unwrap();
        assert_eq!((h.successful_reads,h.failed_reads,h.consecutive_failures),(1,1,0));
        assert_eq!(h.last_error,None);
    }
    #[test] fn recovery_diagnostics(){
        let mut c=SourceCatalog::new(1);
        c.register("local".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        assert_eq!(c.statuses()[0].recovery,RecoveryHealth::default());
        assert!(c.reopen("local").is_err());
        let s=c.statuses();
        assert_eq!(s[0].recovery.attempts,1);
        assert_eq!(s[0].recovery.failures,1);
        assert_eq!(s[0].recovery.last_error,Some(io::ErrorKind::Unsupported));
        assert_eq!(s[0].reads.successful_reads,0);
    }
    #[test] fn rejected_recovery_is_counted_as_failure(){
        struct Changing(u64);
        impl ReadSource for Changing{
            fn len(&self)->u64{self.0}
            fn read_exact_at(&mut self,_:u64,_:&mut[u8])->io::Result<()>{Ok(())}
            fn reopen(&mut self)->io::Result<()>{self.0=5;Ok(())}
        }
        let mut c=SourceCatalog::new(1);
        c.register("sample".into(),SourceKind::Local,Changing(4)).unwrap();
        assert_eq!(c.reopen_checked("sample",Some(4)).unwrap_err().kind(),io::ErrorKind::InvalidData);
        let health=c.statuses()[0].recovery;
        assert_eq!((health.attempts,health.successes,health.failures),(1,0,1));
        assert_eq!(health.last_error,Some(io::ErrorKind::InvalidData));
    }
    #[test] fn explicit_replacement_resets_source_state(){
        let mut c=SourceCatalog::new(1);
        assert!(c.is_empty());
        c.register("a".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        assert_eq!((c.len(),c.capacity()),(1,1));
        assert_eq!(c.read("a",0,3,3).unwrap(),b"abc");
        assert_eq!(c.status("a").unwrap().reads.successful_reads,1);
        assert!(c.replace("missing",SourceKind::Local,MemorySource(b"x")).is_err());
        assert_eq!(c.status("a").unwrap().reads.successful_reads,1);
        c.replace("a",SourceKind::External,MemorySource(b"12345")).unwrap();
        assert_eq!(c.describe("a"),Some((SourceKind::External,5)));
        assert_eq!(c.status("a").unwrap().reads,SourceHealth::default());
        assert_eq!(c.status("a").unwrap().recovery,RecoveryHealth::default());
        assert_eq!(c.read("a",0,5,5).unwrap(),b"12345");
        assert!(c.remove("a"));assert!(c.is_empty());
    }
    #[test] fn source_metrics_only_count_real_read_attempts(){
        let mut c=SourceCatalog::new(1);
        c.register("a".into(),SourceKind::Local,MemorySource(b"abcd")).unwrap();
        assert_eq!(c.status("a").unwrap().metrics,SourceMetrics::default());
        assert!(c.read("a",0,5,5).is_err());
        assert_eq!(c.status("a").unwrap().metrics,SourceMetrics::default());
        c.read("a",1,2,2).unwrap();
        let metrics=c.status("a").unwrap().metrics;
        assert_eq!(metrics.delivered_bytes,2);
        assert!(metrics.last_read_us.is_some());
        assert!(metrics.total_read_us>=metrics.last_read_us.unwrap());
        c.replace("a",SourceKind::Local,MemorySource(b"xy")).unwrap();
        assert_eq!(c.status("a").unwrap().metrics,SourceMetrics::default());
    }
    #[test] fn caller_owned_scratch_has_same_accounting(){
        let mut c=SourceCatalog::new(1);
        c.register("a".into(),SourceKind::Local,MemorySource(b"abcd")).unwrap();
        let mut scratch=[0;2];
        c.read_into("a",1,&mut scratch,2).unwrap();
        assert_eq!(&scratch,b"bc");
        assert!(c.read_into("a",3,&mut scratch,2).is_err());
        assert_eq!(c.status("a").unwrap().metrics.delivered_bytes,2);
        assert_eq!(c.health("a").unwrap().successful_reads,1);
        assert_eq!(c.health("a").unwrap().failed_reads,0);
    }
    #[test] fn missing_duplicate_and_removal(){
        let mut c=SourceCatalog::new(1);
        c.register("a".into(),SourceKind::Local,MemorySource(b"a")).unwrap();
        assert!(c.register("a".into(),SourceKind::Local,MemorySource(b"b")).is_err());
        assert!(c.register("b".into(),SourceKind::Local,MemorySource(b"b")).is_err());
        assert!(c.remove("a"));
        assert_eq!(c.read("a",0,1,1).unwrap_err().kind(),io::ErrorKind::NotFound);
    }
}
