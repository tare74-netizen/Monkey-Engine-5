// SPDX-License-Identifier: GPL-3.0-or-later
//! Generic bounded source adapters for ordinary authorized data.
use crate::storage::ReadSource;
use std::io;
pub struct CallbackSource<F> { length: u64, read: F }
impl<F> CallbackSource<F> {
    pub fn new(length: u64, read: F) -> Self { Self { length, read } }
}
fn range(len: u64, offset: u64, count: usize) -> io::Result<()> {
    let count = u64::try_from(count).map_err(|_| io::ErrorKind::InvalidInput)?;
    if offset.checked_add(count).filter(|end| *end <= len).is_none() {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "source range"));
    }
    Ok(())
}
impl<F: FnMut(u64, &mut [u8]) -> io::Result<()>> ReadSource for CallbackSource<F> {
    fn len(&self) -> u64 { self.length }
    fn read_exact_at(&mut self, offset: u64, out: &mut [u8]) -> io::Result<()> {
        range(self.length,offset,out.len())?;
        (self.read)(offset,out)
    }
}
pub struct SourceView<S> { source: S, start: u64, length: u64, parent_length: u64 }
impl<S: ReadSource> SourceView<S> {
    pub fn new(source: S, start: u64, length: u64) -> io::Result<Self> {
        let parent_length=source.len();
        if start.checked_add(length).filter(|end| *end <= parent_length).is_none() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"invalid view"));
        }
        Ok(Self { source,start,length,parent_length })
    }
}
impl<S: ReadSource> ReadSource for SourceView<S> {
    fn len(&self) -> u64 { self.length }
    fn read_exact_at(&mut self, offset: u64, out: &mut [u8]) -> io::Result<()> {
        range(self.length,offset,out.len())?;
        if self.source.len()!=self.parent_length{return Err(io::Error::new(io::ErrorKind::InvalidData,"parent length changed"));}
        self.source.read_exact_at(self.start + offset,out)?;
        if self.source.len()!=self.parent_length{return Err(io::Error::new(io::ErrorKind::InvalidData,"parent length changed during read"));}
        Ok(())
    }
    fn reopen(&mut self)->io::Result<()> {
        self.source.reopen()?;
        if self.source.len()!=self.parent_length{return Err(io::Error::new(io::ErrorKind::InvalidData,"parent length changed"));}
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{MemorySource,read_bounded};
    #[test] fn view_and_bounds() {
        let mut s = SourceView::new(MemorySource(b"abcdef"),1,3).unwrap();
        assert_eq!(read_bounded(&mut s,1,2,2).unwrap(),b"cd");
        assert!(read_bounded(&mut s,2,2,4).is_err());
    }
    #[test] fn invalid_view() {
        assert!(SourceView::new(MemorySource(b"a"),u64::MAX,1).is_err());
    }
    #[test] fn view_reopen_validates_parent(){
        struct Mutable { bytes:Vec<u8>, next:usize }
        impl ReadSource for Mutable {
            fn len(&self)->u64{self.bytes.len() as u64}
            fn read_exact_at(&mut self,o:u64,b:&mut[u8])->io::Result<()>{
                range(self.len(),o,b.len())?;
                b.copy_from_slice(&self.bytes[o as usize..o as usize+b.len()]);Ok(())
            }
            fn reopen(&mut self)->io::Result<()>{self.bytes.resize(self.next,0);Ok(())}
        }
        let mut a=SourceView::new(Mutable{bytes:b"abcd".to_vec(),next:4},1,2).unwrap();
        a.reopen().unwrap();assert_eq!(read_bounded(&mut a,0,2,2).unwrap(),b"bc");
        let mut b=SourceView::new(Mutable{bytes:b"abcd".to_vec(),next:5},1,2).unwrap();
        assert!(b.reopen().is_err());assert!(read_bounded(&mut b,0,2,2).is_err());
    }
    #[test] fn view_rejects_parent_length_change_during_read(){
        struct Changing(u64);
        impl ReadSource for Changing{
            fn len(&self)->u64{self.0}
            fn read_exact_at(&mut self,_:u64,b:&mut[u8])->io::Result<()>{b.fill(9);self.0+=1;Ok(())}
        }
        let mut view=SourceView::new(Changing(4),1,2).unwrap();
        assert_eq!(read_bounded(&mut view,0,2,2).unwrap_err().kind(),io::ErrorKind::InvalidData);
    }
    #[test] fn zero_length_at_view_end(){
        let mut view=SourceView::new(MemorySource(b"abcd"),1,2).unwrap();
        assert!(read_bounded(&mut view,2,0,0).unwrap().is_empty());
        assert!(read_bounded(&mut view,3,0,0).is_err());
        assert!(read_bounded(&mut view,u64::MAX,1,1).is_err());
    }
    #[test] fn callback_bounds() {
        let mut s = CallbackSource::new(4, |_:u64,out:&mut [u8]| { out.fill(7); Ok(()) });
        assert_eq!(read_bounded(&mut s,0,4,4).unwrap(),vec![7;4]);
        assert!(s.read_exact_at(3,&mut [0;2]).is_err());
    }
}
