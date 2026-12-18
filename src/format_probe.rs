// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded identification of ordinary compressed file headers.
//! A matching magic is not full archive validation or authenticity.
use std::{fs::File,io::{self,Read},path::Path};
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Header { ZstdFrame, Lz4Frame, Unknown }
pub fn identify(bytes:&[u8])->Header{
    match bytes.get(..4){
        Some([0x28,0xb5,0x2f,0xfd])=>Header::ZstdFrame,
        Some([0x04,0x22,0x4d,0x18])=>Header::Lz4Frame,
        _=>Header::Unknown,
    }
}
/// Read at most four bytes from a regular local file. No extraction.
pub fn inspect(path:&Path)->io::Result<Header>{
    let m=std::fs::symlink_metadata(path)?;
    if !m.is_file(){return Err(io::Error::new(io::ErrorKind::InvalidInput,"not a regular file"));}
    let mut f=File::open(path)?;
    if !f.metadata()?.is_file(){
        return Err(io::Error::new(io::ErrorKind::InvalidInput,"not a regular file"));
    }
    let mut b=[0u8;4];let mut n=0;
    while n<b.len(){
        match f.read(&mut b[n..]){
            Ok(0)=>break,Ok(count)=>n+=count,
            Err(e) if e.kind()==io::ErrorKind::Interrupted=>continue,
            Err(e)=>return Err(e),
        }
    }
    Ok(identify(&b[..n]))
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn ordinary_magic(){
        assert_eq!(identify(&[0x28,0xb5,0x2f,0xfd,0]),Header::ZstdFrame);
        assert_eq!(identify(&[4,0x22,0x4d,0x18]),Header::Lz4Frame);
        assert_eq!(identify(&[0x28,0xb5,0x2f]),Header::Unknown);
        assert_eq!(identify(b"fake.zst"),Header::Unknown);
        assert_eq!(identify(&[]),Header::Unknown);
    }
}
