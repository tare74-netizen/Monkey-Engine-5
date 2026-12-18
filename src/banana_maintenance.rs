// SPDX-License-Identifier: GPL-3.0-or-later
//! BananaCache maintenance for ordinary immutable byte strings.
//! Dedicated private cache directory, one exclusive writer. Caller supplies
//! already available bytes; no background copying, transport or platform hooks.
use crate::{budget_ledger::BudgetLedger,cache_policy::{Decision,Policy,Proposal},
    disk_cache::{DiskCache,Key,key},inventory::Inventory};
use std::{fs::{self,File,OpenOptions},io::{self,Read,Write},path::{Path,PathBuf}};

pub const DEFAULT_CAPACITY:u64=1024*1024*1024;
pub const CAPACITY_MAGIC:&[u8;8]=b"BCAP0001";
fn invalid(s:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidInput,s)}
const LOCK_MAGIC:&[u8]=b"BANANA-LOCK-2\n";
pub const INIT_MAGIC:&[u8]=b"BANANA-INIT-1\n";
// Keep the inode stable. The OS releases the lock on handle/process exit.
// Legacy or unknown markers are never automatically deleted or converted.
pub struct CacheLock{root:PathBuf,_file:File}
impl CacheLock{
    pub fn take(root:&Path)->io::Result<Self>{
        if !fs::symlink_metadata(root)?.file_type().is_dir(){return Err(invalid("cache root must be a dedicated directory"));}
        let p=root.join("maintenance.lock");
        let (mut f,created)=match OpenOptions::new().read(true).write(true).create_new(true).open(&p){
            Ok(f)=>(f,true),
            Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>{
                let m=fs::symlink_metadata(&p)?;
                if !m.file_type().is_file()||m.len()!=LOCK_MAGIC.len()as u64{
                    return Err(io::Error::new(io::ErrorKind::AlreadyExists,
                        "legacy or incomplete maintenance lock; inspect manually"));
                }
                (OpenOptions::new().read(true).write(true).open(&p)?,false)
            }
            Err(e)=>return Err(e),
        };
        f.try_lock().map_err(io::Error::from)?;
        if !f.metadata()?.is_file(){return Err(invalid("invalid lock file"));}
        if created{
            f.write_all(LOCK_MAGIC)?;f.sync_all()?;
        }else{
            let mut record=Vec::new();
            (&mut f).take(LOCK_MAGIC.len()as u64+1).read_to_end(&mut record)?;
            if record!=LOCK_MAGIC{return Err(invalid("unknown maintenance lock marker"));}
        }
        Ok(Self{root:root.to_path_buf(),_file:f})
    }
    pub fn capacity(&self)->io::Result<u64>{load_capacity(&self.root)}
    /// Retain the same exclusive cache lock for the sparse and digest stores.
    pub fn open_mirror(&self)->io::Result<crate::sparse_mirror::MirrorPool>{
        crate::sparse_mirror::MirrorPool::open(&self.root.join("mirror"))
    }
    /// Open components while the caller retains this exclusive directory lock.
    /// Callers must serialize all use and drop components before the lock.
    pub fn open_title_cache(&self)->io::Result<crate::title_cache::TitleCache>{
        crate::title_cache::TitleCache::open(&self.root.join("title-state"))
    }
    pub fn open_parts(&self,max_entry:usize)->io::Result<(DiskCache,BudgetLedger)>{
        let root=&self.root;
        match fs::symlink_metadata(root.join("initializing")){
            Ok(_)=>return Err(invalid("cache initialization incomplete; preserve directory for manual inspection")),
            Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
            Err(e)=>return Err(e),
        }
        let ledger=BudgetLedger::open(&root.join("budget"))?;
        let data=root.join("data");
        if !fs::symlink_metadata(&data)?.file_type().is_dir(){return Err(invalid("invalid cache data directory"));}
        let sparse_used=self.open_mirror()?.used().saturating_add(self.open_title_cache()?.charged());
        let disk=DiskCache::open(&data,self.capacity()?.saturating_sub(sparse_used),max_entry,ledger.remaining())?;
        Ok((disk,ledger))
    }
}
// Dedicated private directory, with the existing exclusive CLI lock held.
// Legacy directories without a capacity record retain the 1 GiB default.
fn load_capacity(root:&Path)->io::Result<u64>{
    let path=root.join("capacity");
    match fs::symlink_metadata(&path){
        Ok(m) if m.file_type().is_file()&&m.len()==16=>{},
        Ok(_)=>return Err(invalid("invalid cache capacity record")),
        Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(DEFAULT_CAPACITY),
        Err(e)=>return Err(e),
    }
    let mut f=File::open(path)?;
    let mut record=[0u8;16];f.read_exact(&mut record)?;
    let mut extra=[0u8;1];
    if &record[..8]!=CAPACITY_MAGIC||f.read(&mut extra)?!=0{
        return Err(invalid("invalid cache capacity record"));
    }
    let mut value=[0u8;8];value.copy_from_slice(&record[8..]);
    let capacity=u64::from_le_bytes(value);
    if capacity==0{return Err(invalid("zero cache capacity"));}
    Ok(capacity)
}


