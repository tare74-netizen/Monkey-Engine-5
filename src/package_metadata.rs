// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only package header metadata for the library; no payload access.
//! Header layout reference: rc6/vendor/kraken-runtime/crates/kraken-mount-pkg/src/pkg.rs.
use crate::storage::{FileSource,ReadSource};
use std::{io,path::Path};

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Container { Ps5Full, Ps5Patch, Ps4 }
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct PackageMetadata {
    pub container:Container,
    pub bytes:u64,
    pub content_id:Option<String>,
    pub title_id:Option<String>,
}
fn invalid()->io::Error{io::Error::new(io::ErrorKind::InvalidData,"invalid or truncated package header")}
fn title_id(id:&str)->Option<String>{
    let s=id.split('-').nth(1)?.split('_').next()?;
    let b=s.as_bytes();
    if b.len()==9&&(b.starts_with(b"PPSA")||b.starts_with(b"CUSA"))&&b[4..].iter().all(u8::is_ascii_digit){
        Some(s.to_owned())
    }else{None}
}
pub fn inspect(path:&Path)->io::Result<PackageMetadata>{
    if !std::fs::symlink_metadata(path)?.is_file(){return Err(invalid());}
    let mut file=FileSource::open(path)?;
    inspect_source(&mut file)
}

/// The same bounded header parser works on an explicitly opened ordinary
/// source (local file, memory fixture or network adapter).
/// Reports header metadata only; payload and installation validation
/// belong to separate layers.
pub fn inspect_source(file:&mut dyn ReadSource)->io::Result<PackageMetadata>{
    file.validate_length()?;
    let bytes=file.len();
    if bytes<4{return Err(invalid());}
    let mut magic=[0;4];file.read_exact_at(0,&mut magic)?;
    let container=match &magic{
        b"\x7fFIH"=>Container::Ps5Full,
        b"\x7fLIH"=>Container::Ps5Patch,
        b"\x7fCNT"=>Container::Ps4,
        _=>return Err(invalid()),
    };
    // Only the public CNT content identifier is read. LIH metadata has
    // not been validated against a format reference and is left absent.
    let content_id=if container==Container::Ps5Patch{None}else{
        let at=if container==Container::Ps5Full{
            let mut field=[0;8];file.read_exact_at(0x58,&mut field)?;
            let at=u64::from_le_bytes(field);
            if at<0x60{return Err(invalid());}at
        }else{0};
        if at.checked_add(0x64).is_none_or(|end|end>bytes){return Err(invalid());}
        let mut header=[0;0x64];file.read_exact_at(at,&mut header)?;
        if &header[..4]!=b"\x7fCNT"{return Err(invalid());}
        let field=&header[0x40..0x64];
        let n=field.iter().position(|&b|b==0).unwrap_or(field.len());
        std::str::from_utf8(&field[..n]).ok().filter(|s|!s.is_empty()&&s.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'-'||b==b'_')).map(str::to_owned)
    };
    file.validate_length()?;
    if file.len()!=bytes{return Err(invalid());}
    let title_id=content_id.as_deref().and_then(title_id);
    Ok(PackageMetadata{container,bytes,content_id,title_id})
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn source_neutral_package_headers_are_bounded(){
        struct Source{bytes:Vec<u8>,reads:usize,changed:bool}
        impl ReadSource for Source{
            fn len(&self)->u64{self.bytes.len()as u64}
            fn read_exact_at(&mut self,offset:u64,out:&mut[u8])->io::Result<()>{
                let start=usize::try_from(offset).map_err(io::Error::other)?;
                let end=start.checked_add(out.len()).ok_or_else(invalid)?;
                let data=self.bytes.get(start..end).ok_or_else(invalid)?;
                out.copy_from_slice(data);self.reads+=out.len();Ok(())
            }
            fn validate_length(&mut self)->io::Result<()>{
                if self.changed&&self.reads!=0{Err(invalid())}else{Ok(())}
            }
        }
        let mut bytes=vec![0;0x164+1024];
        bytes[..4].copy_from_slice(b"\x7fFIH");
        bytes[0x58..0x60].copy_from_slice(&0x100u64.to_le_bytes());
        bytes[0x100..0x104].copy_from_slice(b"\x7fCNT");
        let content=b"EP0000-PPSA12345_00-TEST000000000000";
        bytes[0x140..0x140+content.len()].copy_from_slice(content);
        let mut src=Source{bytes,reads:0,changed:false};
        let m=inspect_source(&mut src).unwrap();
        assert_eq!(m.title_id.as_deref(),Some("PPSA12345"));
        assert_eq!(src.reads,4+8+0x64);
        src.reads=0;src.changed=true;
        assert!(inspect_source(&mut src).is_err());
        src.reads=0;src.changed=false;
        src.bytes[0x58..0x60].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(inspect_source(&mut src).is_err());
        assert_eq!(src.reads,12);
    }
    #[test]
    fn package_headers_only(){
        let dir=std::env::temp_dir().join(format!("monkey-package-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&dir).unwrap();
        let p=dir.join("sample.pkg");
        let mut bytes=vec![0;0x164];
        bytes[..4].copy_from_slice(b"\x7fFIH");
        bytes[0x58..0x60].copy_from_slice(&0x100u64.to_le_bytes());
        bytes[0x100..0x104].copy_from_slice(b"\x7fCNT");
        let content=b"EP0000-PPSA12345_00-TEST000000000000";
        bytes[0x140..0x140+content.len()].copy_from_slice(content);
        std::fs::write(&p,&bytes).unwrap();
        let m=inspect(&p).unwrap();
        assert_eq!(m.container,Container::Ps5Full);
        assert_eq!(m.title_id.as_deref(),Some("PPSA12345"));
        assert_eq!(m.content_id.as_deref(),std::str::from_utf8(content).ok());
        assert_eq!(m.bytes,bytes.len() as u64);
        std::fs::write(&p,&bytes[0x100..]).unwrap();
        assert_eq!(inspect(&p).unwrap().container,Container::Ps4);
        std::fs::write(&p,b"\x7fLIH").unwrap();
        assert_eq!(inspect(&p).unwrap().container,Container::Ps5Patch);
        std::fs::write(&p,&bytes[..0x60]).unwrap();
        assert!(inspect(&p).is_err());
        std::fs::write(&p,b"not a package").unwrap();
        assert!(inspect(&p).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
