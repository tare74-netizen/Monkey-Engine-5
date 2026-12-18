// SPDX-License-Identifier: GPL-3.0-or-later
//! Two-tier cache for ordinary immutable content-addressed byte strings.
//! Explicit writes only; no background copying or platform dependencies.
use crate::{cache_policy::{Decision,Policy,Proposal},disk_cache::{key,DiskCache,Key},
    memory_cache::{CacheUsage,MemoryCache},worker_pool::SharedBytes};
use std::{io,sync::Arc};

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Hit { Memory, Disk }
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Store { Denied, Review, Existing, Written }
#[derive(Debug,Clone,Copy,Default,PartialEq,Eq)]
pub struct CacheReads{
    pub memory_hits:u64,
    pub disk_hits:u64,
    pub misses:u64,
    pub errors:u64,
    pub delivered_bytes:u64,
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct CacheSnapshot{
    pub memory:CacheUsage,
    pub disk_bytes:u64,
    pub remaining_capacity:u64,
    pub remaining_write_budget:u64,
    pub reads:CacheReads,
}
pub struct LayeredCache {
    memory:MemoryCache<Key>,
    disk:DiskCache,
    reads:CacheReads,
}
impl LayeredCache {
    pub fn new(disk:DiskCache,memory_bytes:usize,memory_entries:usize)->Self{
        Self{memory:MemoryCache::new(memory_bytes,memory_entries),disk,reads:CacheReads::default()}
    }
    pub fn resize_memory(&mut self,bytes:usize){self.memory.resize(bytes);}
    pub fn resize_memory_limits(&mut self,bytes:usize,entries:usize){
        self.memory.resize_limits(bytes,entries);
    }
    /// Constant-time accounting snapshot; no disk scans or writes.
    pub fn snapshot(&self)->CacheSnapshot{
        CacheSnapshot{memory:self.memory.usage(),disk_bytes:self.disk.used_bytes(),
            remaining_capacity:self.disk.remaining_capacity(),
            remaining_write_budget:self.disk.remaining_write_budget(),reads:self.reads}
    }
    pub fn reset_read_counters(&mut self){self.reads=CacheReads::default();}
    pub fn memory_capacity(&self)->usize{self.memory.capacity()}
    pub fn memory_bytes(&self)->usize{self.memory.used_bytes()}
    /// Current RAM index occupancy and configured entry limit; no I/O.
    pub fn memory_entries(&self)->(usize,usize){(self.memory.len(),self.memory.max_entries())}
    pub fn disk_bytes(&self)->u64{self.disk.used_bytes()}
    pub fn disk_capacity(&self)->u64{self.disk.capacity()}
    pub(crate) fn set_disk_capacity(&mut self,capacity:u64){self.disk.set_capacity(capacity);}
    pub fn remaining_write_budget(&self)->u64{self.disk.remaining_write_budget()}
    pub fn remaining_capacity(&self)->u64{self.disk.remaining_capacity()}
    pub fn inventory(&self,max_entries:usize)->io::Result<crate::inventory::Inventory>{
        self.disk.inventory(max_entries)
    }
    pub fn clear_memory(&mut self){self.memory.clear();}
    /// A disk hit is verified before promotion; corrupt entries return errors.
    /// No persistent writes occur on reads.
    pub fn get(&mut self,k:&Key)->io::Result<Option<(Hit,SharedBytes)>>{
        let result=if let Some(b)=self.memory.get_shared(k){
            Ok(Some((Hit::Memory,b)))
        }else{
            self.disk.read(k).map(|value|value.map(|bytes|{
                let b=Arc::new(bytes);
                self.memory.insert_shared(*k,Arc::clone(&b));
                (Hit::Disk,b)
            }))
        };
        self.record_read(&result);
        result
    }
    /// Read a known-length immutable object. Reject a mismatched length
    /// before promoting a disk entry; never persist anything on lookup.
    pub fn get_exact_len(&mut self,k:&Key,len:usize)->io::Result<Option<(Hit,SharedBytes)>>{
        let result=if let Some(b)=self.memory.get_shared(k){
            if b.len()==len{Ok(Some((Hit::Memory,b)))}
            else{Err(io::Error::new(io::ErrorKind::InvalidInput,"cache request length mismatch"))}
        }else{
            self.disk.read_exact_len(k,len).map(|value|value.map(|bytes|{
                let b=Arc::new(bytes);
                self.memory.insert_shared(*k,Arc::clone(&b));
                (Hit::Disk,b)
            }))
        };
        self.record_read(&result);
        result
    }
    fn record_read(&mut self,result:&io::Result<Option<(Hit,SharedBytes)>>){
        match result{
            Ok(Some((hit,b)))=>{
                match hit{
                    Hit::Memory=>self.reads.memory_hits=self.reads.memory_hits.saturating_add(1),
                    Hit::Disk=>self.reads.disk_hits=self.reads.disk_hits.saturating_add(1),
                }
                self.reads.delivered_bytes=self.reads.delivered_bytes.saturating_add(b.len()as u64);
            }
            Ok(None)=>self.reads.misses=self.reads.misses.saturating_add(1),
            Err(_)=>self.reads.errors=self.reads.errors.saturating_add(1),
        }
    }
    /// A persistent-store decision must check disk rather than a RAM copy.
    /// No promotion, data writes or original-source access.
    pub(crate) fn verify_disk_entry(&self,k:&Key)->io::Result<bool>{
        Ok(self.disk.read(k)?.is_some())
    }
    pub fn next_location(&self,after:Option<&Key>)->Option<Key>{self.disk.next_location(after)}
    /// Verify one disk entry, bypassing RAM. `None` means tracked but missing.
    pub fn verify_disk(&self,k:&Key)->io::Result<Option<()>>{Ok(self.disk.read(k)?.map(drop))}
    /// Explicit maintenance; never remove a verified disk entry.
    /// Caller supplies local maintenance permission, not a remote suggestion.
    pub fn remove_corrupt(&mut self,k:&Key,local_maintenance_allowed:bool)->io::Result<bool>{
        if !local_maintenance_allowed{
            return Err(io::Error::new(io::ErrorKind::PermissionDenied,"local maintenance disabled"));
        }
        let removed=self.disk.remove_corrupt(k)?;
        if removed {self.memory.invalidate(k);}
        Ok(removed)
    }
    /// Explicit store of caller-supplied bytes in a private cache directory.
    /// Policy is a local snapshot; caller must serialize policy changes and writes.
    pub fn store(&mut self,k:Key,bytes:SharedBytes,policy:Policy,proposal:Proposal)->io::Result<Store>{
        if bytes.is_empty() || key(bytes.as_slice())!=k{
            return Err(io::Error::new(io::ErrorKind::InvalidData,"invalid digest or empty data"));
        }
        self.store_verified(k,bytes,policy,proposal)
    }
    /// Reject known impossible new entries before the caller reserves its
    /// persistent write budget. A missing tracked entry requires reconciliation.
    pub(crate) fn check_new_entry(&self,k:&Key,len:usize)->io::Result<()>{
        self.disk.check_new_entry(k,len)
    }
    pub(crate) fn store_verified(&mut self,k:Key,bytes:SharedBytes,policy:Policy,mut proposal:Proposal)->io::Result<Store>{
        if bytes.is_empty(){return Err(io::Error::new(io::ErrorKind::InvalidData,"empty data"));}
        proposal.bytes=u64::try_from(bytes.len()).map_err(|_|io::ErrorKind::InvalidInput)?;
        match policy.evaluate(proposal){
            Decision::Deny=>return Ok(Store::Denied),
            Decision::Review=>return Ok(Store::Review),
            Decision::Permit=>{}
        }
        let written=self.disk.store_verified(&k,bytes.as_slice())?;
        self.memory.insert_shared(k,bytes);
        Ok(if written{Store::Written}else{Store::Existing})
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use crate::cache_policy::{Mode,FillSource};
    use std::{fs,path::PathBuf,sync::atomic::{AtomicU64,Ordering}};
    static NEXT:AtomicU64=AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp{
        fn new()->Self{
            let p=std::env::temp_dir().join(format!("monkey-layered-{}-{}",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
            fs::create_dir(&p).unwrap();Self(p)
        }
    }
    impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
    fn policy()->Policy{Policy{mode:Mode::Automatic,local_writes_allowed:true,paused:false,
        foreground_active:false,foreground_pressure:false,allow_local_background:true,
        allow_network_idle:true,source_available:true,remaining_write_budget:64,remaining_capacity:64}}
    fn proposal()->Proposal{Proposal{source:FillSource::LocalRemovable,bytes:0,already_ready:false,
        repeated_io_wait:true,manually_approved:false}}
    #[test] fn promotion_and_shared_hits(){
        let t=Temp::new();
        let mut c=LayeredCache::new(DiskCache::open(&t.0,64,16,64).unwrap(),16,2);
        let b=Arc::new(b"abc".to_vec());let k=key(b.as_slice());
        assert_eq!(c.store(k,Arc::clone(&b),policy(),proposal()).unwrap(),Store::Written);
        let (hit,got)=c.get(&k).unwrap().unwrap();
        assert_eq!(hit,Hit::Memory);assert!(Arc::ptr_eq(&got,&b));
        assert_eq!(c.memory_entries(),(1,2));
        c.clear_memory();
        assert_eq!(c.memory_entries(),(0,2));
        let (hit,got)=c.get(&k).unwrap().unwrap();assert_eq!(hit,Hit::Disk);
        assert_eq!(got.as_slice(),b"abc");
        let (hit,next)=c.get(&k).unwrap().unwrap();
        assert_eq!(hit,Hit::Memory);assert!(Arc::ptr_eq(&got,&next));
        assert_eq!(c.remaining_write_budget(),61);
    }
    #[test] fn bounded_lookup_and_accounting(){
        let t=Temp::new();
        let mut c=LayeredCache::new(DiskCache::open(&t.0,64,16,64).unwrap(),16,2);
        let b=Arc::new(b"abc".to_vec());let k=key(b.as_slice());
        c.store(k,b,policy(),proposal()).unwrap();
        assert_eq!(c.get_exact_len(&k,3).unwrap().unwrap().0,Hit::Memory);
        assert!(c.get_exact_len(&k,2).is_err());
        c.clear_memory();
        assert!(c.get_exact_len(&k,2).is_err());
        assert_eq!(c.memory_bytes(),0);
        assert_eq!(c.get_exact_len(&k,3).unwrap().unwrap().0,Hit::Disk);
        assert!(c.get(&[0;32]).unwrap().is_none());
        let s=c.snapshot();
        assert_eq!(s.reads,CacheReads{memory_hits:1,disk_hits:1,misses:1,errors:2,delivered_bytes:6});
        assert_eq!(s.remaining_write_budget,61);
        c.resize_memory_limits(0,0);
        assert_eq!(c.snapshot().memory,CacheUsage::default());
        c.reset_read_counters();
        assert_eq!(c.snapshot().reads,CacheReads::default());
        assert_eq!(c.disk_bytes(),3);
    }
    #[test] fn write_veto_and_manual_review(){
        let t=Temp::new();
        let mut c=LayeredCache::new(DiskCache::open(&t.0,64,16,64).unwrap(),16,2);
        let b=Arc::new(b"abc".to_vec());let k=key(b.as_slice());
        let mut p=policy();p.local_writes_allowed=false;
        assert_eq!(c.store(k,Arc::clone(&b),p,proposal()).unwrap(),Store::Denied);
        p.local_writes_allowed=true;p.mode=Mode::Manual;
        assert_eq!(c.store(k,b,p,proposal()).unwrap(),Store::Review);
        assert_eq!(c.disk_bytes(),0);assert!(c.get(&k).unwrap().is_none());
    }
    #[test] fn corrupt_disk_entry_not_promoted(){
        let t=Temp::new();
        let mut c=LayeredCache::new(DiskCache::open(&t.0,64,16,64).unwrap(),16,2);
        let b=Arc::new(b"abc".to_vec());let k=key(b.as_slice());
        c.store(k,b,policy(),proposal()).unwrap();c.clear_memory();
        let p=fs::read_dir(&t.0).unwrap().next().unwrap().unwrap().path();
        fs::write(p,b"bad").unwrap();
        assert!(c.get(&k).is_err());assert_eq!(c.memory_bytes(),0);
    }
    #[test] fn cached_encoded_bytes_feed_persistent_decoder(){
        use crate::{decoder::{Codec,Limits},worker_pool::{Job,PoolConfig,WorkerPool}};
        let t=Temp::new();
        let data=vec![42u8;1024];
        let packed=Arc::new(zstd::bulk::compress(&data,3).unwrap());
        let k=key(packed.as_slice());
        let mut c=LayeredCache::new(DiskCache::open(&t.0,64,64,64).unwrap(),128,2);
        assert_eq!(c.store(k,packed,policy(),proposal()).unwrap(),Store::Written);
        c.clear_memory();
        let (hit,input)=c.get(&k).unwrap().unwrap();
        assert_eq!(hit,Hit::Disk);
        let mut pool=WorkerPool::new(PoolConfig{max_workers:2,max_jobs:2,max_input_bytes:1024,
            max_output_bytes:2048,decoder:Limits{max_input:128,max_output:1024}}).unwrap();
        let out=pool.execute(vec![Job{codec:Codec::Zstd,packed:input,decoded_len:data.len()}],2).unwrap();
        assert_eq!(out[0].as_slice(),data.as_slice());
        assert_eq!(c.disk_bytes()+c.remaining_write_budget(),64);
    }
    #[test] fn explicit_corruption_repair_respects_local_permission(){
        let t=Temp::new();
        let mut c=LayeredCache::new(DiskCache::open(&t.0,64,16,64).unwrap(),16,2);
        let b=Arc::new(b"abc".to_vec());let k=key(b.as_slice());
        c.store(k,Arc::clone(&b),policy(),proposal()).unwrap();
        assert!(!c.remove_corrupt(&k,true).unwrap());
        let p=fs::read_dir(&t.0).unwrap().next().unwrap().unwrap().path();
        fs::write(&p,b"bad").unwrap();
        assert_eq!(c.remove_corrupt(&k,false).unwrap_err().kind(),io::ErrorKind::PermissionDenied);
        assert!(p.exists());
        assert!(c.remove_corrupt(&k,true).unwrap());
        assert!(c.get(&k).unwrap().is_none());
        assert_eq!(c.store(k,b,policy(),proposal()).unwrap(),Store::Written);
        assert_eq!(c.remaining_write_budget(),58);
    }
    #[test] fn budget_and_digest(){
        let t=Temp::new();
        let mut c=LayeredCache::new(DiskCache::open(&t.0,64,16,2).unwrap(),16,2);
        let b=Arc::new(b"abc".to_vec());let k=key(b.as_slice());
        assert!(c.store(k,Arc::clone(&b),policy(),proposal()).is_err());
        assert!(c.store([0;32],b,policy(),proposal()).is_err());
        assert_eq!(c.disk_bytes(),0);assert_eq!(c.memory_bytes(),0);
    }
}