#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Outcome { Disabled, Denied, Review, Existing, Written }
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Status {
    pub enabled:bool,pub used_bytes:u64,pub free_bytes:u64,
    pub remaining_writes:u64,pub entries:usize,
}
pub struct Maintenance {
    disk:DiskCache,
    ledger:BudgetLedger,
    enabled:bool,
}
impl Maintenance {
    /// The budget ledger must be outside the dedicated data directory.
    /// Both objects require exclusive ownership and serialized maintenance.
    pub fn new(disk:DiskCache,ledger:BudgetLedger)->Self{
        Self{disk,ledger,enabled:false}
    }
    pub fn set_enabled(&mut self,enabled:bool){self.enabled=enabled;}
    pub fn status(&self)->Status{
        Status{enabled:self.enabled,used_bytes:self.disk.used_bytes(),
            free_bytes:self.disk.remaining_capacity(),
            remaining_writes:self.ledger.remaining().min(self.disk.remaining_write_budget()),
            entries:self.disk.location_count()}
    }
    /// Read an already verified-by-digest ordinary cache entry. No writes or
    /// source reads. The caller supplies the independently expected key.
    pub(crate) fn read_cached_into(&self,k:&Key,out:&mut[u8])->io::Result<bool>{
        if !self.enabled{return Ok(false);}
        self.disk.read_exact_into(k,out)
    }
    /// Explicit maintenance check of one cache entry, without a full scan.
    /// No source access and no mutation. A missing entry is not verified.
    pub fn verify_entry(&self,k:&Key)->io::Result<Option<u64>>{
        Ok(self.disk.read(k)?.map(|bytes|bytes.len() as u64))
    }
    /// Explicit verification; never part of a status query or foreground read.
    pub fn inventory(&self,max_entries:usize)->io::Result<Inventory>{
        self.disk.inventory(max_entries)
    }
    /// Explicit maintenance operation; never deletes a verified cache entry.
    pub fn repair_corrupt(&mut self,k:&Key,local_maintenance_allowed:bool)->io::Result<bool>{
        if !self.enabled||!local_maintenance_allowed{return Ok(false);}
        self.disk.remove_corrupt(k)
    }
    /// Persist the write reservation before publishing a new verified entry.
    /// Failed publication does not refund the persistent reservation.
    pub fn offer(&mut self,k:Key,bytes:&[u8],mut policy:Policy,mut proposal:Proposal)->io::Result<Outcome>{
        if !self.enabled{return Ok(Outcome::Disabled);}
        proposal.bytes=bytes.len() as u64;
        let s=self.status();
        policy.remaining_write_budget=policy.remaining_write_budget.min(s.remaining_writes);
        policy.remaining_capacity=policy.remaining_capacity.min(s.free_bytes);
        if !policy.allows_offer(proposal){
            return Ok(Outcome::Denied);
        }
        if self.disk.contains_location(&k){
            // A tracked location is not proof; verify it only on explicit offer.
            return match self.disk.read(&k)?{
                Some(stored) if stored==bytes=>Ok(Outcome::Existing),
                Some(_)=>Err(io::Error::new(io::ErrorKind::InvalidData,"cache input differs from verified entry")),
                None=>Err(io::Error::new(io::ErrorKind::InvalidData,"tracked cache entry missing")),
            };
        }
        match policy.evaluate(proposal){
            Decision::Deny=>return Ok(Outcome::Denied),
            Decision::Review=>return Ok(Outcome::Review),
            Decision::Permit=>{}
        }
        if bytes.is_empty()||key(bytes)!=k{
            return Err(io::Error::new(io::ErrorKind::InvalidData,"cache input digest"));
        }
        self.disk.check_new_entry(&k,bytes.len())?;
        self.ledger.reserve(proposal.bytes)?;
        let written=self.disk.store_verified(&k,bytes)?;
        Ok(if written{Outcome::Written}else{Outcome::Existing})
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use crate::cache_policy::{Mode,FillSource};
    use std::{fs,path::PathBuf};
    struct Temp(PathBuf);
    impl Temp{
        fn new()->Self{
            let p=std::env::temp_dir().join(format!("banana-maintenance-{}-{}",std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
            fs::create_dir(&p).unwrap();Self(p)
        }
    }
    impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
    fn policy()->Policy{Policy{mode:Mode::Automatic,local_writes_allowed:true,paused:false,
        foreground_active:false,foreground_pressure:false,allow_local_background:true,
        allow_network_idle:true,source_available:true,remaining_write_budget:64,remaining_capacity:64}}
    fn proposal()->Proposal{Proposal{source:FillSource::Network,bytes:0,already_ready:false,
        repeated_io_wait:true,manually_approved:false}}
    #[test]fn default_off_and_persistent_budget(){
        let t=Temp::new();let dir=t.0.join("data");let ledger=t.0.join("ledger");
        let mut m=Maintenance::new(DiskCache::open(&dir,64,16,64).unwrap(),BudgetLedger::create(&ledger,8).unwrap());
        let b=b"abc";let k=key(b);
        assert_eq!(m.offer(k,b,policy(),proposal()).unwrap(),Outcome::Disabled);
        m.set_enabled(true);
        assert_eq!(m.offer(k,b,policy(),proposal()).unwrap(),Outcome::Written);
        assert_eq!(m.offer(k,b,policy(),proposal()).unwrap(),Outcome::Existing);
        let mut veto=policy();veto.paused=true;
        assert_eq!(m.offer(k,b,veto,proposal()).unwrap(),Outcome::Denied);
        assert!(!m.repair_corrupt(&k,true).unwrap());
        assert_eq!(m.verify_entry(&k).unwrap(),Some(3));
        assert_eq!(m.verify_entry(&[0;32]).unwrap(),None);
        assert_eq!(m.status().remaining_writes,5);drop(m);
        let m=Maintenance::new(DiskCache::open(&dir,64,16,64).unwrap(),BudgetLedger::open(&ledger).unwrap());
        assert_eq!(m.status().remaining_writes,5);assert_eq!(m.status().used_bytes,3);
        assert!(!m.status().enabled);assert_eq!(m.inventory(8).unwrap().location(&k),Some(3));
    }
    #[test]fn repair_preserves_valid_entries_and_budget(){
        let t=Temp::new();let dir=t.0.join("data");
        let mut m=Maintenance::new(DiskCache::open(&dir,64,16,64).unwrap(),
            BudgetLedger::create(&t.0.join("ledger"),12).unwrap());
        m.set_enabled(true);
        let a=key(b"abc");let b=key(b"xyz");
        assert_eq!(m.offer(a,b"abc",policy(),proposal()).unwrap(),Outcome::Written);
        assert_eq!(m.offer(b,b"xyz",policy(),proposal()).unwrap(),Outcome::Written);
        let name:String=b.iter().map(|v|format!("{v:02x}")).collect();
        fs::write(dir.join(name),b"bad").unwrap();
        assert_eq!(m.inventory(8).unwrap().corrupt().len(),1);
        assert!(!m.repair_corrupt(&b,false).unwrap());
        assert!(!m.repair_corrupt(&a,true).unwrap());
        m.set_enabled(false);
        assert!(!m.repair_corrupt(&b,true).unwrap());
        m.set_enabled(true);
        assert!(m.repair_corrupt(&b,true).unwrap());
        assert_eq!(m.status().remaining_writes,6);
        assert_eq!(m.status().used_bytes,3);
        assert_eq!(m.inventory(8).unwrap().location(&a),Some(3));
        assert_eq!(m.offer(b,b"xyz",policy(),proposal()).unwrap(),Outcome::Written);
        assert_eq!(m.status().remaining_writes,3);
        assert!(m.inventory(8).unwrap().corrupt().is_empty());
    }
    #[test]fn invalid_entry_does_not_consume_budget(){
        let t=Temp::new();let mut m=Maintenance::new(DiskCache::open(&t.0.join("data"),64,3,64).unwrap(),
            BudgetLedger::create(&t.0.join("ledger"),8).unwrap());
        m.set_enabled(true);
        assert!(m.offer(key(b"abcd"),b"abcd",policy(),proposal()).is_err());
        assert_eq!(m.status().remaining_writes,8);
        let k=key(b"abc");
        assert_eq!(m.offer(k,b"abc",policy(),proposal()).unwrap(),Outcome::Written);
        assert!(m.offer(k,b"xyz",policy(),proposal()).is_err());
        assert_eq!(m.status().remaining_writes,5);
    }
    #[test]fn veto_and_review_no_reservation(){
        let t=Temp::new();let mut m=Maintenance::new(DiskCache::open(&t.0.join("data"),64,16,64).unwrap(),
            BudgetLedger::create(&t.0.join("ledger"),8).unwrap());
        m.set_enabled(true);let b=b"abc";let k=key(b);
        let mut p=policy();p.foreground_active=true;
        assert_eq!(m.offer(k,b,p,proposal()).unwrap(),Outcome::Denied);
        p.foreground_active=false;p.mode=Mode::Manual;
        assert_eq!(m.offer(k,b,p,proposal()).unwrap(),Outcome::Review);
        assert!(m.offer([0;32],b,policy(),proposal()).is_err());
        assert_eq!(m.status().remaining_writes,8);assert_eq!(m.status().used_bytes,0);
    }
}
