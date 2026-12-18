// SPDX-License-Identifier: GPL-3.0-or-later
//! Private loose-file preparation for a selected ordinary archive. The packed
//! volumes remain at their source. No executable is modified or registered.
use crate::{bananapipe::{self,Bnp2File,Bnp2Location,Bnp2Options,CatalogueFile},
    disk_cache::{key,Key},persistent_index::NetworkGenerations,storage::{FileSource,ReadSource}};
use serde_json::{json,Value};
use sha2::{Digest,Sha256};
use std::{fs::{self,File,OpenOptions},io::{self,Read,Write},net::SocketAddrV4,path::Path};

const MAX_MANIFEST:u64=16*1024*1024;
fn invalid(s:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidData,s)}
fn hex(k:Key)->String{
    use std::fmt::Write as _;
    let mut value=String::with_capacity(64);
    for b in k{write!(&mut value,"{b:02x}").expect("write string");}value
}
fn private_dir(path:&Path)->io::Result<()>{
    match fs::create_dir(path){Ok(())=>{},Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>{},Err(e)=>return Err(e)}
    if !fs::symlink_metadata(path)?.is_dir(){return Err(invalid("preparation directory"));}
    Ok(())
}
fn read_bounded(path:&Path,max:u64)->io::Result<Vec<u8>>{
    let m=fs::symlink_metadata(path)?;
    if !m.is_file()||m.len()>max{return Err(invalid("preparation record bounds"));}
    let mut bytes=Vec::new();File::open(path)?.take(max+1).read_to_end(&mut bytes)?;
    if bytes.len()as u64!=m.len(){return Err(invalid("preparation record changed"));}
    Ok(bytes)
}
fn sync_directories(root:&Path)->io::Result<()>{
    let mut dirs=vec![root.to_path_buf()];let mut at=0;
    while at<dirs.len(){
        for entry in fs::read_dir(&dirs[at])?{
            let entry=entry?;
            if entry.file_type()?.is_dir(){dirs.push(entry.path());}
            if dirs.len()>200_000{return Err(invalid("preparation directory budget"));}
        }
        at+=1;
    }
    for dir in dirs.iter().rev(){File::open(dir)?.sync_all()?;}
    Ok(())
}
fn generation_name(s:&str)->bool{
    s.strip_prefix("generation-").and_then(|v|v.split_once('-')).is_some_and(|(a,b)|
        !a.is_empty()&&!b.is_empty()&&a.bytes().all(|c|c.is_ascii_digit())&&b.bytes().all(|c|c.is_ascii_digit()))
}
fn current(root:&Path)->io::Result<Option<String>>{
    let bytes=match read_bounded(&root.join("current"),128){
        Ok(bytes)=>bytes,Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(None),Err(e)=>return Err(e),
    };
    let name=std::str::from_utf8(&bytes).map_err(io::Error::other)?;
    if !generation_name(name)||!fs::symlink_metadata(root.join(name))?.is_dir(){return Err(invalid("preparation current generation"));}
    Ok(Some(name.to_owned()))
}
fn relative<'a>(parent:&str,path:&'a str)->Option<&'a str>{
    if parent.is_empty(){Some(path)}else{path.strip_prefix(parent).and_then(|s|s.strip_prefix('/'))}
}
fn rows<'a>(files:&'a[CatalogueFile],parent:&str)->Vec<&'a CatalogueFile>{
    files.iter().filter(|f|relative(parent,&f.path).is_some()).collect()
}
fn snapshot(files:&[&CatalogueFile])->Value{
    json!(files.iter().map(|f|json!({"path":f.path,"bytes":f.size,"revision":f.revision})).collect::<Vec<_>>())
}
fn asset_name(parent:&str,f:&CatalogueFile,volumes:&std::collections::BTreeSet<String>)->Option<String>{
    let rel=relative(parent,&f.path)?;
    let lower=rel.to_ascii_lowercase();
    if volumes.contains(rel)||matches!(lower.as_str(),"ampr_zstd.index"|"ampr_assets.index")
        ||lower.rsplit('/').next()==Some("libsceampr.sprx")
        ||lower.split('/').any(|p|p.starts_with('.')||matches!(p,"saves"|"save-backups"|"savedata")){
        return None;
    }
    Some(rel.to_owned())
}
fn inspect_source(address:SocketAddrV4,options:Bnp2Options,parent:&str,expected:&Value)->io::Result<()>{
    let fresh=bananapipe::parse_catalogue(address,&bananapipe::catalogue_with_options(address,options)?)?;
    if snapshot(&rows(&fresh,parent))!=*expected{return Err(invalid("network source changed; rescan before preparation"));}
    Ok(())
}
fn prepared_identity(root:&Path)->io::Result<String>{
    let meta:Value=serde_json::from_slice(&crate::title_metadata::param(root)?).map_err(io::Error::other)?;
    meta["titleId"].as_str().filter(|id|crate::title_profiles::valid_id(id)).map(str::to_owned)
        .ok_or_else(||invalid("prepared source title identity"))
}
fn verify(root:&Path,source:&Value,index:&str,assets:&[(String,&CatalogueFile)],gate:&mut impl FnMut()->io::Result<()>)->io::Result<bool>{
    let manifest:Value=serde_json::from_slice(&read_bounded(&root.join("manifest.json"),MAX_MANIFEST)?).map_err(io::Error::other)?;
    if manifest["version"]!=1||manifest["source"]!=*source||manifest["index"]!=index{return Ok(false);}
    let entries=manifest["files"].as_array().ok_or_else(||invalid("preparation manifest files"))?;
    if entries.len()!=assets.len(){return Ok(false);}
    let files=root.join("files");
    if !fs::symlink_metadata(&files)?.is_dir(){return Ok(false);}
    let canonical=files.canonicalize()?;
    for ((rel,f),entry) in assets.iter().zip(entries){
        gate()?;
        if entry["path"].as_str()!=Some(rel.as_str())||entry["bytes"].as_u64()!=Some(f.size){return Ok(false);}
        let path=files.join(rel);
        if path.canonicalize()?!=canonical.join(rel)||!fs::symlink_metadata(&path)?.is_file(){return Ok(false);}
        let mut file=FileSource::open(&path)?;
        if file.len()!=f.size||entry["digest"].as_str()!=Some(hex(file.sha256()?).as_str()){return Ok(false);}
    }
    Ok(true)
}
/// Prepare the files that remain outside compressed volumes. An existing
/// complete generation is reused only after checking revisions and its files.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stage(maps:&NetworkGenerations,address:SocketAddrV4,options:Bnp2Options,
    parent:&str,files:&[CatalogueFile],volumes:&std::collections::BTreeSet<String>,index:Key,index_bytes:u64,limit:u64,force:bool,
    mut gate:impl FnMut()->io::Result<()>)->io::Result<Value>{
    let selected=rows(files,parent);
    let source=snapshot(&selected);
    let assets=selected.iter().filter_map(|f|asset_name(parent,f,volumes).map(|name|(name,*f))).collect::<Vec<_>>();
    let bytes=assets.iter().try_fold(0u64,|sum,(_,f)|sum.checked_add(f.size).ok_or_else(||invalid("preparation size overflow")))?;
    if bytes.checked_add(index_bytes).is_none_or(|n|n>limit){return Err(invalid("preparation exceeds configured cache limit"));}
    if !assets.iter().any(|(name,f)|name=="sce_sys/param.json"&&f.size>0){
        return Err(invalid("source identity metadata missing"));
    }
    let boot_file=assets.iter().any(|(name,f)|name=="eboot.bin"&&f.size>0);
    if !boot_file{return Err(invalid("nonempty loose eboot.bin missing from selected source"));}
    if assets.len()>100_000{return Err(invalid("source preparation file budget"));}
    gate()?;inspect_source(address,options,parent,&source)?;
    let namespace=maps.indexes().parent().ok_or_else(||invalid("preparation owner root"))?.join("source-preparation-v1");
    private_dir(&namespace)?;
    let root=namespace.join(hex(key(format!("{address}/{parent}").as_bytes())));private_dir(&root)?;
    let index=hex(index);
    let old=current(&root)?;
    if !force&&selected.iter().all(|f|f.revision.is_some()){
        if let Some(name)=&old{
            // A damaged preparation is regenerated, not treated as ready.
            if verify(&root.join(name),&source,&index,&assets,&mut gate).unwrap_or(false){
                gate()?;inspect_source(address,options,parent,&source)?;
                let title=prepared_identity(&root.join(name).join("files"))?;
                return Ok(json!({"source_cache_ready":true,"reused":true,"title_id":title,"prepared_files":assets.len(),
                    "prepared_bytes":bytes,"index_bytes":index_bytes,"boot_file_present":boot_file,"preparation_generation":name}));
            }
        }
    }
    let nonce=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(io::Error::other)?.as_nanos();
    let name=format!("generation-{}-{nonce}",std::process::id());
    let pending=root.join(format!(".pending-{}-{nonce}",std::process::id()));
    fs::create_dir(&pending)?;
    let result=(||->io::Result<Value>{
        let directory=pending.join("files");fs::create_dir(&directory)?;
        let mut entries=Vec::new();let mut buffer=vec![0u8;1024*1024];
        for (rel,f) in &assets{
            gate()?;
            let dest=directory.join(rel);
            fs::create_dir_all(dest.parent().ok_or_else(||invalid("preparation file parent"))?)?;
            let mut out=OpenOptions::new().write(true).create_new(true).open(&dest)?;
            let mut input=Bnp2File::open(&Bnp2Location::new(address,f.path.clone())?.with_options(options))?;
            if input.len()!=f.size{return Err(invalid("source file size changed"));}
            let mut hash=Sha256::new();let mut at=0u64;
            while at<f.size{
                gate()?;
                let n=(f.size-at).min(buffer.len()as u64)as usize;
                input.read_exact_at(at,&mut buffer[..n])?;
                out.write_all(&buffer[..n])?;hash.update(&buffer[..n]);at+=n as u64;
            }
            input.validate_length()?;out.sync_all()?;drop(out);
            let digest:Key=hash.finalize().into();
            let mut check=FileSource::open(&dest)?;
            if check.len()!=f.size||check.sha256()?!=digest{return Err(invalid("preparation file verification failed"));}
            entries.push(json!({"path":rel,"bytes":f.size,"digest":hex(digest)}));
        }
        let title=prepared_identity(&directory)?;
        let manifest=serde_json::to_vec(&json!({"version":1,"source":source,"index":index,"files":entries})).map_err(io::Error::other)?;
        if manifest.len()as u64>MAX_MANIFEST{return Err(invalid("preparation manifest too large"));}
        let mut out=OpenOptions::new().create_new(true).write(true).open(pending.join("manifest.json"))?;
        out.write_all(&manifest)?;out.sync_all()?;drop(out);
        gate()?;inspect_source(address,options,parent,&source)?;gate()?;
        // Never replace a complete generation on a failed transfer.
        sync_directories(&pending)?;crate::atomic_storage::absent(&root.join(&name))?;
        fs::rename(&pending,root.join(&name))?;File::open(&root)?.sync_all()?;
        let pointer=root.join(format!(".current-{}-{nonce}",std::process::id()));
        let mut out=OpenOptions::new().create_new(true).write(true).open(&pointer)?;
        out.write_all(name.as_bytes())?;out.sync_all()?;drop(out);
        fs::rename(&pointer,root.join("current"))?;File::open(&root)?.sync_all()?;
        Ok(json!({"source_cache_ready":true,"reused":false,"title_id":title,"prepared_files":assets.len(),
            "prepared_bytes":bytes,"index_bytes":index_bytes,"boot_file_present":boot_file,"preparation_generation":name}))
    })();
    // Only the just-created private pending directory is removed on failure.
    if result.is_err()&&fs::symlink_metadata(&pending).is_ok(){let _=fs::remove_dir_all(&pending);}
    result
}

