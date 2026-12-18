// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only concatenated ordinary local files with one open handle at a time.
//! All parts must remain unchanged for the lifetime of this source.
use crate::storage::{FileSource,ReadSource};
use std::{io,path::{Path,PathBuf}};
struct Part{path:PathBuf,start:u64,end:u64}
pub struct MultipartSource{parts:Vec<Part>,length:u64,open:Option<(usize,FileSource)>}
fn invalid(s:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidInput,s)}
impl MultipartSource{
    pub fn open(paths:&[PathBuf])->io::Result<Self>{
        if paths.is_empty()||paths.len()>4096{return Err(invalid("part count"));}
        let mut parts=Vec::with_capacity(paths.len());let mut length=0u64;
        for path in paths{
            let s=FileSource::open(path)?;
            if s.is_empty(){return Err(invalid("empty part"));}
            let end=length.checked_add(s.len()).ok_or_else(||invalid("total size"))?;
            parts.push(Part{path:path.clone(),start:length,end});length=end;
        }
        Ok(Self{parts,length,open:None})
    }
    pub fn part_count(&self)->usize{self.parts.len()}
    pub fn part_path(&self,index:usize)->Option<&Path>{self.parts.get(index).map(|p|p.path.as_path())}
}
impl ReadSource for MultipartSource{
    fn len(&self)->u64{self.length}
    fn read_exact_at(&mut self,mut offset:u64,mut output:&mut [u8])->io::Result<()>{
        if offset.checked_add(output.len()as u64).is_none_or(|end|end>self.length){
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof,"multipart range"));
        }
        while !output.is_empty(){
            let index=self.parts.partition_point(|p|p.end<=offset);
            let p=&self.parts[index];
            if self.open.as_ref().is_none_or(|(i,_)|*i!=index){
                self.open=None;
                let s=FileSource::open(&p.path)?;
                if s.len()!=p.end-p.start{return Err(io::Error::new(io::ErrorKind::InvalidData,"part length changed"));}
                self.open=Some((index,s));
            }
            let n=(p.end-offset).min(output.len()as u64)as usize;
            let handle=&mut self.open.as_mut().expect("opened part").1;
            let result=handle.validate_length().and_then(|_|handle.read_exact_at(offset-p.start,&mut output[..n]))
                .and_then(|_|handle.validate_length());
            if let Err(e)=result{self.open=None;return Err(e);}
            offset+=n as u64;output=&mut output[n..];
        }
        Ok(())
    }
    fn reopen(&mut self)->io::Result<()>{
        self.open=None;
        for p in &self.parts{
            if FileSource::open(&p.path)?.len()!=p.end-p.start{
                return Err(io::Error::new(io::ErrorKind::InvalidData,"part length changed"));
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use std::{fs, sync::atomic::{AtomicU64,Ordering}};
    static NEXT:AtomicU64=AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp{
        fn new()->Self{
            let p=std::env::temp_dir().join(format!("monkey-parts-{}-{}-{}",std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
                NEXT.fetch_add(1,Ordering::Relaxed)));
            fs::create_dir(&p).unwrap();Self(p)
        }
        fn part(&self,name:&str,b:&[u8])->PathBuf{let p=self.0.join(name);fs::write(&p,b).unwrap();p}
    }
    impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
    #[test]fn cross_parts(){
        let t=Temp::new();let paths=[t.part("a",b"abc"),t.part("b",b"defg"),t.part("c",b"h")];
        let mut s=MultipartSource::open(&paths).unwrap();assert_eq!(s.len(),8);assert_eq!(s.part_count(),3);
        let mut b=[0;6];s.read_exact_at(2,&mut b).unwrap();assert_eq!(&b,b"cdefgh");
        s.read_exact_at(0,&mut b).unwrap();assert_eq!(&b,b"abcdef");
        s.read_exact_at(8,&mut []).unwrap();assert!(s.read_exact_at(8,&mut [0]).is_err());
        assert!(s.read_exact_at(u64::MAX,&mut [0;2]).is_err());
    }
    #[test]fn opened_part_growth_and_explicit_reopen(){
        let t=Temp::new();
        let p=t.part("data",b"abcd");
        let mut s=MultipartSource::open(std::slice::from_ref(&p)).unwrap();
        let mut b=[0;1];s.read_exact_at(0,&mut b).unwrap();
        assert_eq!(b,[b'a']);
        fs::write(&p,b"abcde").unwrap();
        assert_eq!(s.read_exact_at(0,&mut b).unwrap_err().kind(),io::ErrorKind::InvalidData);
        assert!(s.reopen().is_err());
        fs::write(&p,b"abcd").unwrap();
        s.reopen().unwrap();
        s.read_exact_at(3,&mut b).unwrap();assert_eq!(b,[b'd']);
    }
    #[test]fn invalid_parts_and_reopen(){
        let t=Temp::new();assert!(MultipartSource::open(&[]).is_err());
        assert!(MultipartSource::open(&[t.part("empty",b"")]).is_err());
        let p=t.part("data",b"abc");let mut s=MultipartSource::open(std::slice::from_ref(&p)).unwrap();
        s.reopen().unwrap();fs::write(&p,b"longer").unwrap();assert!(s.reopen().is_err());
        assert!(s.read_exact_at(0,&mut [0]).is_err());
    }
}
