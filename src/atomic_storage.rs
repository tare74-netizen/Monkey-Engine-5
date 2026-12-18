// SPDX-License-Identifier: GPL-3.0-or-later
//! Publication helpers for private, single-writer metadata and cache roots.
//! No recursive deletion, symlink following or arbitrary source cleanup.
use std::{fs::{self,File},io,path::{Path,PathBuf}};
fn invalid()->io::Error{io::Error::new(io::ErrorKind::InvalidData,"unexpected private staging entry")}
pub(crate) fn absent(path:&Path)->io::Result<()>{
    match fs::symlink_metadata(path){
        Err(e) if e.kind()==io::ErrorKind::NotFound=>Ok(()),
        Err(e)=>Err(e),
        Ok(_)=>Err(io::Error::new(io::ErrorKind::AlreadyExists,"destination already exists")),
    }
}
pub(crate) fn pending_dir(dest:&Path)->io::Result<PathBuf>{
    let name=dest.file_name().and_then(|n|n.to_str()).ok_or_else(invalid)?;
    Ok(dest.with_file_name(format!(".creating-{name}")))
}
/// Return the known regular files, or fail before modifying anything.
pub(crate) fn known_files(dir:&Path,names:&[&str])->io::Result<Vec<PathBuf>>{
    if !fs::symlink_metadata(dir)?.is_dir(){return Err(invalid());}
    let mut found=Vec::new();
    for item in fs::read_dir(dir)?{
        let item=item?;
        if !item.file_type()?.is_file()||!item.file_name().to_str().is_some_and(|s|names.contains(&s)){
            return Err(invalid());
        }
        found.push(item.path());
    }
    Ok(found)
}
pub(crate) fn remove_known_dir(dir:&Path,names:&[&str])->io::Result<()>{
    let files=known_files(dir,names)?;
    for path in files{fs::remove_file(path)?;}
    fs::remove_dir(dir)?;
    File::open(dir.parent().ok_or_else(invalid)?)?.sync_all()
}
/// Caller holds exclusive ownership of the destination namespace. Publish
/// only after the new directory and its files are durable. A failed parent
/// sync may leave a fully initialized final directory; never roll it back.
pub(crate) fn publish_dir<T>(dest:&Path,names:&[&str],build:impl FnOnce(&Path)->io::Result<T>)->io::Result<T>{
    absent(dest)?;
    let pending=pending_dir(dest)?;
    fs::create_dir(&pending)?;
    let result=(||{
        let value=build(&pending)?;
        File::open(&pending)?.sync_all()?;
        absent(dest)?;
        fs::rename(&pending,dest)?;
        File::open(dest.parent().ok_or_else(invalid)?)?.sync_all()?;
        Ok(value)
    })();
    if result.is_err()&&fs::symlink_metadata(&pending).is_ok(){let _=remove_known_dir(&pending,names);}
    result
}
/// Strict recognition of the old unique temporary file names.
pub(crate) fn numbered_pending(name:&str,prefix:&str)->bool{
    name.strip_prefix(prefix).and_then(|s|s.strip_suffix(".pending"))
        .and_then(|s|s.split_once('-')).is_some_and(|(a,b)|
            !a.is_empty()&&!b.is_empty()&&a.bytes().all(|c|c.is_ascii_digit())&&b.bytes().all(|c|c.is_ascii_digit()))
}
pub(crate) fn clean_pending_files(dir:&Path,prefix:&str)->io::Result<()>{
    let mut changed=false;
    for item in fs::read_dir(dir)?{
        let item=item?;
        if item.file_name().to_str().is_some_and(|s|numbered_pending(s,prefix)){
            if !item.file_type()?.is_file(){return Err(invalid());}
            fs::remove_file(item.path())?;changed=true;
        }
    }
    if changed{File::open(dir)?.sync_all()?;}
    Ok(())
}
/// A legacy partial creation must have no possible committed records.
pub(crate) fn short_prefix(path:&Path,header:&[u8],limit:u64)->io::Result<bool>{
    use std::io::Read;
    let m=fs::symlink_metadata(path)?;
    if !m.is_file()||m.len()>=limit{return Ok(false);}
    let mut bytes=Vec::new();
    File::open(path)?.take(limit).read_to_end(&mut bytes)?;
    let n=bytes.len().min(header.len());
    Ok(bytes[..n]==header[..n])
}