fn safe_relative(s:&str)->bool{
    !s.is_empty()&&s.split('/').all(|p|!p.is_empty()&&p!="."&&p!=".."&&
        !p.chars().any(|c|c=='\\'||c==':'||c.is_control()))
}
fn owned_generation(directory:&Path)->io::Result<u64>{
    if !fs::symlink_metadata(directory)?.is_dir(){return Err(invalid("old preparation directory"));}
    let manifest:Value=serde_json::from_slice(&read_bounded(&directory.join("manifest.json"),MAX_MANIFEST)?).map_err(io::Error::other)?;
    if manifest["version"]!=1{return Err(invalid("old preparation manifest version"));}
    let files=manifest["files"].as_array().ok_or_else(||invalid("old preparation files"))?;
    if files.len()>100_000{return Err(invalid("old preparation file budget"));}
    let mut expected=std::collections::BTreeMap::new();
    for entry in files{
        let path=entry["path"].as_str().filter(|s|safe_relative(s)).ok_or_else(||invalid("old preparation path"))?;
        let size=entry["bytes"].as_u64().ok_or_else(||invalid("old preparation size"))?;
        if expected.insert(path.to_owned(),size).is_some(){return Err(invalid("duplicate preparation path"));}
    }
    for entry in fs::read_dir(directory)?{
        let entry=entry?;
        match entry.file_name().to_str(){
            Some("files") if entry.file_type()?.is_dir()=>{},
            Some("manifest.json") if entry.file_type()?.is_file()=>{},
            _=>return Err(invalid("untracked preparation entry")),
        }
    }
    let root=directory.join("files");
    if !fs::symlink_metadata(&root)?.is_dir(){return Err(invalid("old preparation files root"));}
    let mut dirs=vec![root.clone()];let mut bytes=0u64;let mut visited=0usize;
    while let Some(dir)=dirs.pop(){
        for entry in fs::read_dir(dir)?{
            let entry=entry?;visited+=1;
            if visited>200_000{return Err(invalid("old preparation inventory budget"));}
            let kind=entry.file_type()?;
            if kind.is_dir(){dirs.push(entry.path());continue;}
            if !kind.is_file(){return Err(invalid("untracked preparation file type"));}
            let path=entry.path();
            let rel=path.strip_prefix(&root).ok().and_then(Path::to_str).ok_or_else(||invalid("old preparation file name"))?;
            let size=entry.metadata()?.len();
            if expected.remove(rel)!=Some(size){return Err(invalid("untracked or changed preparation file"));}
            bytes=bytes.checked_add(size).ok_or_else(||invalid("old preparation size overflow"))?;
        }
    }
    if !expected.is_empty(){return Err(invalid("missing old preparation files"));}
    bytes.checked_add(fs::metadata(directory.join("manifest.json"))?.len()).ok_or_else(||invalid("old preparation size overflow"))
}
/// The map owner holds the lifetime lock, and the application additionally
/// requires confirmed idle and no active reader before reclamation.
pub(crate) fn maintain(maps:&NetworkGenerations,clear:bool)->io::Result<(usize,u64)>{
    let namespace=maps.indexes().parent().ok_or_else(||invalid("preparation owner root"))?.join("source-preparation-v1");
    match fs::symlink_metadata(&namespace){
        Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok((0,0)),
        Ok(m) if m.is_dir()=>{},Ok(_)=>return Err(invalid("preparation namespace")),Err(e)=>return Err(e),
    }
    let mut old=Vec::new();let mut bytes=0u64;
    for entry in fs::read_dir(namespace)?{
        let entry=entry?;
        let valid=entry.file_name().to_str().is_some_and(|s|s.len()==64&&s.bytes().all(|b|b.is_ascii_digit()||matches!(b,b'a'..=b'f')));
        if !valid||!entry.file_type()?.is_dir(){continue;}
        let root=entry.path();
        let Some(active)=current(&root)? else{continue};
        for generation in fs::read_dir(&root)?{
            let generation=generation?;
            if !generation.file_name().to_str().is_some_and(generation_name)||generation.file_name().to_str()==Some(active.as_str()){continue;}
            if old.len()>=4096{return Err(invalid("old preparation generation budget"));}
            let size=owned_generation(&generation.path())?;
            bytes=bytes.checked_add(size).ok_or_else(||invalid("old preparation size overflow"))?;
            old.push(generation.path());
        }
    }
    if clear{
        for path in &old{
            // The namespace is private, exclusively owned and was checked above.
            fs::remove_dir_all(path)?;
            File::open(path.parent().ok_or_else(||invalid("preparation parent"))?)?.sync_all()?;
        }
    }
    Ok((old.len(),bytes))
}

