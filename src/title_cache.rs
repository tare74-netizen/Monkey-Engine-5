// SPDX-License-Identifier: GPL-3.0-or-later
//! System-owned title state. The original archive index is the only geometry
//! map. This journal records status changes by original chunk ordinal only.
//! Sparse payloads use the original volume offsets; no second extent table.
use crate::{disk_cache::{key,Key},sparse_mirror::Location};
use std::{collections::BTreeMap,fs::{self,File,OpenOptions},
    io::{self,Read,Seek,SeekFrom,Write},path::{Path,PathBuf}};
const MAGIC:&[u8;8]=b"MTSTATE1";
const CREATE_FILES:&[&str]=&["title.state"];
const SNAPSHOT:&[u8;8]=b"MTSTATE2";
const COMPACT_AFTER:u64=65_536;
const HEADER:u64=44;
const RECORD:usize=16;
const MAX_BLOCKS:u32=4_000_000;
const MAX_TITLES:usize=64;
const MAX_RECORDS:u64=16_000_000;
const MAX_WRITE:usize=256*1024;
const RESERVE:u32=1;
const SET:u32=2;
const CLEAR:u32=3;
const RESET:u32=4;
// Release a conservative capacity reservation only after durable payload removal.
// The independent lifetime BudgetLedger is never refunded.
const RECLAIM:u32=5;
fn invalid()->io::Error{io::Error::new(io::ErrorKind::InvalidData,"invalid title cache state")}
// A private writable cache file must not alias another file on Unix.
fn private_regular(m:&fs::Metadata)->io::Result<()>{
    if !m.is_file(){return Err(invalid());}
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if m.nlink()!=1{return Err(io::Error::new(io::ErrorKind::InvalidData,"shared cache file is not writable"));}
    }
    Ok(())
}
fn hex(k:&Key)->String{k.iter().map(|b|format!("{b:02x}")).collect()}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct Title{pub index:Key,pub blocks:u32}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct Block{pub title:Title,pub ordinal:u32,pub location:Location}
struct State{title:Title,bits:Vec<u8>,charged:u64,present:usize,records:u64,journal:File,failed:bool}
#[derive(Clone,Copy)]
struct Summary{title:Title,charged:u64,present:usize,failed:bool}
impl State{
    fn summary(&self)->Summary{Summary{title:self.title,charged:self.charged,present:self.present,failed:self.failed}}
    fn empty(title:Title,journal:File)->io::Result<Self>{
        if title.blocks>MAX_BLOCKS{return Err(invalid());}
        Ok(Self{title,bits:vec![0;(title.blocks as usize).div_ceil(8)],charged:0,present:0,records:0,journal,failed:false})
    }
    fn has(&self,n:u32)->bool{
        n<self.title.blocks&&self.bits[n as usize/8]&(1<<(n%8))!=0
    }
    fn set(&mut self,n:u32,on:bool){
        let old=self.has(n);
        if old==on{return;}
        let byte=&mut self.bits[n as usize/8];let mask=1<<(n%8);
        if on{*byte|=mask;self.present+=1;}else{*byte&=!mask;self.present-=1;}
    }
    fn apply(&mut self,op:u32,n:u32,bytes:u32)->io::Result<()>{
        match op{
            RESERVE if n<self.title.blocks&&bytes>0&&bytes as usize<=MAX_WRITE=>{
                self.charged=self.charged.checked_add(u64::from(bytes)).ok_or_else(invalid)?;
                self.set(n,false);
            }
            SET if n<self.title.blocks&&bytes==0=>self.set(n,true),
            CLEAR if n<self.title.blocks&&bytes==0=>self.set(n,false),
            RESET if n==0&&bytes==0=>{self.bits.fill(0);self.present=0;}
            RECLAIM if n==0&&bytes==0&&self.present==0=>{self.charged=0;}
            _=>return Err(invalid()),
        }
        Ok(())
    }
    fn append(&mut self,op:u32,n:u32,bytes:u32)->io::Result<()>{
        if self.failed||self.records>=MAX_RECORDS{return Err(invalid());}
        let mut r=[0;RECORD];
        r[..4].copy_from_slice(&op.to_le_bytes());r[4..8].copy_from_slice(&n.to_le_bytes());
        r[8..12].copy_from_slice(&bytes.to_le_bytes());
        let crc=crc32fast::hash(&r[..12]);r[12..].copy_from_slice(&crc.to_le_bytes());
        private_regular(&self.journal.metadata()?)?;
        if let Err(e)=self.journal.write_all(&r).and_then(|_|self.journal.sync_data()){
            self.failed=true;return Err(e);
        }
        self.records+=1;self.apply(op,n,bytes)
    }
    fn open(path:&Path,id:Key)->io::Result<Self>{
        private_regular(&fs::symlink_metadata(path)?)?;
        let mut f=OpenOptions::new().read(true).append(true).open(path)?;
        let opened=f.metadata()?;
        private_regular(&opened)?;
        let len=opened.len();
        if !(HEADER..=HEADER+12+u64::from(MAX_BLOCKS.div_ceil(8))+MAX_RECORDS*RECORD as u64).contains(&len){return Err(invalid());}
        let mut h=[0;HEADER as usize];f.read_exact(&mut h)?;
        if (&h[..8]!=MAGIC&& &h[..8]!=SNAPSHOT)||h[8..40]!=id{return Err(invalid());}
        let title=Title{index:id,blocks:u32::from_le_bytes(h[40..44].try_into().unwrap())};
        let mut s=Self::empty(title,f)?;
        let mut start=HEADER;
        if &h[..8]==SNAPSHOT{
            let mut charge=[0;8];s.journal.read_exact(&mut charge)?;
            s.journal.read_exact(&mut s.bits)?;
            let mut crc=[0;4];s.journal.read_exact(&mut crc)?;
            let mut check=crc32fast::Hasher::new();check.update(&h);check.update(&charge);check.update(&s.bits);
            if check.finalize()!=u32::from_le_bytes(crc){return Err(invalid());}
            if !title.blocks.is_multiple_of(8)&&s.bits.last().is_some_and(|b|*b>>(title.blocks%8)!=0){return Err(invalid());}
            s.charged=u64::from_le_bytes(charge);
            s.present=s.bits.iter().map(|b|b.count_ones()as usize).sum();
            start+=12+s.bits.len()as u64;
        }
        let complete=len.checked_sub(start).ok_or_else(invalid)?/RECORD as u64;
        if complete>MAX_RECORDS{return Err(invalid());}
        for i in 0..complete{
            let mut r=[0;RECORD];s.journal.read_exact(&mut r)?;
            // A complete bad record is not silently discarded: it could be
            // an already charged reservation. Fail closed instead.
            if crc32fast::hash(&r[..12])!=u32::from_le_bytes(r[12..].try_into().unwrap()){return Err(invalid());}
            let op=u32::from_le_bytes(r[..4].try_into().unwrap());
            let n=u32::from_le_bytes(r[4..8].try_into().unwrap());
            let bytes=u32::from_le_bytes(r[8..12].try_into().unwrap());
            s.apply(op,n,bytes)?;s.records=i+1;
        }
        let valid=start+complete*RECORD as u64;
        if len!=valid{s.journal.set_len(valid)?;s.journal.sync_all()?;}
        Ok(s)
    }
    /// Replace the journal with a CRC-protected bitmap snapshot and retain
    /// the conservative charge. The old journal remains until atomic rename.
    fn compact(&mut self,path:&Path)->io::Result<()>{
        if self.failed{return Err(invalid());}
        private_regular(&self.journal.metadata()?)?;
        private_regular(&fs::symlink_metadata(path)?)?;
        let nonce=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(io::Error::other)?.as_nanos();
        let pending=path.with_file_name(format!(".title-state-{}-{nonce}.pending",std::process::id()));
        let mut f=OpenOptions::new().read(true).append(true).create_new(true).open(&pending)?;
        let result=(||->io::Result<()>{
            let mut h=[0;HEADER as usize];h[..8].copy_from_slice(SNAPSHOT);
            h[8..40].copy_from_slice(&self.title.index);h[40..44].copy_from_slice(&self.title.blocks.to_le_bytes());
            let charge=self.charged.to_le_bytes();
            let mut crc=crc32fast::Hasher::new();crc.update(&h);crc.update(&charge);crc.update(&self.bits);
            f.write_all(&h)?;f.write_all(&charge)?;f.write_all(&self.bits)?;
            f.write_all(&crc.finalize().to_le_bytes())?;f.sync_all()?;
            fs::rename(&pending,path)?;
            // The new open handle now owns the published journal.
            self.journal=f;self.records=0;
            if let Err(e)=File::open(path.parent().ok_or_else(invalid)?).and_then(|d|d.sync_all()){
                self.failed=true;return Err(e);
            }
            Ok(())
        })();
        if result.is_err(){let _=fs::remove_file(pending);}
        result
    }
    fn create(path:&Path,title:Title)->io::Result<Self>{
        if title.blocks>MAX_BLOCKS{return Err(invalid());}
        let mut f=OpenOptions::new().read(true).append(true).create_new(true).open(path)?;
        f.write_all(MAGIC)?;f.write_all(&title.index)?;f.write_all(&title.blocks.to_le_bytes())?;f.sync_all()?;
        File::open(path.parent().ok_or_else(invalid)?)?.sync_all()?;
        Self::empty(title,f)
    }
}
/// Owned by the storage/system layer under the existing exclusive cache lock.
pub struct TitleCache{root:PathBuf,titles:BTreeMap<Key,Summary>,active:Option<State>}
impl TitleCache{
    pub(crate) fn open(root:&Path)->io::Result<Self>{
        let mut out=Self{root:root.to_path_buf(),titles:BTreeMap::new(),active:None};
        match fs::symlink_metadata(root){
            Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(out),
            Ok(m) if m.is_dir()=>{},
            Ok(_)=>return Err(invalid()),
            Err(e)=>return Err(e),
        }
        for item in fs::read_dir(root)?{
            let item=item?;
            let name=item.file_name();let name=name.to_str().ok_or_else(invalid)?;
            if name.strip_prefix(".creating-").and_then(crate::inventory::parse_key).is_some(){
                crate::atomic_storage::remove_known_dir(&item.path(),CREATE_FILES)?;continue;
            }
            if !item.file_type()?.is_dir(){return Err(invalid());}
            let id=crate::inventory::parse_key(name).ok_or_else(invalid)?;
            let dir=item.path();
            // The former creator could leave an empty directory or a short
            // initial header. Never reset a journal with possible charges,
            // a snapshot, or a directory containing any other files.
            let incomplete=match crate::atomic_storage::known_files(&dir,CREATE_FILES){
                Ok(files)=>{
                    let mut prefix=Vec::from(MAGIC.as_slice());prefix.extend_from_slice(&id);
                    if let Some(path)=files.first(){crate::atomic_storage::short_prefix(path,&prefix,HEADER)?}else{true}
                }
                Err(e) if e.kind()==io::ErrorKind::InvalidData=>false,
                Err(e)=>return Err(e),
            };
            if incomplete{crate::atomic_storage::remove_known_dir(&dir,CREATE_FILES)?;continue;}
            if out.titles.len()>=MAX_TITLES{return Err(invalid());}
            let s=State::open(&dir.join("title.state"),id)?;
            crate::atomic_storage::clean_pending_files(&dir,".title-state-")?;
            if out.titles.insert(id,s.summary()).is_some(){return Err(invalid());}
        }
        Ok(out)
    }
    pub fn charged(&self)->u64{
        self.titles.values().fold(self.active.as_ref().map_or(0,|s|s.charged),|sum,s|sum.saturating_add(s.charged))
    }
    pub fn present(&self)->usize{
        self.titles.values().filter(|s|!s.failed).map(|s|s.present).sum::<usize>()+
            self.active.as_ref().filter(|s|!s.failed).map_or(0,|s|s.present)
    }
    fn summary(&self,id:&Key)->Option<Summary>{
        self.active.as_ref().filter(|s|&s.title.index==id).map(State::summary).or_else(||self.titles.get(id).copied())
    }
    pub fn title_present(&self,title:Title)->usize{
        self.summary(&title.index).filter(|s|s.title==title&&!s.failed).map_or(0,|s|s.present)
    }
    pub fn resident_bitmap_bytes(&self)->usize{self.active.as_ref().map_or(0,|s|s.bits.len())}
    pub fn release_active(&mut self){
        if let Some(s)=self.active.take(){self.titles.insert(s.title.index,s.summary());}
    }
    fn dir(&self,title:Title)->PathBuf{self.root.join(hex(&title.index))}
    fn ensure(&mut self,title:Title)->io::Result<&mut State>{
        if self.active.as_ref().is_some_and(|s|s.title.index==title.index){
            let s=self.active.as_mut().expect("active title");
            if s.title!=title||s.failed{return Err(invalid());}return Ok(s);
        }
        self.release_active();
        let dir=self.dir(title);
        let s=if let Some(summary)=self.titles.get(&title.index){
            if summary.title!=title||summary.failed{return Err(invalid());}
            let s=State::open(&dir.join("title.state"),title.index)?;
            if s.title!=title||s.charged!=summary.charged||s.present!=summary.present{return Err(invalid());}
            self.titles.remove(&title.index);s
        }else{
            if self.titles.len()>=MAX_TITLES||title.blocks>MAX_BLOCKS{return Err(invalid());}
            fs::create_dir_all(&self.root)?;
            if !fs::symlink_metadata(&self.root)?.is_dir(){return Err(invalid());}
            crate::atomic_storage::publish_dir(&dir,CREATE_FILES,|pending|State::create(&pending.join("title.state"),title))?
        };
        self.active=Some(s);Ok(self.active.as_mut().expect("active title"))
    }
    /// Explicit idle maintenance; geometry and payload are never changed.
    pub fn compact_title(&mut self,title:Title)->io::Result<bool>{
        if self.summary(&title.index).is_none(){return Ok(false);}
        let path=self.dir(title).join("title.state");
        let s=self.ensure(title)?;
        if s.records==0{return Ok(false);}
        s.compact(&path)?;Ok(true)
    }
    pub(crate) fn compact_due(&mut self,title:Title)->io::Result<()>{
        if self.active.as_ref().is_some_and(|s|s.title==title&&s.records>=COMPACT_AFTER){
            self.compact_title(title)?;
        }
        Ok(())
    }
    fn path(&self,b:Block)->PathBuf{
        self.dir(b.title).join(format!("{}.data",hex(&b.location.volume)))
    }
    fn valid(b:Block,len:usize)->bool{
        b.ordinal<b.title.blocks&&b.title.blocks<=MAX_BLOCKS&&len>0&&len<=MAX_WRITE&&
            b.location.offset.checked_add(len as u64).is_some_and(|end|end<=b.location.volume_len)
    }
    /// Consult only the existing title availability bitmap before dispatch.
    pub(crate) fn forge_available(&mut self,b:Block,len:usize)->io::Result<bool>{
        if !Self::valid(b,len){return Ok(false);}
        let Some(summary)=self.summary(&b.title.index)else{return Ok(false);};
        if summary.title!=b.title||summary.failed||summary.present==0{return Ok(false);}
        Ok(self.ensure(b.title)?.has(b.ordinal))
    }
    pub fn read(&mut self,b:Block,digest:Key,len:usize)->io::Result<Option<Vec<u8>>>{
        self.read_policy(b,digest,len,true)
    }
    /// A published bitmap bit binds the same immutable Forge geometry to SSD.
    /// The caller has already admitted the title and its source revision.
    pub(crate) fn read_forge(&mut self,b:Block,digest:Key,len:usize)->io::Result<Option<Vec<u8>>>{
        self.read_policy(b,digest,len,false)
    }
    fn read_policy(&mut self,b:Block,digest:Key,len:usize,check_digest:bool)->io::Result<Option<Vec<u8>>>{
        if !Self::valid(b,len){return Ok(None);}
        let Some(summary)=self.summary(&b.title.index)else{return Ok(None);};
        if summary.title!=b.title||summary.failed||summary.present==0{return Ok(None);}
        if !self.ensure(b.title)?.has(b.ordinal){return Ok(None);}
        let result=self.read_payload(b,digest,len,check_digest);
        match result{
            Ok(out)=>Ok(Some(out)),
            Err(e)=>{
                // On a detected read/metadata/integrity error persist invalidation;
                // if that fails, disable this state until reopened.
                let s=self.active.as_mut().ok_or_else(invalid)?;
                s.set(b.ordinal,false);
                if s.append(CLEAR,b.ordinal,0).is_err(){s.failed=true;}
                Err(e)
            }
        }
    }
    pub fn can_store(&self,b:Block,len:usize)->bool{
        if !Self::valid(b,len){return false;}
        match self.summary(&b.title.index){
            Some(s) if s.title==b.title&&!s.failed=>{
                self.active.as_ref().filter(|a|a.title==b.title).is_none_or(|a|!a.has(b.ordinal)&&a.records+2<=MAX_RECORDS)
            }
            Some(_)=>false,
            None=>self.titles.len()+usize::from(self.active.is_some())<MAX_TITLES,
        }
    }
    /// Caller reserves the common lifetime write ledger and capacity first.
    /// A durable charge precedes data writes; a bit is published only after
    /// data sync. Charges are conservative and never silently refunded.
    pub(crate) fn store(&mut self,b:Block,digest:Key,bytes:&[u8])->io::Result<()>{
        if !self.can_store(b,bytes.len())||key(bytes)!=digest{return Err(invalid());}
        let path=self.path(b);
        // Preflight before charging the journal or opening a writable file.
        match fs::symlink_metadata(&path){
            Ok(m)=>private_regular(&m)?,
            Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
            Err(e)=>return Err(e),
        }
        let state=self.ensure(b.title)?;
        if state.has(b.ordinal)||state.records+2>MAX_RECORDS{return Err(invalid());}
        state.append(RESERVE,b.ordinal,bytes.len()as u32)?;
        let mut f=match fs::symlink_metadata(&path){
            Ok(m)=>{private_regular(&m)?;OpenOptions::new().read(true).write(true).open(&path)?},
            Err(e) if e.kind()==io::ErrorKind::NotFound=>{
                let f=OpenOptions::new().read(true).write(true).create_new(true).open(&path)?;
                f.set_len(b.location.volume_len)?;f.sync_all()?;
                File::open(path.parent().ok_or_else(invalid)?)?.sync_all()?;f
            }
            Err(e)=>return Err(e),
        };
        if f.metadata()?.len()!=b.location.volume_len{return Err(invalid());}
        f.seek(SeekFrom::Start(b.location.offset))?;f.write_all(bytes)?;f.sync_data()?;
        self.ensure(b.title)?.append(SET,b.ordinal,0)?;
        self.compact_due(b.title)
    }
    /// Explicit private-cache purge. Never remove originals, unknown entries or
    /// the state journal. A durable RESET precedes unlink; a durable RECLAIM
    /// follows directory sync. On interruption the old charge is conservative.
    pub(crate) fn reclaim_title(&mut self,title:Title)->io::Result<u64>{
        if self.summary(&title.index).is_none(){return Ok(0);}
        let dir=self.dir(title);
        if !fs::symlink_metadata(&dir)?.is_dir(){return Err(invalid());}
        let mut payloads=Vec::new();
        // Preflight every entry before changing state. No recursive deletion.
        for item in fs::read_dir(&dir)?{
            let item=item?;
            let name=item.file_name();
            let name=name.to_str().ok_or_else(invalid)?;
            private_regular(&fs::symlink_metadata(item.path())?)?;
            if name=="title.state"{continue;}
            let id=name.strip_suffix(".data").and_then(crate::inventory::parse_key).ok_or_else(invalid)?;
            if name!=format!("{}.data",hex(&id)){return Err(invalid());}
            payloads.push(item.path());
        }
        let state_path=dir.join("title.state");
        let s=self.ensure(title)?;
        if s.records>MAX_RECORDS-2{s.compact(&state_path)?;}
        let released=s.charged;
        if released==0&&payloads.is_empty(){return Ok(0);}
        s.append(RESET,0,0)?;
        for path in payloads{fs::remove_file(path)?;}
        File::open(&dir)?.sync_all()?;
        s.append(RECLAIM,0,0)?;
        Ok(released)
    }
    /// Reset only nonempty private title availability state, one bitmap
    /// at a time. Never delete payloads or refund lifetime writes. An I/O
    /// error can leave earlier titles reset; this is not a transaction.
    pub(crate) fn invalidate_all(&mut self)->io::Result<usize>{
        let summaries=self.titles.values().copied().chain(self.active.as_ref().map(State::summary));
        let mut titles=Vec::new();
        for s in summaries{
            if s.failed{return Err(invalid());}
            if s.present!=0{titles.push(s.title);}
        }
        let count=titles.len();
        for title in titles{self.invalidate_title(title)?;}
        self.release_active();
        Ok(count)
    }
    /// Explicit rebuild: discard availability claims, preserve all data and
    /// charged capacity. No deletion, automatic budget reset or source writes.
    pub fn invalidate_title(&mut self,title:Title)->io::Result<()>{
        if self.summary(&title.index).is_none(){return Ok(());}
        let s=self.ensure(title)?;
        s.append(RESET,0,0)?;self.compact_title(title)?;Ok(())
    }
}
impl TitleCache{
    fn read_payload(&self,b:Block,digest:Key,len:usize,check_digest:bool)->io::Result<Vec<u8>>{
        let path=self.path(b);

            if !fs::symlink_metadata(&path)?.is_file(){return Err(invalid());}
            let mut f=File::open(path)?;
            let opened=f.metadata()?;
        private_regular(&opened)?;
        if opened.len()!=b.location.volume_len{return Err(invalid());}
            let mut out=vec![0;len];f.seek(SeekFrom::Start(b.location.offset))?;f.read_exact(&mut out)?;
            if check_digest&&key(&out)!=digest{return Err(invalid());}Ok(out)

    }
    pub(crate) fn audit_mark(&mut self,b:Block,digest:Key,len:usize,repair:bool)->io::Result<(usize,usize)>{
        let Some(summary)=self.summary(&b.title.index) else{return Ok((0,0));};
        if summary.failed||summary.title!=b.title{return Err(invalid());}
        if summary.present==0||!self.ensure(b.title)?.has(b.ordinal){return Ok((0,0));}
        if !Self::valid(b,len){return Err(invalid());}
        match self.read_payload(b,digest,len,true){
            Ok(_)=>Ok((1,0)),
            Err(e) if matches!(e.kind(),io::ErrorKind::InvalidData|io::ErrorKind::NotFound|io::ErrorKind::UnexpectedEof)=>{
                if repair{self.ensure(b.title)?.append(CLEAR,b.ordinal,0)?;}
                Ok((1,1))
            },
            Err(e)=>Err(e),
        }
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn interrupted_creation_and_compaction_preserve_charged_state(){
        let root=std::env::temp_dir().join(format!("title-create-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&root).unwrap();
        let b=Block{title:Title{index:[11;32],blocks:8},ordinal:0,
            location:Location{volume:[12;32],volume_len:8,offset:0}};
        let dir=root.join(hex(&b.title.index));
        let pending=crate::atomic_storage::pending_dir(&dir).unwrap();
        fs::create_dir(&pending).unwrap();fs::write(pending.join("title.state"),b"MTST").unwrap();
        fs::create_dir(&dir).unwrap();fs::write(dir.join("title.state"),b"MTST").unwrap();
        let mut c=TitleCache::open(&root).unwrap();
        assert!(!dir.exists()&&!pending.exists());
        c.store(b,key(b"abc"),b"abc").unwrap();drop(c);
        let compact=dir.join(".title-state-123-456.pending");fs::write(&compact,b"partial").unwrap();
        let mut c=TitleCache::open(&root).unwrap();
        assert!(!compact.exists());assert_eq!((c.charged(),c.present()),(3,1));
        assert_eq!(c.read(b,key(b"abc"),3).unwrap().unwrap(),b"abc");drop(c);
        fs::remove_file(dir.join("title.state")).unwrap();
        assert!(TitleCache::open(&root).is_err());
        assert!(dir.join(format!("{}.data",hex(&b.location.volume))).exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[cfg(unix)]
    #[test]fn shared_cache_payload_and_journal_are_not_modified(){
        let root=std::env::temp_dir().join(format!("title-source-alias-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let mut c=TitleCache::open(&root.join("cache")).unwrap();
        let b=Block{title:Title{index:[11;32],blocks:8},ordinal:0,
            location:Location{volume:[12;32],volume_len:8,offset:0}};
        c.store(b,key(b"abc"),b"abc").unwrap();
        c.invalidate_title(b.title).unwrap();
        let source=root.join("original.bin");
        fs::write(&source,b"original").unwrap();
        let payload=c.path(b);
        fs::remove_file(&payload).unwrap();
        fs::hard_link(&source,&payload).unwrap();
        let charged=c.charged();
        assert!(c.store(b,key(b"xyz"),b"xyz").is_err());
        assert!(c.reclaim_title(b.title).is_err());
        assert_eq!(c.charged(),charged);
        assert_eq!(fs::read(&source).unwrap(),b"original");
        assert_eq!(fs::read(&payload).unwrap(),b"original");
        fs::remove_file(&payload).unwrap();
        let journal=c.dir(b.title).join("title.state");
        let alias=root.join("journal-alias.bin");
        fs::hard_link(&journal,&alias).unwrap();
        let bytes=fs::read(&alias).unwrap();
        assert!(c.store(b,key(b"abc"),b"abc").is_err());
        assert_eq!(fs::read(&alias).unwrap(),bytes);
        drop(c);
        assert!(TitleCache::open(&root.join("cache")).is_err());
        assert_eq!(fs::read(&alias).unwrap(),bytes);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]fn rebuild_all_preserves_payloads_and_charges(){
        let root=std::env::temp_dir().join(format!("title-rebuild-all-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let mut c=TitleCache::open(&root).unwrap();
        let a=Block{title:Title{index:[11;32],blocks:8},ordinal:0,
            location:Location{volume:[12;32],volume_len:8,offset:0}};
        let b=Block{title:Title{index:[13;32],blocks:8},..a};
        c.store(a,key(b"abc"),b"abc").unwrap();
        c.store(b,key(b"xyz"),b"xyz").unwrap();
        let paths=[c.path(a),c.path(b)];
        let before=paths.iter().map(|p|fs::read(p).unwrap()).collect::<Vec<_>>();
        assert_eq!(c.invalidate_all().unwrap(),2);
        assert_eq!((c.charged(),c.present(),c.resident_bitmap_bytes()),(6,0,0));
        assert_eq!(c.invalidate_all().unwrap(),0);
        for (p,bytes) in paths.iter().zip(&before){assert_eq!(&fs::read(p).unwrap(),bytes);}
        drop(c);
        let mut c=TitleCache::open(&root).unwrap();
        assert_eq!((c.charged(),c.present()),(6,0));
        assert!(c.read(a,key(b"abc"),3).unwrap().is_none());
        assert!(c.read(b,key(b"xyz"),3).unwrap().is_none());
        drop(c);fs::remove_dir_all(root).unwrap();
    }
    #[test]fn bitmap_reopen_corruption_rebuild_and_budget(){
        let root=std::env::temp_dir().join(format!("title-state-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let title=Title{index:[1;32],blocks:4_000_000};
        let b=Block{title,ordinal:3_999_999,location:Location{volume:[2;32],volume_len:4096,offset:128}};
        let mut c=TitleCache::open(&root).unwrap();
        c.store(b,key(b"abcd"),b"abcd").unwrap();
        assert_eq!(c.audit_mark(b,key(b"abcd"),4,false).unwrap(),(1,0));
        assert_eq!(c.audit_mark(b,key(b"xxxx"),4,false).unwrap(),(1,1));
        assert_eq!(c.present(),1);
        assert_eq!(c.resident_bitmap_bytes(),500_000);
        assert_eq!((c.charged(),c.present()),(4,1));
        assert!(c.read(Block{ordinal:0,..b},key(b"abcd"),4).unwrap().is_none());
        let path=c.path(b);
        assert!(c.compact_title(title).unwrap());
        assert_eq!(fs::metadata(c.dir(title).join("title.state")).unwrap().len(),500_056);
        let other=Block{title:Title{index:[3;32],blocks:8},ordinal:0,..b};
        c.store(other,key(b"xyz"),b"xyz").unwrap();
        assert_eq!(c.resident_bitmap_bytes(),1);
        assert_eq!(c.title_present(title),1);
        assert_eq!(c.read(b,key(b"abcd"),4).unwrap().unwrap(),b"abcd");
        assert_eq!(c.resident_bitmap_bytes(),500_000);
        c.release_active();assert_eq!(c.resident_bitmap_bytes(),0);drop(c);
        let mut c=TitleCache::open(&root).unwrap();
        assert_eq!(c.read(b,key(b"abcd"),4).unwrap().unwrap(),b"abcd");
        let mut f=OpenOptions::new().write(true).open(path).unwrap();f.seek(SeekFrom::Start(128)).unwrap();f.write_all(b"bad!").unwrap();
        assert_eq!(c.audit_mark(b,key(b"abcd"),4,false).unwrap(),(1,1));
        assert_eq!(c.title_present(title),1);
        assert!(c.read(b,key(b"abcd"),4).is_err());
        assert_eq!((c.charged(),c.present()),(7,1));
        c.store(b,key(b"abcd"),b"abcd").unwrap();
        assert_eq!(c.audit_mark(b,key(b"bad!"),4,true).unwrap(),(1,1));
        assert_eq!(c.title_present(title),0);
        c.invalidate_title(title).unwrap();drop(c);
        let mut c=TitleCache::open(&root).unwrap();
        assert_eq!((c.charged(),c.present()),(11,1));
        assert!(c.read(b,key(b"abcd"),4).unwrap().is_none());
        let original=root.join("original.fixture");
        fs::write(&original,b"keep").unwrap();
        let unexpected=c.dir(title).join("personal.txt");
        fs::write(&unexpected,b"keep").unwrap();
        assert!(c.reclaim_title(title).is_err());
        assert_eq!(fs::read(&unexpected).unwrap(),b"keep");
        assert_eq!(c.charged(),11);
        fs::remove_file(unexpected).unwrap();
        assert_eq!(c.reclaim_title(title).unwrap(),8);
        assert_eq!((c.charged(),c.present()),(3,1));
        assert!(!c.path(b).exists());
        assert_eq!(fs::read(&original).unwrap(),b"keep");
        fs::remove_file(original).unwrap();
        drop(c);
        let mut c=TitleCache::open(&root).unwrap();
        assert_eq!((c.charged(),c.present()),(3,1));
        assert_eq!(c.reclaim_title(title).unwrap(),0);
        c.store(b,key(b"abcd"),b"abcd").unwrap();
        assert_eq!(c.read(b,key(b"abcd"),4).unwrap().unwrap(),b"abcd");
        drop(c);fs::remove_dir_all(root).unwrap();
    }
}
