// SPDX-License-Identifier: GPL-3.0-or-later
//! Generic content-addressed cache for ordinary immutable byte strings.
//! Use a private, dedicated directory with one writer and no external mutation.
//! No eviction, source-file modification, policy bypass or background copying.
use sha2::{Digest,Sha256};
use std::{collections::BTreeMap,time::{Duration,Instant},fs::{self, File, OpenOptions},io::{self,Read,Write},path::{Path,PathBuf},
    sync::atomic::{AtomicU64,Ordering}};
static SEQUENCE: AtomicU64 = AtomicU64::new(0);
pub type Key = [u8;32];
pub fn key(bytes:&[u8])->Key { Sha256::digest(bytes).into() }
fn name(k:&Key)->String { k.iter().map(|b|format!("{b:02x}")).collect() }
fn pending_name(n:&str)->bool {
    let Some(rest)=n.strip_prefix(".pending-") else { return false; };
    let Some((pid,seq))=rest.split_once('-') else { return false; };
    pid.parse::<u32>().is_ok() && seq.parse::<u64>().is_ok()
        && !pid.is_empty() && !seq.is_empty()
        && pid.bytes().all(|b|b.is_ascii_digit()) && seq.bytes().all(|b|b.is_ascii_digit())
}
fn invalid(message:&str)->io::Error { io::Error::new(io::ErrorKind::InvalidData,message) }
fn require_private_file(m:&fs::Metadata)->io::Result<()>{
    if !m.is_file(){return Err(invalid("not a regular cache file"));}
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if m.nlink()!=1{return Err(invalid("shared cache file is not removable"));}
    }
    Ok(())
}
pub struct DiskCache { root:PathBuf, capacity:u64, used:u64, max_entry:usize, remaining_writes:u64, locations:BTreeMap<Key,u64> }
impl DiskCache {
    pub fn open(root:&Path,capacity:u64,max_entry:usize,write_budget:u64)->io::Result<Self> {
        Self::open_bounded(root,capacity,max_entry,write_budget,Duration::from_secs(1),262_144)
    }
    /// Metadata-only startup with cooperative time and entry limits.
    /// A blocking filesystem call can exceed the deadline; no partial cache
    /// is returned. Caller may continue without a cache on timeout.
    pub fn open_bounded(root:&Path,capacity:u64,max_entry:usize,write_budget:u64,
        time_budget:Duration,max_entries:usize)->io::Result<Self>{
        if time_budget.is_zero()||time_budget>Duration::from_secs(10)||max_entries==0||max_entries>262_144{
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"startup budget"));
        }
        let start=Instant::now();
        let check=||if start.elapsed()>=time_budget{
            Err(io::Error::new(io::ErrorKind::TimedOut,"cache startup deadline"))
        }else{Ok(())};
        fs::create_dir_all(root)?;check()?;
        if !fs::symlink_metadata(root)?.file_type().is_dir() { return Err(invalid("cache root")); }
        let mut used=0u64;
        let mut locations=BTreeMap::new();
        for (i,entry) in fs::read_dir(root)?.enumerate() {
            check()?;
            if i>=max_entries{return Err(io::Error::other("cache startup entry budget"));}
            let entry=entry?;
            let n=entry.file_name(); let n=n.to_string_lossy();
            // Only our precisely named regular temporary files are disposable.
            // Requires exclusive ownership of the dedicated cache directory.
            if pending_name(&n) && entry.file_type()?.is_file() {
                require_private_file(&fs::symlink_metadata(entry.path())?)?;
                fs::remove_file(entry.path())?;
                continue;
            }
            let k=crate::inventory::parse_key(&n).ok_or_else(||invalid("unexpected cache entry; inspect dedicated directory"))?;
            if !entry.file_type()?.is_file() { return Err(invalid("not a regular cache file")); }
            let len=entry.metadata()?.len();
            used=used.checked_add(len).ok_or_else(||invalid("size overflow"))?;
            locations.insert(k,len);
        }
        check()?;
        Ok(Self{root:root.to_path_buf(),capacity,used,max_entry,remaining_writes:write_budget,locations})
    }
    /// Metadata hint, not proof of content validity.
    pub fn location_count(&self)->usize{self.locations.len()}
    pub fn contains_location(&self,k:&Key)->bool{self.locations.contains_key(k)}
    pub fn used_bytes(&self)->u64 { self.used }
    pub fn capacity(&self)->u64 { self.capacity }
    pub(crate) fn set_capacity(&mut self,capacity:u64){self.capacity=capacity;}
    pub fn remaining_capacity(&self)->u64 { self.capacity.saturating_sub(self.used) }
    /// Explicit bounded full verification; not on the foreground read path.
    /// No files are modified. A snapshot can become stale after subsequent writes.
    pub fn inventory(&self,max_entries:usize)->io::Result<crate::inventory::Inventory>{
        let mut result=crate::inventory::Inventory::default();
        for (i,entry) in fs::read_dir(&self.root)?.enumerate(){
            if i>=max_entries{return Err(io::Error::other("inventory entry budget"));}
            let entry=entry?;
            let n=entry.file_name();
            let k=crate::inventory::parse_key(&n.to_string_lossy()).ok_or_else(||invalid("unexpected inventory entry"))?;
            if !entry.file_type()?.is_file(){return Err(invalid("nonregular inventory entry"));}
            match self.read(&k){
                Ok(Some(bytes))=>result.ready(k,bytes.len() as u64),
                Ok(None)=>return Err(invalid("inventory changed")),
                Err(e) if e.kind()==io::ErrorKind::InvalidData=>result.bad(k),
                Err(e)=>return Err(e),
            }
        }
        // Include accounted entries that disappeared after startup.
        // An absent entry is not verified, even if its location is known.
        for k in self.locations.keys(){
            if result.location(k).is_none()&&!result.corrupt().contains(k){
                if result.verified().len().saturating_add(result.corrupt().len())>=max_entries{
                    return Err(io::Error::other("inventory entry budget"));
                }
                result.bad(*k);
            }
        }
        Ok(result)
    }
    pub fn remaining_write_budget(&self)->u64 { self.remaining_writes }
    /// Next tracked key in byte order, for one-entry-at-a-time maintenance.
    /// Scans metadata held in memory only.
    pub fn next_location(&self,after:Option<&Key>)->Option<Key>{
        use std::ops::Bound::{Excluded,Unbounded};
        match after{
            Some(k)=>self.locations.range((Excluded(*k),Unbounded)).next().map(|(key,_)|*key),
            None=>self.locations.first_key_value().map(|(key,_)|*key),
        }
    }
    pub fn read(&self,k:&Key)->io::Result<Option<Vec<u8>>> {
        self.read_with_len(k,None)
    }
    /// Read a verified cache entry of the requested length. Reject a
    /// mismatched file length before allocating a payload buffer.
    pub fn read_exact_len(&self,k:&Key,len:usize)->io::Result<Option<Vec<u8>>> {
        self.read_with_len(k,Some(len))
    }
    /// Verify directly into caller-owned scratch. On error the scratch may
    /// contain invalid data; only a true result permits consumption.
    pub fn read_exact_into(&self,k:&Key,out:&mut[u8])->io::Result<bool>{
        let Some((mut f,len))=self.open_for_read(k,Some(out.len()))? else{return Ok(false);};
        debug_assert_eq!(len,out.len());
        Self::read_checked(&mut f,k,out)?;
        Ok(true)
    }
    fn open_for_read(&self,k:&Key,expected:Option<usize>)->io::Result<Option<(File,usize)>>{
        if !self.locations.contains_key(k){return Ok(None);}
        let p=self.root.join(name(k));
        let m=match fs::symlink_metadata(&p) {
            Ok(m)=>m,Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(None),Err(e)=>return Err(e)
        };
        if !m.file_type().is_file() { return Err(invalid("not a regular cache entry")); }
        // A valid object can exceed today's configured read limit.
        // This is a policy error, never proof of corruption.
        if m.len()>self.max_entry as u64 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"cache entry exceeds configured read limit"));
        }
        let len=usize::try_from(m.len()).map_err(|_|io::Error::new(io::ErrorKind::InvalidInput,"cache entry exceeds addressable size"))?;
        if expected.is_some_and(|n|n!=len){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"cache request length mismatch"));
        }
        let f=File::open(p)?;
        let opened=f.metadata()?;
        if !opened.is_file()||opened.len()!=len as u64{return Err(invalid("cache entry changed"));}
        Ok(Some((f,len)))
    }
    fn read_checked(f:&mut File,k:&Key,bytes:&mut[u8])->io::Result<()>{
        f.read_exact(bytes)?;
        let mut extra=[0u8;1];
        if f.read(&mut extra)?!=0||key(bytes)!=*k{return Err(invalid("cache digest mismatch"));}
        Ok(())
    }
    fn read_with_len(&self,k:&Key,expected:Option<usize>)->io::Result<Option<Vec<u8>>> {
        let Some((mut f,len))=self.open_for_read(k,expected)? else{return Ok(None);};
        let mut bytes=vec![0;len];
        Self::read_checked(&mut f,k,&mut bytes)?;
        Ok(Some(bytes))
    }
    /// Explicitly remove a corrupt regular cache entry or reconcile an
    /// accounted entry that is already missing. A verified entry is retained.
    /// The caller must enforce local maintenance permissions.
    /// No source paths are accepted; the path is derived from the digest.
    pub fn remove_corrupt(&mut self,k:&Key)->io::Result<bool> {
        let p=self.root.join(name(k));
        let m=match fs::symlink_metadata(&p) {
            Ok(m)=>m,
            Err(e) if e.kind()==io::ErrorKind::NotFound=>{
                let Some(accounted)=self.locations.get(k).copied() else{return Ok(false);};
                let remaining=self.used.checked_sub(accounted).ok_or_else(||invalid("cache accounting"))?;
                self.locations.remove(k);
                self.used=remaining;
                // This was an accounting repair, not a budget refund.
                return Ok(true);
            }
            Err(e)=>return Err(e)
        };
        require_private_file(&m)?;
        match self.read(k) {
            Ok(_)=>return Ok(false),
            Err(e) if e.kind()==io::ErrorKind::InvalidData=>{},
            Err(e)=>return Err(e),
        }
        // Use the accounted length from the location map. External mutation
        // of any other entry is outside the private single-writer contract.
        let accounted=self.locations.get(k).copied().ok_or_else(||invalid("untracked cache entry"))?;
        let remaining=self.used.checked_sub(accounted).ok_or_else(||invalid("cache accounting"))?;
        require_private_file(&fs::symlink_metadata(&p)?)?;
        fs::remove_file(p)?;
        self.locations.remove(k);
        self.used=remaining;
        Ok(true)
    }
    /// Returns true only for newly published data. A failed write consumes the
    /// reserved write budget conservatively. Policy approval is caller-owned.
    pub fn store(&mut self,k:&Key,bytes:&[u8])->io::Result<bool> {
        if key(bytes)!=*k {return Err(invalid("invalid cache payload"));}
        self.store_verified(k,bytes)
    }
    /// Check new-entry bounds before reserving a persistent write budget.
    pub(crate) fn check_new_entry(&self,k:&Key,len:usize)->io::Result<()>{
        if self.locations.contains_key(k){return Err(invalid("tracked cache entry requires reconciliation"));}
        match fs::symlink_metadata(self.root.join(name(k))){
            Ok(_)=>return Err(io::Error::new(io::ErrorKind::AlreadyExists,"untracked cache destination exists")),
            Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
            Err(e)=>return Err(e),
        }
        if len==0||len>self.max_entry{return Err(invalid("invalid cache payload"));}
        if self.locations.len()>=262_144{return Err(io::Error::other("cache entry budget"));}
        let size=len as u64;
        if size>self.remaining_writes||size>self.remaining_capacity(){
            return Err(io::Error::other("cache budget"));
        }
        Ok(())
    }
    /// Only callers that already verified the immutable bytes may use this.
    pub(crate) fn store_verified(&mut self,k:&Key,bytes:&[u8])->io::Result<bool>{
        if bytes.is_empty() || bytes.len()>self.max_entry {return Err(invalid("invalid cache payload"));}
        if self.read(k)?.is_some() { return Ok(false); }
        self.check_new_entry(k,bytes.len())?;
        let size=bytes.len() as u64;
        let temp=self.root.join(format!(".pending-{}-{}",std::process::id(),SEQUENCE.fetch_add(1,Ordering::Relaxed)));
        let mut f=OpenOptions::new().write(true).create_new(true).open(&temp)?;
        self.remaining_writes-=size;
        let result=(||->io::Result<()>{
            f.write_all(bytes)?; f.sync_all()?; drop(f);
            // Same-directory rename works without hard-link support.
            // No concurrent writers or external directory mutation permitted.
            let dest=self.root.join(name(k));
            match fs::symlink_metadata(&dest) {
                Ok(_)=>return Err(io::Error::new(io::ErrorKind::AlreadyExists,"cache entry exists")),
                Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
                Err(e)=>return Err(e),
            }
            fs::rename(&temp,dest)?;
            self.locations.insert(*k,size);
            self.used+=size; Ok(())
        })();
        if let Err(e)=result {
            // A failed publish may leave a temporary file; open() recovers it.
            let _=fs::remove_file(&temp);
            return Err(e);
        }
        Ok(true)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    struct Temp(PathBuf);
    impl Temp { fn new()->Self {
        let p=std::env::temp_dir().join(format!("monkey-cache-{}-{}",std::process::id(),SEQUENCE.fetch_add(1,Ordering::Relaxed)));
        fs::create_dir(&p).unwrap(); Self(p)
    }}
    impl Drop for Temp { fn drop(&mut self) { let _=fs::remove_dir_all(&self.0); } }
    #[test] fn roundtrip_reopen_and_duplicate() {
        let t=Temp::new(); let k=key(b"abc");
        let mut c=DiskCache::open(&t.0,12,8,6).unwrap();
        assert!(c.store(&k,b"abc").unwrap()); assert!(!c.store(&k,b"abc").unwrap());
        assert_eq!(c.remaining_write_budget(),3); assert_eq!(c.used_bytes(),3);
        drop(c); let c=DiskCache::open(&t.0,12,8,6).unwrap();
        assert_eq!(c.used_bytes(),3); assert_eq!(c.read(&k).unwrap(),Some(b"abc".to_vec()));
    }
    #[test] fn wrong_digest_and_corruption() {
        let t=Temp::new(); let k=key(b"abc"); let mut c=DiskCache::open(&t.0,12,8,6).unwrap();
        assert!(c.store(&k,b"bad").is_err()); assert!(c.read(&k).unwrap().is_none());
        c.store(&k,b"abc").unwrap(); fs::write(t.0.join(name(&k)),b"bad").unwrap();
        assert!(c.read(&k).is_err()); assert!(c.store(&k,b"abc").is_err());
    }
    #[test] fn capacity_and_write_budget() {
        let t=Temp::new(); let mut c=DiskCache::open(&t.0,4,8,3).unwrap();
        c.store(&key(b"abc"),b"abc").unwrap();
        assert!(c.store(&key(b"x"),b"x").is_err());
        drop(c); let mut c=DiskCache::open(&t.0,4,8,9).unwrap();
        assert!(c.store(&key(b"xx"),b"xx").is_err());
    }
    #[test] fn recover_pending_on_open() {
        let t=Temp::new(); let p=t.0.join(".pending-123-456");
        fs::write(&p,b"unfinished").unwrap();
        let c=DiskCache::open(&t.0,12,8,6).unwrap();
        assert!(!p.exists()); assert_eq!(c.used_bytes(),0);
    }
    #[cfg(unix)]
    #[test] fn shared_source_alias_is_not_removed_by_cache_maintenance() {
        let t=Temp::new();
        let root=t.0.join("cache");
        let original=t.0.join("original.bin");
        fs::write(&original,b"original").unwrap();
        let k=key(b"abc");
        let mut c=DiskCache::open(&root,32,16,16).unwrap();
        c.store(&k,b"abc").unwrap();
        let path=root.join(name(&k));
        fs::remove_file(&path).unwrap();
        fs::hard_link(&original,&path).unwrap();
        assert!(c.remove_corrupt(&k).is_err());
        assert_eq!(fs::read(&path).unwrap(),b"original");
        assert_eq!(fs::read(&original).unwrap(),b"original");
        drop(c);
        let pending=root.join(".pending-123-456");
        fs::hard_link(&original,&pending).unwrap();
        assert!(DiskCache::open(&root,32,16,16).is_err());
        assert_eq!(fs::read(&pending).unwrap(),b"original");
        assert_eq!(fs::read(&original).unwrap(),b"original");
    }
    #[test] fn remove_corrupt_and_repair() {
        let t=Temp::new(); let k=key(b"abc");
        let mut c=DiskCache::open(&t.0,12,8,9).unwrap();
        c.store(&k,b"abc").unwrap();
        assert!(!c.remove_corrupt(&k).unwrap());
        fs::write(t.0.join(name(&k)),b"changed").unwrap();
        assert!(c.remove_corrupt(&k).unwrap());
        assert_eq!(c.used_bytes(),0);
        assert!(c.store(&k,b"abc").unwrap());
        assert_eq!(c.remaining_write_budget(),3);
        assert_eq!(c.read(&k).unwrap(),Some(b"abc".to_vec()));
    }
    #[test] fn smaller_read_limit_never_removes_existing_entry() {
        let t=Temp::new(); let k=key(b"abcdef");
        let mut c=DiskCache::open(&t.0,12,8,12).unwrap();
        c.store(&k,b"abcdef").unwrap(); drop(c);
        let mut c=DiskCache::open(&t.0,12,3,12).unwrap();
        assert_eq!(c.read(&k).unwrap_err().kind(),io::ErrorKind::InvalidInput);
        assert_eq!(c.remove_corrupt(&k).unwrap_err().kind(),io::ErrorKind::InvalidInput);
        assert!(c.inventory(8).is_err());
        assert_eq!(c.used_bytes(),6);
        assert_eq!(fs::read(t.0.join(name(&k))).unwrap(),b"abcdef");
        drop(c);
        let mut c=DiskCache::open(&t.0,12,8,12).unwrap();
        assert_eq!(c.read_exact_len(&k,3).unwrap_err().kind(),io::ErrorKind::InvalidInput);
        assert!(!c.remove_corrupt(&k).unwrap());
        assert_eq!(c.read(&k).unwrap().unwrap(),b"abcdef");
    }
    #[test] fn small_disk_read_has_bounded_capacity() {
        let t=Temp::new(); let k=key(b"abc");
        let mut c=DiskCache::open(&t.0,12,8,6).unwrap();
        c.store(&k,b"abc").unwrap();
        let b=c.read(&k).unwrap().unwrap();
        assert_eq!(b.capacity(),3);
    }
    #[test] fn unrelated_pending_name_is_preserved() {
        let t=Temp::new(); let p=t.0.join(".pending-personal");
        fs::write(&p,b"keep").unwrap();
        assert!(DiskCache::open(&t.0,100,10,10).is_err());
        assert_eq!(fs::read(p).unwrap(),b"keep");
    }
    #[test] fn verified_inventory_and_limit(){
        let t=Temp::new();let a=key(b"abc");let b=key(b"xyz");
        let mut c=DiskCache::open(&t.0,12,8,12).unwrap();
        c.store(&a,b"abc").unwrap();c.store(&b,b"xyz").unwrap();
        fs::write(t.0.join(name(&b)),b"bad").unwrap();
        assert!(c.inventory(1).is_err());
        let inventory=c.inventory(2).unwrap();
        assert_eq!(inventory.location(&a),Some(3));
        assert_eq!(inventory.location(&b),None);
        assert!(inventory.corrupt().contains(&b));
    }
    #[test] fn bounded_open_and_location_map(){
        let t=Temp::new();let a=key(b"abc");let b=key(b"xyz");
        let mut c=DiskCache::open(&t.0,12,8,12).unwrap();
        c.store(&a,b"abc").unwrap();c.store(&b,b"xyz").unwrap();
        assert_eq!(c.location_count(),2);
        assert!(c.contains_location(&a));
        assert!(!c.contains_location(&key(b"missing")));
        drop(c);
        assert!(DiskCache::open_bounded(&t.0,12,8,12,Duration::from_secs(1),1).is_err());
        assert_eq!(DiskCache::open(&t.0,12,8,12).unwrap().location_count(),2);
    }
    #[test] fn unexpected_file_is_preserved() {
        let t=Temp::new(); let p=t.0.join("original.txt"); fs::write(&p,b"keep").unwrap();
        assert!(DiskCache::open(&t.0,100,10,10).is_err());
        assert_eq!(fs::read(p).unwrap(),b"keep");
    }
}