/// Current preparation generations can refer to an older index than the last
/// metadata browse. Keep those maps until their preparation is superseded.
pub(crate) fn current_indexes(maps:&NetworkGenerations)->io::Result<std::collections::BTreeSet<String>>{
    let namespace=maps.indexes().parent().ok_or_else(||invalid("preparation owner root"))?.join("source-preparation-v1");
    match fs::symlink_metadata(&namespace){
        Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(Default::default()),
        Ok(m) if m.is_dir()=>{},Ok(_)=>return Err(invalid("preparation namespace")),Err(e)=>return Err(e),
    }
    let mut indexes=std::collections::BTreeSet::new();
    for entry in fs::read_dir(namespace)?{
        let entry=entry?;
        let valid=entry.file_name().to_str().is_some_and(|s|s.len()==64&&s.bytes().all(|b|b.is_ascii_digit()||matches!(b,b'a'..=b'f')));
        if !valid||!entry.file_type()?.is_dir(){continue;}
        let root=entry.path();
        let Some(active)=current(&root)? else{continue};
        let manifest:Value=serde_json::from_slice(&read_bounded(&root.join(active).join("manifest.json"),MAX_MANIFEST)?).map_err(io::Error::other)?;
        if manifest["version"]!=1{return Err(invalid("current preparation manifest version"));}
        let index=manifest["index"].as_str().filter(|s|s.len()==64&&s.bytes().all(|b|b.is_ascii_digit()||matches!(b,b'a'..=b'f')))
            .ok_or_else(||invalid("current preparation index identity"))?;
        indexes.insert(index.to_owned());
        if indexes.len()>4096{return Err(invalid("current preparation indexes budget"));}
    }
    Ok(indexes)
}

