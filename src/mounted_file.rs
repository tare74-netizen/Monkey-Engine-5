// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only host files, including files on an OS-mounted network filesystem.
//! Reopen is explicit after a transient I/O failure; no network protocol or platform hooks.
use crate::storage::{FileSource,ReadSource};
use std::{io,path::{Path,PathBuf}};

pub struct MountedFile {
    path:PathBuf,
    length:u64,
    source:Option<FileSource>,
}
impl MountedFile {
    pub fn open(path:&Path)->io::Result<Self>{
        let source=FileSource::open(path)?;
        Ok(Self{path:path.to_path_buf(),length:source.len(),source:Some(source)})
    }
    pub fn connected(&self)->bool{self.source.is_some()}
    /// Reopen the same caller-selected path. Content identity is checked by the
    /// consuming verified-data pipeline; matching length alone proves nothing.
    pub fn reconnect(&mut self)->io::Result<()>{
        self.source=None;
        let source=FileSource::open(&self.path)?;
        if source.len()!=self.length {
            self.source=None;
            return Err(io::Error::new(io::ErrorKind::InvalidData,"source length changed"));
        }
        self.source=Some(source);Ok(())
    }
}
impl ReadSource for MountedFile {
    fn len(&self)->u64{self.length}
    fn reopen(&mut self)->io::Result<()>{self.reconnect()}
    fn read_exact_at(&mut self,offset:u64,out:&mut[u8])->io::Result<()>{
        if offset.checked_add(u64::try_from(out.len()).map_err(|_|io::ErrorKind::InvalidInput)?)
            .filter(|end|*end<=self.length).is_none(){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"invalid range"));
        }
        let source=self.source.as_mut().ok_or_else(||io::Error::new(io::ErrorKind::NotConnected,"reopen required"))?;
        let result=source.validate_length().and_then(|_|source.read_exact_at(offset,out))
            .and_then(|_|source.validate_length());
        if result.is_err(){self.source=None;}
        result
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use std::{fs,sync::atomic::{AtomicU64,Ordering}};
    static NEXT:AtomicU64=AtomicU64::new(0);
    #[test] fn rejects_growth_even_for_small_reads(){
        let path=std::env::temp_dir().join(format!("monkey-mountfile-{}-{}",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
        fs::write(&path,b"abcd").unwrap();
        let mut source=MountedFile::open(&path).unwrap();
        fs::write(&path,b"abcde").unwrap();
        assert!(source.read_exact_at(0,&mut [0;1]).is_err());
        assert!(!source.connected());
        assert!(source.reconnect().is_err());
        drop(source);fs::remove_file(path).unwrap();
    }
    #[test] fn reopen_after_truncation(){
        let path=std::env::temp_dir().join(format!("monkey-mountfile-{}-{}",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
        fs::write(&path,b"abcd").unwrap();
        let mut source=MountedFile::open(&path).unwrap();let mut b=[0;4];
        source.read_exact_at(0,&mut b).unwrap();assert_eq!(&b,b"abcd");
        fs::write(&path,b"a").unwrap();
        assert!(source.read_exact_at(0,&mut b).is_err());assert!(!source.connected());
        assert!(source.reconnect().is_err());
        fs::write(&path,b"abcd").unwrap();source.reconnect().unwrap();
        source.read_exact_at(0,&mut b).unwrap();assert_eq!(&b,b"abcd");
        fs::remove_file(&path).unwrap();
        assert!(source.reconnect().is_err());assert!(!source.connected());
        assert!(source.read_exact_at(0,&mut b).is_err());
    }
}
