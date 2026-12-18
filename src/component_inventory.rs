// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only inventory of optional user-provided application components.
//! Reports filenames, sizes and content fingerprints of files in private storage.
use crate::storage::{FileSource,ReadSource};
use std::{fs,io,path::{Path,PathBuf}};

pub const MAX_COMPONENTS:usize=32;
pub const MAX_COMPONENT_BYTES:u64=64*1024*1024;
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct Component{
    pub name:String,
    pub path:PathBuf,
    pub bytes:u64,
    pub sha256:[u8;32],
}
fn invalid()->io::Error{io::Error::new(io::ErrorKind::InvalidInput,"invalid component inventory")}
fn valid_name(name:&str)->bool{
    name.len()<=128&&name.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'.'|b'-'|b'_'))&&
        !name.starts_with('.')&&(name.ends_with(".prx")||name.ends_with(".sprx"))
}
/// Explicit scan only, no automatic downloads. The caller owns an immutable
/// private directory during the scan. A fingerprint is not ABI or trust proof.
pub fn inventory(root:&Path)->io::Result<Vec<Component>>{
    if !fs::symlink_metadata(root)?.is_dir(){return Err(invalid());}
    let mut items=Vec::new();
    let mut visited=0usize;
    for entry in fs::read_dir(root)?{
        visited+=1;
        if visited>256{return Err(invalid());}
        let entry=entry?;
        let name=entry.file_name();
        let Some(name)=name.to_str()else{continue;};
        if !valid_name(name){continue;}
        if items.len()>=MAX_COMPONENTS{return Err(invalid());}
        let path=entry.path();
        let metadata=fs::symlink_metadata(&path)?;
        if !metadata.is_file()||!(1..=MAX_COMPONENT_BYTES).contains(&metadata.len()){
            return Err(invalid());
        }
        let mut source=FileSource::open(&path)?;
        if source.len()!=metadata.len(){return Err(invalid());}
        let sha256=source.sha256()?;
        items.push(Component{name:name.to_owned(),path,bytes:metadata.len(),sha256});
    }
    items.sort_by(|a,b|a.name.cmp(&b.name));
    Ok(items)
}
/// Versioned, user-owned component bundle. Files remain opaque and are
/// never loaded by inventory. The owner must keep the private root immutable
/// while inspecting it. A version label is descriptive, not a trust claim.
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct Bundle{
    pub version:String,
    pub components:Vec<Component>,
}
fn valid_version(version:&str)->bool{
    (1..=64).contains(&version.len())&&version.as_bytes()[0].is_ascii_alphanumeric()&&
        version.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'.'|b'-'|b'_'))
}
/// Inspect one explicitly chosen version. No fallback to a different
/// version, no creation, no deletion and no executable loading.
pub fn inspect_bundle(root:&Path,version:&str)->io::Result<Bundle>{
    if !valid_version(version)||!fs::symlink_metadata(root)?.is_dir(){return Err(invalid());}
    let path=root.join(version);
    if !fs::symlink_metadata(&path)?.is_dir(){return Err(invalid());}
    let components=inventory(&path)?;
    if components.is_empty(){return Err(invalid());}
    Ok(Bundle{version:version.to_owned(),components})
}
/// Compare an earlier inventory against the same bundle to detect content changes.
/// The comparison covers file identity and contents, not ABI compatibility.
pub fn recheck_bundle(root:&Path,expected:&Bundle)->io::Result<bool>{
    let current=inspect_bundle(root,&expected.version)?;
    Ok(current==*expected)
}

/// Read-only classification of user-supplied component files by directory
/// and exact basename. Neither the name nor the digest implies ABI support.
pub const COMPONENT_KINDS:[(&str,&str);5]=[
    ("AMPR","libSceAmpr.sprx"),
    ("PlayGo","libScePlayGo.sprx"),
    ("AppContent","libSceAppContent.sprx"),
    ("GameUpdate","libSceGameUpdate.sprx"),
    ("EntitlementAccess","libSceNpEntitlementAccess.sprx"),
];
pub fn inspect_kind(root:&Path,kind:&str,version:&str)->io::Result<Bundle>{
    let (_,expected)=COMPONENT_KINDS.iter().find(|(k,_)|*k==kind).ok_or_else(invalid)?;
    if !fs::symlink_metadata(root)?.is_dir(){return Err(invalid());}
    let bundle=inspect_bundle(&root.join(kind),version)?;
    if bundle.components.len()!=1||bundle.components[0].name!=*expected{return Err(invalid());}
    Ok(bundle)
}

