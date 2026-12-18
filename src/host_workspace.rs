// SPDX-License-Identifier: GPL-3.0-or-later
//! Unified status and opt-in cache maintenance for ordinary host datasets.
//! No platform integration, transport or automatic copying.
use crate::{assistance_preferences::Preferences,banana_maintenance::{Maintenance,Outcome,Status as CacheStatus},
    cache_policy::{FillSource,Mode,Policy,Proposal},disk_cache::{Key,key},
    decoder::{Decoder,Limits},
    learning::{Learning,Evidence,LearningReport},guard::{Guard,GuardReport,Bottleneck,BatchTiming},
    read_session::{Session,State,Status as SessionStatus},source_catalog::{SourceKind,SourceStatus}};
use std::{io,path::{Path,PathBuf},time::Instant};

#[derive(Debug,Clone,Copy,Default,PartialEq,Eq)]
pub struct CacheReads{
    pub hits:u64,
    pub misses:u64,
    pub errors:u64,
    pub delivered_bytes:u64,
}
pub struct Workspace<'a>{
    session:Session<'a>,
    maintenance:Maintenance,
    preferences:Preferences,
    mode:Mode,
    writes_allowed:bool,
    paused:bool,
    pressure:bool,
    foreground_active:bool,
    cache_reads:CacheReads,
    learning:Option<Learning>,
    learning_profile:Option<PathBuf>,
    guard:Guard,
    frame_decoder:Option<Decoder>,
}
#[derive(Debug,Clone)]
pub struct Status{
    pub session:SessionStatus,
    pub cache:CacheStatus,
    pub selected_assistance:bool,
    pub writes_allowed:bool,
    pub maintenance_paused:bool,
    pub pressure:bool,
    pub foreground_active:bool,
    pub cache_reads:CacheReads,
    pub learning_enabled:bool,
    pub learning:Option<LearningReport>,
    pub diagnostics:GuardReport,
    pub bottleneck:Bottleneck,
}
impl<'a> Workspace<'a>{
    pub fn new(session:Session<'a>,maintenance:Maintenance)->Self{
        let mut this=Self{session,maintenance,preferences:Preferences::default(),mode:Mode::Manual,
            writes_allowed:false,paused:false,pressure:false,foreground_active:false,cache_reads:CacheReads::default(),learning:None,learning_profile:None,guard:Guard::default(),frame_decoder:None};
        this.sync_enabled();this
    }
    fn eligible(&self,id:&str)->bool{
        matches!(self.session.describe(id),Some((SourceKind::External,_)))
    }
    fn selected_assistance(&self)->bool{
        self.session.status().source.as_deref().is_some_and(|id|self.eligible(id)&&self.preferences.enabled(id))
    }
    fn sync_enabled(&mut self){
        let enabled=self.selected_assistance();
        self.maintenance.set_enabled(enabled);
    }
    /// In-memory preference for an ordinary external dataset. Local-only
    /// sources are not eligible. No claim about the actual transport is made.
    pub fn set_assistance(&mut self,id:&str,on:bool)->io::Result<()>{
        if !self.eligible(id){return Err(io::Error::new(io::ErrorKind::InvalidInput,"external source required"));}
        self.preferences.set(id,on)?;
        self.sync_enabled();Ok(())
    }
    /// Load only explicit dataset preferences. Local write permission is
    /// reset even after successful loading; an invalid file leaves state intact.
    pub fn load_preferences(&mut self,path:&Path)->io::Result<()>{
        let next=Preferences::load(path)?;
        self.preferences=next;self.writes_allowed=false;self.sync_enabled();Ok(())
    }
    pub fn save_preferences(&self,path:&Path)->io::Result<()>{
        self.preferences.save(path)
    }
    /// Optional, bounded diagnostic observations of verified ordinary reads.
    /// No prefetch, automatic writes, or transport is started by this setting.
    pub fn enable_learning(&mut self,max_entries:usize,slow_us:u64)->io::Result<()>{
        if !(1..=65536).contains(&max_entries)||slow_us==0{
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"learning bounds"));
        }
        if self.learning_profile.is_some(){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,
                "finish or explicitly discard the managed learning profile first"));
        }
        self.learning=Some(Learning::new(max_entries,slow_us));self.learning_profile=None;Ok(())
    }

    pub fn save_learning_report(
        &self,
        path: &std::path::Path,
    ) -> std::io::Result<()> {
        let learning = self.learning.as_ref().ok_or_else(|| {
            std::io::Error::other("Learning is disabled")
        })?;
        learning.report().save_snapshot(path)
    }

    /// Save private learning observations for the caller's ordinary-data profile.
    /// The caller must own the destination directory and keep it separate from source data.
    pub fn save_learning_state(&self,path:&std::path::Path)->std::io::Result<()>{
        self.learning.as_ref().ok_or_else(||std::io::Error::other("Learning is disabled"))?.save_state(path)
    }
    /// Restore observations into an unmanaged Learning instance with matching settings,
    /// after explicitly selecting the dataset.
    /// Managed profiles are loaded by select_with_learning. This prevents
    /// observations from a different profile being saved over the active one.
    /// Does not enable persistent writes or any other maintenance action.
    pub fn restore_learning_state(&mut self,path:&std::path::Path)->std::io::Result<()>{
        if self.session.status().state==State::Idle{
            return Err(io::Error::new(io::ErrorKind::InvalidInput,
                "select a dataset before restoring unmanaged learning state"));
        }
        if self.learning_profile.is_some(){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,
                "managed learning profile must be selected through its session"));
        }
        self.learning.as_mut().ok_or_else(||std::io::Error::other("Learning is disabled"))?.restore_state(path)
    }
    /// Explicitly discard in-memory observations and detach the profile.
    /// Use finish_session or checkpoint_learning first to preserve observations.
    pub fn disable_learning(&mut self){self.learning=None;self.learning_profile=None;}
    pub fn learning_evidence(&self,k:&Key)->Option<Evidence>{
        self.learning.as_ref().and_then(|l|l.evidence(k))
    }
    /// Current observation-table occupancy and capacity; no scan or I/O.
    /// None indicates that learning is disabled.
    pub fn learning_occupancy(&self)->Option<(usize,usize)>{
        self.learning.as_ref().map(|l|(l.tracked_entries(),l.entry_limit()))
    }
    /// Constant-time aggregate snapshot of retained observations.
    /// No source identities or payload bytes are included.
    pub fn learning_report(&self)->Option<LearningReport>{
        self.learning.as_ref().map(Learning::report)
    }
    pub fn set_write_permission(&mut self,on:bool){self.writes_allowed=on;}
    pub fn set_mode(&mut self,mode:Mode){self.mode=mode;}
    pub fn set_workload(&mut self,active:bool,pressure:bool){
        if pressure&&!self.pressure{self.guard.record_pressure();}
        self.foreground_active=active;self.pressure=pressure;self.guard.set_workload(active,pressure);
    }
    pub fn set_maintenance_paused(&mut self,paused:bool){self.paused=paused;self.guard.set_paused(paused);}
    pub fn select(&mut self,id:&str)->io::Result<()>{
        self.session.select(id)?;self.cache_reads=CacheReads::default();
        // Measurements describe the selected session, not a previous dataset.
        // Keep the caller's current workload and maintenance restrictions.
        self.guard=Guard::default();
        self.guard.set_workload(self.foreground_active,self.pressure);
        self.guard.set_paused(self.paused);
        if self.pressure{self.guard.record_pressure();}
        if let Some(l)=&mut self.learning{l.clear();}
        self.sync_enabled();Ok(())
    }
    /// Open an ordinary data session with its explicitly chosen private profile.
    /// Load before selecting so corrupt profiles cannot partially change the session.
    pub fn select_with_learning(&mut self,id:&str,path:&Path,max_entries:usize,slow_us:u64)->io::Result<()>{
        if self.session.status().state!=State::Idle{
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"close previous session first"));
        }
        let profile=Learning::open_profile(path,max_entries,slow_us)?;
        self.select(id)?;
        self.learning=Some(profile);
        self.learning_profile=Some(path.to_path_buf());
        Ok(())
    }
    /// Explicit checkpoint outside the read path. No periodic writes.
    pub fn checkpoint_learning(&self)->io::Result<()>{
        let path=self.learning_profile.as_deref().ok_or_else(||io::Error::new(io::ErrorKind::InvalidInput,"no persistent learning profile"))?;
        self.save_learning_state(path)
    }
    /// Normal managed session completion; save first and keep the session
    /// available for retry if saving fails. No write permission is restored.
    pub fn finish_session(&mut self)->io::Result<()>{
        if self.learning_profile.is_some(){self.checkpoint_learning()?;}
        self.close();Ok(())
    }
    /// Close without saving; legacy callers manage persistence explicitly.
    pub fn close(&mut self){
        self.session.close();self.frame_decoder=None;self.learning_profile=None;self.sync_enabled();
    }
    pub fn pause_reads(&mut self)->io::Result<()>{self.session.pause()}
    pub fn resume_reads(&mut self)->io::Result<()>{self.session.resume()}
    pub fn recover(&mut self)->io::Result<()>{self.session.recover()}
    pub fn read(&mut self,offset:u64,count:usize)->io::Result<Vec<u8>>{
        self.session.read(offset,count)
    }
    pub fn read_into(&mut self,offset:u64,out:&mut[u8])->io::Result<()>{
        self.session.read_into(offset,out)
    }
    /// Read a range of ordinary immutable data using a trusted expected digest
    /// supplied by the caller for this exact source and range. Cache errors
    /// fall back to the original source; no data is written by this method.
    /// The unverified local read path remains unchanged.
    pub fn read_verified(&mut self,offset:u64,count:usize,expected:&Key)->io::Result<Vec<u8>>{
        self.session.validate_read(offset,count)?;
        let mut bytes=vec![0;count];
        self.read_verified_into(offset,&mut bytes,expected)?;
        Ok(bytes)
    }
    /// Reuse caller scratch for independently verified ordinary data.
    /// No persistent writes. Scratch must be discarded on failure.
    pub fn read_verified_into(&mut self,offset:u64,out:&mut[u8],expected:&Key)->io::Result<()>{
        self.session.validate_read(offset,out.len())?;
        if self.selected_assistance(){
            match self.maintenance.read_cached_into(expected,out){
                Ok(true)=>{
                    self.cache_reads.hits=self.cache_reads.hits.saturating_add(1);
                    self.cache_reads.delivered_bytes=self.cache_reads.delivered_bytes.saturating_add(out.len()as u64);
                    return Ok(());
                }
                Ok(false)=>self.cache_reads.misses=self.cache_reads.misses.saturating_add(1),
                Err(_)=>self.cache_reads.errors=self.cache_reads.errors.saturating_add(1),
            }
        }
        let start=Instant::now();
        self.session.read_into(offset,out)?;
        let wait_us=start.elapsed().as_micros().min(u64::MAX as u128)as u64;
        if key(out)!=*expected{return Err(io::Error::new(io::ErrorKind::InvalidData,"source digest mismatch"));}
        if let Some(l)=&mut self.learning{l.observe(*expected,wait_us);}
        Ok(())
    }
    /// Standard compressed ordinary data with caller-supplied trusted packed
    /// identity. Cache stores encoded bytes; only successful decode is returned.
    /// No additional decoded digest and no implicit persistent writes.
    pub fn read_standard_frame(&mut self,offset:u64,packed_len:usize,decoded_len:usize,expected:&Key)->io::Result<Vec<u8>>{
        const MAX:usize=16*1024*1024;
        if packed_len==0||packed_len>MAX||decoded_len>MAX{
            self.guard.record_failure(false);
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"frame bounds"));
        }
        let start=Instant::now();
        let bytes=match self.read_verified(offset,packed_len,expected){
            Ok(b)=>b,Err(e)=>{self.guard.record_failure(e.kind()==io::ErrorKind::InvalidData);return Err(e);}
        };
        let input_us=start.elapsed().as_micros().min(u64::MAX as u128) as u64;
        let processing=Instant::now();
        if self.frame_decoder.is_none(){
            match Decoder::new(Limits{max_input:MAX,max_output:MAX}){
                Ok(decoder)=>self.frame_decoder=Some(decoder),
                Err(e)=>{self.guard.record_failure(false);return Err(e.into());}
            }
        }
        let decoder=self.frame_decoder.as_mut().expect("initialized frame decoder");
        let output=match decoder.decode_standard_owned(&bytes,decoded_len){
            Ok(bytes)=>bytes,
            Err(e)=>{self.guard.record_failure(true);return Err(e.into());}
        };
        self.guard.record_success(BatchTiming{input_us,processing_us:processing.elapsed().as_micros().min(u64::MAX as u128) as u64,bytes:decoded_len as u64});
        Ok(output)
    }
    /// Read-only catalogue occupancy and selected-source diagnostics.
    pub fn source_occupancy(&self)->(usize,usize){self.session.source_occupancy()}
    pub fn selected_source_status(&self)->Option<SourceStatus>{self.session.selected_source_status()}
    pub fn source_statuses(&self)->Vec<SourceStatus>{self.session.source_statuses()}
    pub fn status(&self)->Status{
        Status{session:self.session.status(),cache:self.maintenance.status(),
            selected_assistance:self.selected_assistance(),writes_allowed:self.writes_allowed,
            maintenance_paused:self.paused,pressure:self.pressure,foreground_active:self.foreground_active,cache_reads:self.cache_reads,learning_enabled:self.learning.is_some(),
            learning:self.learning_report(),diagnostics:self.guard.report(),bottleneck:self.guard.bottleneck()}
    }
    /// Explicit maintenance of an ordinary private cache entry. Reconcile a
    /// missing entry or remove a corrupt one, never an original source file.
    /// No implicit repair or copying on the foreground read path.
    pub fn repair_cache_entry(&mut self,k:&Key)->io::Result<bool>{
        if !self.selected_assistance()||!self.writes_allowed||self.paused||self.pressure
            ||self.foreground_active||self.session.status().state!=State::Ready
            ||matches!(self.mode,Mode::Disabled|Mode::LearnOnly){
            return Ok(false);
        }
        self.maintenance.repair_corrupt(k,true)
    }
    /// Offer already available ordinary bytes using observed evidence rather
    /// than a caller assertion about repeated waits. Explicit opt-in only.
    pub fn offer_observed(&mut self,k:Key,bytes:&[u8],source:FillSource,available:bool,
        manually_approved:bool)->io::Result<Outcome>{
        let repeated=self.learning.as_ref().is_some_and(|l|l.repeated_wait(&k));
        self.offer(k,bytes,source,available,repeated,manually_approved)
    }
    /// Explicit local maintenance of already available ordinary immutable bytes.
    /// No source acquisition or background task. The caller must supply the
    /// independently expected content digest and actual source availability.
    pub fn offer(&mut self,k:Key,bytes:&[u8],source:FillSource,available:bool,
        repeated_io_wait:bool,manually_approved:bool)->io::Result<Outcome>{
        if !self.selected_assistance(){return Ok(Outcome::Disabled);}
        if self.session.status().state!=State::Ready{return Ok(Outcome::Denied);}
        let s=self.maintenance.status();
        let policy=Policy{mode:self.mode,local_writes_allowed:self.writes_allowed,
            paused:self.paused,foreground_active:self.foreground_active,foreground_pressure:self.pressure,
            allow_local_background:true,allow_network_idle:true,source_available:available,
            remaining_write_budget:s.remaining_writes,remaining_capacity:s.free_bytes};
        if !self.writes_allowed||self.paused||self.pressure||!available
            ||matches!(self.mode,Mode::Disabled|Mode::LearnOnly)
            ||(source==FillSource::Network&&self.foreground_active){
            return Ok(Outcome::Denied);
        }
        let proposal=Proposal{source,bytes:bytes.len() as u64,already_ready:false,repeated_io_wait,manually_approved};
        self.maintenance.offer(k,bytes,self.guard.restrict(policy),proposal)
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use crate::{storage::MemorySource,source_catalog::SourceCatalog,
        budget_ledger::BudgetLedger,disk_cache::{DiskCache,key}};
    use std::{fs,path::PathBuf};
    struct Temp(PathBuf);
    impl Temp{
        fn new()->Self{
            let p=std::env::temp_dir().join(format!("monkey-workspace-{}-{}",std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
            fs::create_dir(&p).unwrap();Self(p)
        }
    }
    impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
    #[test]fn unmanaged_learning_restore_requires_selected_dataset(){
        let t=Temp::new();
        let mut c=SourceCatalog::new(1);
        c.register("ordinary".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        let m=Maintenance::new(DiskCache::open(&t.0.join("data"),64,16,64).unwrap(),
            BudgetLedger::create(&t.0.join("ledger"),8).unwrap());
        let mut w=Workspace::new(Session::new(c,8).unwrap(),m);
        let k=key(b"abc");
        let p=t.0.join("profile");
        let mut l=Learning::new(8,1);
        l.observe(k,20);
        l.save_state(&p).unwrap();
        w.enable_learning(8,1).unwrap();
        assert_eq!(w.restore_learning_state(&p).unwrap_err().kind(),io::ErrorKind::InvalidInput);
        assert_eq!(w.learning_report().unwrap().reads,0);
        w.select("ordinary").unwrap();
        w.restore_learning_state(&p).unwrap();
        assert_eq!(w.learning_evidence(&k).unwrap().reads,1);
        w.read_verified(0,3,&k).unwrap();
        assert_eq!(w.learning_report().unwrap().reads,2);
        w.close();
        w.select("ordinary").unwrap();
        assert_eq!(w.learning_report().unwrap().reads,0);
    }
    #[test]fn verified_cache_hit_miss_and_corruption(){
        let t=Temp::new();let dir=t.0.join("data");
        let mut c=SourceCatalog::new(1);
        c.register("external".into(),SourceKind::External,MemorySource(b"abcdef")).unwrap();
        let m=Maintenance::new(DiskCache::open(&dir,64,16,64).unwrap(),
            BudgetLedger::create(&t.0.join("ledger"),8).unwrap());
        let mut w=Workspace::new(Session::new(c,8).unwrap(),m);
        w.select("external").unwrap();w.set_assistance("external",true).unwrap();
        w.set_write_permission(true);
        let k=key(b"abc");
        w.enable_learning(8,1).unwrap();
        assert_eq!(w.offer(k,b"abc",FillSource::Network,true,true,true).unwrap(),Outcome::Written);
        let mut scratch=[0;3];w.read_verified_into(0,&mut scratch,&k).unwrap();
        assert_eq!(&scratch,b"abc");
        assert_eq!(w.status().session.health.unwrap().successful_reads,0);
        assert_eq!(w.source_statuses()[0].reads.successful_reads,0);
        assert_eq!(w.status().cache_reads.hits,1);
        assert!(w.learning_evidence(&k).is_none());
        assert_eq!(w.status().cache_reads.delivered_bytes,3);
        w.read_verified_into(3,&mut scratch,&key(b"def")).unwrap();
        assert_eq!(&scratch,b"def");
        assert_eq!(w.status().cache_reads.misses,1);
        assert_eq!(w.learning_evidence(&key(b"def")).unwrap().reads,1);
        assert_eq!(w.status().session.health.unwrap().successful_reads,1);
        assert!(w.read_verified(5,3,&k).is_err());
        w.pause_reads().unwrap();assert!(w.read_verified(0,3,&k).is_err());w.resume_reads().unwrap();
        let p=fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
        fs::write(p,b"BAD").unwrap();
        w.read_verified_into(0,&mut scratch,&k).unwrap();
        assert_eq!(&scratch,b"abc");
        assert_eq!(w.status().cache_reads.errors,1);
        assert_eq!(w.status().session.health.unwrap().successful_reads,2);
        assert!(w.read_verified(3,3,&key(b"wrong")).is_err());
        assert_eq!(w.status().cache.remaining_writes,5);
        assert_eq!(w.learning_evidence(&k).unwrap().reads,1);
        assert!(w.learning_evidence(&key(b"wrong")).is_none());
        let report=w.learning_report().unwrap();
        assert_eq!(report.reads,2);assert_eq!(report.tracked_entries,2);
        w.disable_learning();assert!(w.learning_report().is_none());
        assert_eq!(w.learning_occupancy(),None);
    }
    #[test]fn standard_frame_cache_end_to_end(){
        let t=Temp::new();
        let raw=b"ordinary compressed data ordinary compressed data";
        let packed=zstd::bulk::compress(raw,3).unwrap();
        let k=key(&packed);
        let mut c=SourceCatalog::new(1);
        c.register("external".into(),SourceKind::External,MemorySource(&packed)).unwrap();
        let m=Maintenance::new(DiskCache::open(&t.0.join("data"),1024,1024,1024).unwrap(),
            BudgetLedger::create(&t.0.join("ledger"),1024).unwrap());
        let mut w=Workspace::new(Session::new(c,1024).unwrap(),m);
        w.select("external").unwrap();
        assert_eq!(w.read_standard_frame(0,packed.len(),raw.len(),&k).unwrap(),raw);
        assert_eq!(w.status().cache_reads.hits,0);
        w.set_assistance("external",true).unwrap();w.set_write_permission(true);
        assert_eq!(w.offer(k,&packed,FillSource::Network,true,true,true).unwrap(),Outcome::Written);
        assert_eq!(w.read_standard_frame(0,packed.len(),raw.len(),&k).unwrap(),raw);
        assert_eq!(w.status().cache_reads.hits,1);
        assert_eq!(w.status().session.health.unwrap().successful_reads,1);
        assert!(w.read_standard_frame(0,packed.len(),raw.len()+1,&k).is_err());
        assert_eq!(w.status().diagnostics.successful,2);
        assert_eq!(w.status().diagnostics.failed,1);
    }
    #[test]fn combined_status_and_local_veto(){
        let t=Temp::new();
        let mut c=SourceCatalog::new(2);
        c.register("local".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        c.register("external".into(),SourceKind::External,MemorySource(b"abc")).unwrap();
        let m=Maintenance::new(DiskCache::open(&t.0.join("data"),64,16,64).unwrap(),
            BudgetLedger::create(&t.0.join("ledger"),8).unwrap());
        let mut w=Workspace::new(Session::new(c,8).unwrap(),m);
        let b=b"abc";let k=key(b);
        assert!(w.set_assistance("local",true).is_err());
        w.select("external").unwrap();
        assert_eq!(w.offer(k,b,FillSource::Network,true,true,true).unwrap(),Outcome::Disabled);
        w.set_assistance("external",true).unwrap();
        assert!(w.status().selected_assistance);
        assert_eq!(w.offer(k,b,FillSource::Network,true,true,true).unwrap(),Outcome::Denied);
        w.set_write_permission(true);
        w.set_workload(true,false);
        assert_eq!(w.offer(k,b,FillSource::Network,true,true,true).unwrap(),Outcome::Denied);
        w.set_workload(false,true);
        assert_eq!(w.offer(k,b,FillSource::LocalRemovable,true,true,true).unwrap(),Outcome::Denied);
        w.set_workload(false,false);
        assert_eq!(w.offer(k,b,FillSource::Network,true,true,false).unwrap(),Outcome::Review);
        assert_eq!(w.offer(k,b,FillSource::Network,true,true,true).unwrap(),Outcome::Written);
        assert_eq!(w.read(0,3).unwrap(),b);
        assert_eq!(w.status().cache.remaining_writes,5);
        assert_eq!(w.status().session.delivered,3);
        w.pause_reads().unwrap();
        assert_eq!(w.offer(k,b,FillSource::Network,true,true,true).unwrap(),Outcome::Denied);
        w.resume_reads().unwrap();w.close();w.select("local").unwrap();
        assert!(!w.status().cache.enabled);assert_eq!(w.status().cache.used_bytes,3);
        w.close();w.select("external").unwrap();assert!(w.status().selected_assistance);
        let settings=t.0.join("assistance");w.save_preferences(&settings).unwrap();
        w.set_assistance("external",false).unwrap();assert!(!w.status().selected_assistance);
        w.load_preferences(&settings).unwrap();assert!(w.status().selected_assistance);
        assert!(!w.status().writes_allowed);
        assert_eq!(w.offer(k,b,FillSource::Network,true,true,true).unwrap(),Outcome::Denied);
    }
}
