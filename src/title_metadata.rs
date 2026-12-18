// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded loose title metadata and artwork for ordinary library presentation.
use crate::storage::{FileSource,ReadSource};
use std::{fs,io,path::Path};
pub const MAX_PARAM:usize=64*1024;
pub const MAX_ICON:usize=1024*1024;
fn invalid()->io::Error{io::Error::new(io::ErrorKind::InvalidData,"invalid title sidecar")}
fn sidecar(root:&Path,name:&str,max:usize)->io::Result<Vec<u8>>{
    if !fs::symlink_metadata(root)?.is_dir(){return Err(invalid());}
    let dir=root.join("sce_sys");
    if !fs::symlink_metadata(&dir)?.is_dir(){return Err(invalid());}
    let path=dir.join(name);
    if !fs::symlink_metadata(&path)?.is_file(){return Err(invalid());}
    let mut file=FileSource::open(&path)?;
    let n=usize::try_from(file.len()).ok().filter(|n|*n>0&&*n<=max).ok_or_else(invalid)?;
    let mut out=vec![0;n];
    file.read_exact_at(0,&mut out)?;
    file.validate_length()?;
    Ok(out)
}
pub fn param(root:&Path)->io::Result<Vec<u8>>{sidecar(root,"param.json",MAX_PARAM)}
pub fn icon(root:&Path)->io::Result<Vec<u8>>{
    let b=sidecar(root,"icon0.png",MAX_ICON)?;
    icon_dimensions(&b)?;
    Ok(b)
}
fn icon_dimensions(b:&[u8])->io::Result<()> {
    if b.len()<33||&b[..8]!=b"\x89PNG\r\n\x1a\n"||&b[8..16]!=b"\0\0\0\rIHDR"{return Err(invalid());}
    let width=u32::from_be_bytes(b[16..20].try_into().unwrap());
    let height=u32::from_be_bytes(b[20..24].try_into().unwrap());
    if !(1..=2048).contains(&width)||!(1..=2048).contains(&height){return Err(invalid());}
    Ok(())
}

/// Check PNG framing and chunk checksums before serving optional artwork.
/// Pixel decoding stays in the browser.
pub fn check_preview_png(b:&[u8])->io::Result<()>{
    if b.len()>MAX_ICON{return Err(invalid());}
    icon_dimensions(b)?;
    let mut rest=&b[8..];
    let mut data=false;
    for i in 0..4096{
        if rest.len()<12{return Err(invalid());}
        let n=u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
        if n>rest.len()-12{return Err(invalid());}
        let crc=u32::from_be_bytes(rest[8+n..12+n].try_into().unwrap());
        if crc32fast::hash(&rest[4..8+n])!=crc{return Err(invalid());}
        match &rest[4..8]{
            b"IHDR" if i!=0=>return Err(invalid()),
            b"IDAT" if n>0=>data=true,
            b"IEND" if data&&n==0&&rest.len()==12=>return Ok(()),
            b"IEND"=>return Err(invalid()),
            _=>{}
        }
        rest=&rest[12+n..];
    }
    Err(invalid())
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn bounded_sidecars(){
        let root=std::env::temp_dir().join(format!("monkey-title-meta-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&root).unwrap();
        let sys=root.join("sce_sys");fs::create_dir(&sys).unwrap();
        let json=br#"{"titleId":"PPSA12345","titleName":"Sample"}"#;
        fs::write(sys.join("param.json"),json).unwrap();
        assert_eq!(param(&root).unwrap(),json);
        fs::write(sys.join("param.json"),vec![0;MAX_PARAM+1]).unwrap();
        assert!(param(&root).is_err());
        let mut png=vec![0;33];png[..16].copy_from_slice(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR");
        png[16..20].copy_from_slice(&512u32.to_be_bytes());
        png[20..24].copy_from_slice(&512u32.to_be_bytes());
        fs::write(sys.join("icon0.png"),&png).unwrap();
        assert_eq!(icon(&root).unwrap(),png);
        png[16..20].copy_from_slice(&4096u32.to_be_bytes());
        fs::write(sys.join("icon0.png"),&png).unwrap();
        assert!(icon(&root).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