#[cfg(test)]
mod tests{
    use super::*;
    use std::sync::atomic::{AtomicU64,Ordering};
    static NEXT:AtomicU64=AtomicU64::new(0);
    #[test]fn typed_inventory_rejects_mixed_and_misnamed_files(){
        let root=std::env::temp_dir().join(format!("monkey-component-kind-{}-{}",
            std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
        fs::create_dir(&root).unwrap();
        for (kind,name) in COMPONENT_KINDS{
            let version=root.join(kind).join("custom");
            fs::create_dir_all(&version).unwrap();
            fs::write(version.join(name),b"opaque test fixture").unwrap();
            assert_eq!(inspect_kind(&root,kind,"custom").unwrap().components[0].name,name);
        }
        let dir=root.join("AMPR/custom");
        fs::write(dir.join("unexpected.sprx"),b"unrelated").unwrap();
        assert!(inspect_kind(&root,"AMPR","custom").is_err());
        assert!(inspect_kind(&root,"../AMPR","custom").is_err());
        assert!(inspect_kind(&root,"AMPR","../custom").is_err());
        assert_eq!(fs::read(dir.join("unexpected.sprx")).unwrap(),b"unrelated");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]fn versioned_bundles_are_independent_and_read_only(){
        let root=std::env::temp_dir().join(format!("monkey-component-bundle-{}-{}",
            std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
        fs::create_dir(&root).unwrap();
        for (version,bytes) in [("0.5.1",b"old".as_slice()),("0.5.3",b"new".as_slice())]{
            let dir=root.join(version);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("component.sprx"),bytes).unwrap();
        }
        let old=inspect_bundle(&root,"0.5.1").unwrap();
        let new=inspect_bundle(&root,"0.5.3").unwrap();
        assert_ne!(old.components[0].sha256,new.components[0].sha256);
        assert!(recheck_bundle(&root,&old).unwrap());
        for version in ["","..","../0.5.1","0.5.1/other","missing"]{
            assert!(inspect_bundle(&root,version).is_err());
        }
        fs::write(root.join("0.5.3/component.sprx"),b"changed").unwrap();
        assert!(!recheck_bundle(&root,&new).unwrap());
        assert!(recheck_bundle(&root,&old).unwrap());
        assert_eq!(fs::read(root.join("0.5.1/component.sprx")).unwrap(),b"old");
        #[cfg(unix)]{
            std::os::unix::fs::symlink(root.join("0.5.1"),root.join("alias")).unwrap();
            assert!(inspect_bundle(&root,"alias").is_err());
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]fn optional_components_are_fingerprinted_without_mutation(){
        let root=std::env::temp_dir().join(format!("monkey-component-inventory-{}-{}",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("component-0.5.3.sprx"),b"opaque test bytes").unwrap();
        fs::write(root.join("component-0.5.1.prx"),b"other opaque bytes").unwrap();
        fs::write(root.join("README.txt"),b"not a component").unwrap();
        let list=inventory(&root).unwrap();
        assert_eq!(list.len(),2);
        assert_eq!(list[0].name,"component-0.5.1.prx");
        assert_eq!(list[1].sha256,crate::disk_cache::key(b"opaque test bytes"));
        assert_eq!(fs::read(&list[1].path).unwrap(),b"opaque test bytes");
        fs::write(root.join("component-0.5.3.sprx"),b"changed test bytes").unwrap();
        assert_ne!(inventory(&root).unwrap()[1].sha256,list[1].sha256);
        fs::create_dir(root.join("invalid.sprx")).unwrap();
        assert!(inventory(&root).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
