// SPDX-License-Identifier: GPL-3.0-or-later
//! Conservative persistent write reservations for ordinary local storage.
//! Single writer, private directory. Reservations are not refunded after failure.
use std::{fs::{self,File,OpenOptions},io::{self,Read,Seek,SeekFrom,Write},path::Path};
const MAGIC:&[u8;8]=b"MBUD0001";
const MAX_RECORDS:u64=1_000_000;
fn invalid(s:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidData,s)}
pub struct BudgetLedger{file:File,limit:u64,used:u64,records:u64,poisoned:bool}
impl BudgetLedger{
    /// Explicit initialization only; never overwrites an existing ledger.
    pub fn create(path:&Path,limit:u64)->io::Result<Self>{
        let mut options=OpenOptions::new();
        options.create_new(true).read(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file=options.open(path)?;
        file.write_all(MAGIC)?;file.write_all(&limit.to_le_bytes())?;file.sync_all()?;
        Ok(Self{file,limit,used:0,records:0,poisoned:false})
    }
    pub fn open(path:&Path)->io::Result<Self>{
        let m=fs::symlink_metadata(path)?;
        let len=m.len();
        if !m.file_type().is_file() || len<16 || (len-16)%8!=0 || (len-16)/8>MAX_RECORDS {
            return Err(invalid("invalid or interrupted budget ledger"));
        }
        let mut file=OpenOptions::new().read(true).append(true).open(path)?;
        let opened=file.metadata()?;
        if !opened.is_file()||opened.len()!=len{return Err(invalid("ledger changed during open"));}
        file.seek(SeekFrom::Start(0))?;
        let mut header=[0u8;8];file.read_exact(&mut header)?;
        if &header!=MAGIC{return Err(invalid("ledger version"));}
        let mut buf=[0u8;8];file.read_exact(&mut buf)?;let limit=u64::from_le_bytes(buf);
        let records=(len-16)/8;
        let mut used=0u64;
        for _ in 0..records{
            file.read_exact(&mut buf)?;let n=u64::from_le_bytes(buf);
            if n==0{return Err(invalid("zero reservation"));}
            used=used.checked_add(n).filter(|u|*u<=limit).ok_or_else(||invalid("ledger budget exceeded"))?;
        }
        let mut extra=[0u8;1];
        if file.read(&mut extra)?!=0||file.metadata()?.len()!=len{
            return Err(invalid("ledger changed during open"));
        }
        Ok(Self{file,limit,used,records,poisoned:false})
    }
    pub fn limit(&self)->u64{self.limit}
    pub fn remaining(&self)->u64{if self.poisoned||self.records>=MAX_RECORDS{0}else{self.limit-self.used}}
    /// Persist the reservation before any associated data write.
    pub fn reserve(&mut self,bytes:u64)->io::Result<()>{
        if self.poisoned || bytes==0 || bytes>self.remaining() || self.records>=MAX_RECORDS{
            return Err(io::Error::other("write budget unavailable"));
        }
        if let Err(e)=self.file.write_all(&bytes.to_le_bytes()).and_then(|_|self.file.sync_all()){
            self.poisoned=true;return Err(e);
        }
        self.used+=bytes;self.records+=1;Ok(())
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use std::{path::PathBuf,sync::atomic::{AtomicU64,Ordering}};
    static NEXT:AtomicU64=AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp{fn new()->Self{let p=std::env::temp_dir().join(format!("monkey-ledger-{}-{}",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
        fs::create_dir(&p).unwrap();Self(p)}}
    impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
    #[test] fn reopen_retains_reservations(){
        let t=Temp::new();let p=t.0.join("budget");
        let mut b=BudgetLedger::create(&p,10).unwrap();b.reserve(7).unwrap();drop(b);
        assert!(BudgetLedger::create(&p,10).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&p).unwrap().permissions().mode()&0o077,0);
        }
        let mut b=BudgetLedger::open(&p).unwrap();assert_eq!(b.remaining(),3);
        assert!(b.reserve(4).is_err());b.reserve(3).unwrap();assert_eq!(b.remaining(),0);
    }
    #[test] fn exhausted_record_limit_reports_no_available_writes(){
        let t=Temp::new();let mut b=BudgetLedger::create(&t.0.join("budget"),10).unwrap();
        b.records=MAX_RECORDS;
        assert_eq!(b.remaining(),0);
        assert!(b.reserve(1).is_err());
    }
    #[test] fn partial_record_fails_closed(){
        let t=Temp::new();let p=t.0.join("budget");drop(BudgetLedger::create(&p,10).unwrap());
        OpenOptions::new().append(true).open(&p).unwrap().write_all(&[1,2]).unwrap();
        assert!(BudgetLedger::open(&p).is_err());
    }
}