/// Resolve only the source generation just published by the preparation
/// operation. The application owner retains the map namespace lock for the
/// complete title reader lifetime, so this private directory cannot be
/// reclaimed by another cooperating owner.
pub(crate) fn prepared_assets(maps:&NetworkGenerations,address:SocketAddrV4,parent:&str,
    index:Key,generation:&str)->io::Result<crate::title_read_map::PreparedAssets>{
    let namespace=maps.indexes().parent().ok_or_else(||invalid("preparation owner root"))?.join("source-preparation-v1");
    let source=namespace.join(hex(key(format!("{address}/{parent}").as_bytes())));
    if current(&source)?.as_deref()!=Some(generation){return Err(invalid("source preparation changed"));}
    let directory=source.join(generation);
    let manifest:Value=serde_json::from_slice(&read_bounded(&directory.join("manifest.json"),MAX_MANIFEST)?).map_err(io::Error::other)?;
    if manifest["version"]!=1||manifest["index"].as_str()!=Some(hex(index).as_str()){
        return Err(invalid("source preparation identity changed"));
    }
    let entries=manifest["files"].as_array().ok_or_else(||invalid("source preparation manifest files"))?;
    if entries.len()>100_000{return Err(invalid("source preparation file budget"));}
    let root=directory.join("files").canonicalize()?;
    if root!=directory.join("files")||!fs::symlink_metadata(&root)?.is_dir(){return Err(invalid("source preparation files root"));}
    let mut files=std::collections::BTreeMap::new();
    for entry in entries{
        let path=entry["path"].as_str().filter(|s|safe_relative(s)).ok_or_else(||invalid("source preparation path"))?;
        let size=entry["bytes"].as_u64().ok_or_else(||invalid("source preparation length"))?;
        let full=root.join(path);let meta=fs::symlink_metadata(&full)?;
        if !meta.is_file()||meta.len()!=size||full.canonicalize()?!=full||files.insert(path.to_owned(),size).is_some(){
            return Err(invalid("source preparation file changed"));
        }
    }
    Ok(crate::title_read_map::PreparedAssets{root,files})
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn only_declared_volumes_are_left_at_source(){
        let volumes=std::collections::BTreeSet::from(["ampr_zstd-001.pak".to_owned()]);
        let file=|path:&str|CatalogueFile{path:format!("Game/{path}"),size:1,revision:Some("1".to_owned())};
        assert_eq!(asset_name("Game",&file("ampr_zstd-001.pak"),&volumes),None);
        assert_eq!(asset_name("Game",&file("assets/main.pak"),&volumes),Some("assets/main.pak".to_owned()));
        assert_eq!(asset_name("Game",&file("eboot.bin"),&volumes),Some("eboot.bin".to_owned()));
        assert_eq!(asset_name("Game",&file("Saves/save.bin"),&volumes),None);
        assert_eq!(asset_name("Game",&file("ampr_zstd.index"),&volumes),None);
    }
    #[test]
    fn cleanup_preserves_current_preparation_and_its_index(){
        let root=std::env::temp_dir().join(format!("monkey-preparation-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&root).unwrap();
        let maps=NetworkGenerations::open(&root).unwrap();
        let namespace=maps.indexes().parent().unwrap().join("source-preparation-v1");fs::create_dir(&namespace).unwrap();
        let source=namespace.join("a".repeat(64));fs::create_dir(&source).unwrap();
        for (name,index) in [("generation-1-1","b".repeat(64)),("generation-1-2","c".repeat(64))]{
            let dir=source.join(name);fs::create_dir(&dir).unwrap();fs::create_dir(dir.join("files")).unwrap();
            fs::write(dir.join("files/asset.bin"),b"abc").unwrap();
            fs::write(dir.join("manifest.json"),serde_json::to_vec(&json!({"version":1,"index":index,
                "files":[{"path":"asset.bin","bytes":3}]})).unwrap()).unwrap();
        }
        fs::write(source.join("current"),"generation-1-2").unwrap();
        assert_eq!(current_indexes(&maps).unwrap(),std::collections::BTreeSet::from(["c".repeat(64)]));
        assert_eq!(maintain(&maps,false).unwrap().0,1);
        assert_eq!(maintain(&maps,true).unwrap().0,1);
        assert!(source.join("generation-1-2/files/asset.bin").is_file());
        assert!(!source.join("generation-1-1").exists());
        drop(maps);fs::remove_dir_all(root).unwrap();
    }
}
