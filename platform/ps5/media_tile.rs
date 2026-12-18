// SPDX-License-Identifier: GPL-3.0-or-later
//! Separate Media web shortcut. No game installation, title replacement or ELF launch.
use std::{fs,io::{self,Write},path::Path};

const ID:&str="MMNT50001";
const ICON:&[u8]=include_bytes!("media-icon.png");

fn metadata(port:u16)->Vec<u8>{
    format!("{{\"applicationCategoryType\":65536,\"titleId\":\"{ID}\",\"localizedParameters\":{{\"defaultLanguage\":\"en-US\",\"en-US\":{{\"titleName\":\"Monkey Mount 5\"}}}},\"deeplinkUri\":\"http://127.0.0.1:{port}/\"}}\n").into_bytes()
}
fn write_new(path:&Path,bytes:&[u8])->io::Result<()>{
    let mut file=fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}
fn matches_file(path:&Path,expected:&[u8])->io::Result<bool>{
    let info=fs::symlink_metadata(path)?;
    Ok(info.is_file()&&info.len()==expected.len() as u64&&fs::read(path)?==expected)
}
fn prepare(base:&Path,root:&Path,port:u16,installed:bool)->io::Result<()>{
    if port==0||base.canonicalize()?!=base||root.canonicalize()?!=root{
        return Err(io::Error::other("invalid Media shortcut root or port"));
    }
    let dir=base.join(ID);
    let sys=dir.join("sce_sys");
    let param=sys.join("param.json");
    let icon=sys.join("icon0.png");
    let owner=root.join("media-tile-v1");
    let bytes=metadata(port);
    match fs::symlink_metadata(&dir){
        Ok(m)=>{
            if !m.is_dir()||!fs::symlink_metadata(&sys)?.is_dir()||
                !matches_file(&owner,&bytes)?||!matches_file(&param,&bytes)?||!matches_file(&icon,ICON)?{
                return Err(io::Error::other("existing Media title or port differs, left untouched"));
            }
        }
        Err(e) if e.kind()==io::ErrorKind::NotFound&&!installed=>{
            if owner.try_exists()?&&!matches_file(&owner,&bytes)?{
                return Err(io::Error::other("Media ownership conflict"));
            }
            fs::create_dir(&dir)?;
            fs::create_dir(&sys)?;
            write_new(&icon,ICON)?;
            write_new(&param,&bytes)?;
            if !owner.try_exists()?{write_new(&owner,&bytes)?;}
        }
        Err(e)=>return Err(e),
    }
    Ok(())
}

#[cfg(target_os="freebsd")]
pub(super) fn register(root:&Path,port:u16)->io::Result<&'static str>{
    use monkey_engine_core::application_runtime::InstallationEvidence::*;
    if !crate::native_actions::title_dir_available(){
        return Err(io::ErrorKind::Unsupported.into());
    }
    let installed=match crate::native_observe::installation_evidence(ID)?{
        NotInstallingPresent=>true,
        NotInstallingAbsent=>false,
        _=>return Err(io::Error::new(io::ErrorKind::WouldBlock,"Media title state unresolved")),
    };
    prepare(Path::new("/user/app"),root,port,installed)?;
    if installed{return Ok("registered title present");}
    let mut attempted=0;
    let mut title=[0u8;10];
    title[..9].copy_from_slice(ID.as_bytes());
    // SAFETY: fixed NUL-terminated strings and a live output for the synchronous SDK call.
    let rc=unsafe{crate::native_actions::monkey_ps5_register_title_dir(
        c"/user/app/".as_ptr(),title.as_ptr(),10,&mut attempted)};
    match (attempted,rc){
        (1,0)=>Ok("registration confirmed, Media visibility unverified"),
        (1,1)=>Ok("registration pending"),
        _=>Err(io::Error::other(format!("Media registration unconfirmed ({rc})"))),
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn shortcut_has_own_identity_and_never_replaces_files(){
        let root=std::env::temp_dir().join(format!("mm-media-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&root).unwrap();
        let base=root.join("app");
        fs::create_dir(&base).unwrap();
        assert!(prepare(&base,&root,8080,true).is_err());
        prepare(&base,&root,8080,false).unwrap();
        prepare(&base,&root,8080,true).unwrap();
        let sys=base.join(ID).join("sce_sys");
        let text=fs::read_to_string(sys.join("param.json")).unwrap();
        assert!(text.contains("http://127.0.0.1:8080/"));
        assert!(prepare(&base,&root,9090,true).is_err());
        fs::write(sys.join("icon0.png"),b"foreign").unwrap();
        assert!(prepare(&base,&root,8080,false).is_err());
        assert_eq!(fs::read(sys.join("icon0.png")).unwrap(),b"foreign");
        fs::remove_dir_all(root).unwrap();
    }
}
