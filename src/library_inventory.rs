// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only inventory of ordinary local directories and files.
//! Extension labels are candidates, not format validation or installation eligibility.
//! No platform APIs, archive extraction, package execution or remote operations.
use std::{fs,io,path::{Path,PathBuf}};

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Kind { Directory, ZstdCandidate, Lz4Candidate, PackageCandidate, Other }
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct Item { pub path:PathBuf, pub kind:Kind, pub bytes:Option<u64> }
/// Library presentation classification. Header matches are candidates,
/// not archive validation, payload identity or installation eligibility.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum ContentGroup{Folder,PackedZstd,PackedLz4,Package,Other,Unknown}
impl ContentGroup{
    pub fn supports_copy_modes(self)->bool{
        matches!(self,Self::PackedZstd|Self::PackedLz4)
    }
    /// Present only an existing observed mode. Classification itself does not
    /// establish a verified copy, source availability or runtime readiness.
    pub fn display_mode(self,observed:Option<crate::storage::CopyMode>)->Option<crate::storage::CopyMode>{
        if self.supports_copy_modes(){observed}else{None}
    }
}
impl Item{
    /// Bounded classification during explicit library preparation/refresh.
    /// Package candidates retain their existing handling; their contents are
    /// not opened by this classifier. Folders are not assumed to be titles.
    pub fn detect_group(&self)->ContentGroup{
        use crate::storage::{FileSource,ReadSource};
        let Ok(meta)=fs::symlink_metadata(&self.path)else{return ContentGroup::Unknown;};
        if self.kind==Kind::Directory{
            return if meta.is_dir(){ContentGroup::Folder}else{ContentGroup::Unknown};
        }
        let Some(expected)=self.bytes else{return ContentGroup::Unknown;};
        if !meta.is_file()||meta.len()!=expected{return ContentGroup::Unknown;}
        if self.kind==Kind::PackageCandidate{return ContentGroup::Package;}
        if expected<8{return ContentGroup::Other;}
        let Ok(mut file)=FileSource::open(&self.path)else{return ContentGroup::Unknown;};
        let mut magic=[0u8;8];
        if file.len()!=expected||file.read_exact_at(0,&mut magic).is_err()||
            file.validate_length().is_err(){return ContentGroup::Unknown;}
        match &magic{
            b"AMPRZPK1"=>ContentGroup::PackedZstd,
            b"AMPRPAK4"=>ContentGroup::PackedLz4,
            _=>ContentGroup::Other,
        }
    }
}
#[derive(Debug,Clone,Copy)]
pub struct Limits { pub max_depth:usize, pub max_entries:usize }
#[derive(Debug,Default)]
pub struct Inventory { pub items:Vec<Item>, pub visited:usize, pub skipped_links:usize, pub errors:usize, pub truncated:bool }
/// Aggregate information from an existing snapshot, without filesystem I/O.
#[derive(Debug,Clone,Copy,Default,PartialEq,Eq)]
pub struct Summary{
    pub directories:usize,
    pub files:usize,
    pub file_bytes:u128,
    pub zstd_candidates:usize,
    pub lz4_candidates:usize,
    pub complete:bool,
}
impl Inventory{
    pub fn summary(&self)->Summary{
        let mut s=Summary{complete:!self.truncated&&self.errors==0,..Summary::default()};
        for item in &self.items{
            if let Some(bytes)=item.bytes{
                s.files+=1;
                s.file_bytes+=u128::from(bytes);
            }else if item.kind==Kind::Directory{s.directories+=1;}
            match item.kind{
                Kind::ZstdCandidate=>s.zstd_candidates+=1,
                Kind::Lz4Candidate=>s.lz4_candidates+=1,
                _=>{}
            }
        }
        s
    }
}
fn kind(path:&Path,is_dir:bool)->Kind{
    if is_dir{return Kind::Directory;}
    match path.extension().and_then(|s|s.to_str()).map(str::to_ascii_lowercase).as_deref(){
        Some("zst"|"zstd")=>Kind::ZstdCandidate,
        Some("lz4")=>Kind::Lz4Candidate,
        Some("pkg"|"fpkg")=>Kind::PackageCandidate,
        _=>Kind::Other,
    }
}
/// Enumerate explicitly selected local roots. Entries at depth zero are roots.
/// Symbolic links are skipped. The caller must not modify the tree concurrently.
/// This is an inventory, not a sandbox boundary or proof of file identity.
pub fn scan(roots:&[PathBuf],limits:Limits)->io::Result<Inventory>{
    if roots.is_empty()||roots.len()>64||limits.max_depth>32||
        !(1..=1_000_000).contains(&limits.max_entries){
        return Err(io::Error::new(io::ErrorKind::InvalidInput,"inventory limits"));
    }
    let mut out=Inventory::default();
    let mut stack:Vec<(PathBuf,usize)>=roots.iter().rev().map(|p|(p.clone(),0)).collect();
    while let Some((path,depth))=stack.pop(){
        if out.visited>=limits.max_entries{out.truncated=true;break;}
        out.visited+=1;
        let meta=match fs::symlink_metadata(&path){Ok(m)=>m,Err(_)=>{out.errors+=1;continue}};
        if meta.file_type().is_symlink(){out.skipped_links+=1;continue;}
        if !meta.is_dir()&&!meta.is_file(){continue;}
        out.items.push(Item{kind:kind(&path,meta.is_dir()),bytes:meta.is_file().then_some(meta.len()),path:path.clone()});
        if !meta.is_dir()||depth==limits.max_depth{continue;}
        let iter=match fs::read_dir(&path){Ok(i)=>i,Err(_)=>{out.errors+=1;continue}};
        let remaining=limits.max_entries.saturating_sub(out.visited).saturating_sub(stack.len());
        let mut children=Vec::new();
        // Limit enumeration work as well as result memory.
        for (i,entry) in iter.enumerate(){
            if i>=remaining{out.truncated=true;break;}
            match entry{Ok(e)=>children.push(e.path()),Err(_)=>out.errors+=1}
        }
        children.sort_unstable();
        stack.extend(children.into_iter().rev().map(|p|(p,depth+1)));
    }
    out.items.sort_unstable_by(|a,b|a.path.cmp(&b.path));
    out.items.dedup_by(|a,b|a.path==b.path);
    Ok(out)
}

#[cfg(test)]
mod tests{
    use super::*;
    use std::sync::atomic::{AtomicU64,Ordering};
    static NEXT:AtomicU64=AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp{
        fn new()->Self{
            let p=std::env::temp_dir().join(format!("monkey-inventory-{}-{}-{}",std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
                NEXT.fetch_add(1,Ordering::Relaxed)));
            fs::create_dir(&p).unwrap();Self(p)
        }
    }
    impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
    #[test]fn labels_and_sizes(){
        let t=Temp::new();fs::create_dir(t.0.join("folder")).unwrap();
        for n in ["a.ZST","b.lz4","c.pkg","d.fpkg","e.txt"]{fs::write(t.0.join("folder").join(n),b"ordinary fixture").unwrap();}
        let r=scan(std::slice::from_ref(&t.0),Limits{max_depth:3,max_entries:100}).unwrap();
        assert_eq!(r.items.len(),7);assert_eq!(r.errors,0);assert!(!r.truncated);
        assert_eq!(r.summary(),Summary{directories:2,files:5,file_bytes:80,
            zstd_candidates:1,lz4_candidates:1,complete:true});
        assert_eq!(r.items.iter().filter(|x|x.kind==Kind::PackageCandidate).count(),2);
        assert_eq!(r.items.iter().filter(|x|x.kind==Kind::ZstdCandidate).count(),1);
        assert_eq!(r.items.iter().filter(|x|x.kind==Kind::Lz4Candidate).count(),1);
        assert!(r.items.iter().filter_map(|x|x.bytes).all(|n|n==16));
    }
    #[test]fn content_groups_do_not_change_package_handling(){
        let t=Temp::new();
        for (name,bytes) in [("index-a",b"AMPRZPK1".as_slice()),("index-b",b"AMPRPAK4".as_slice()),
            ("plain.txt",b"ordinary"),("fake.zst",b"not-pack"),("a.pkg",b"AMPRZPK1"),
            ("b.FPKG",b"AMPRPAK4")]{
            fs::write(t.0.join(name),bytes).unwrap();
        }
        let inv=scan(std::slice::from_ref(&t.0),Limits{max_depth:1,max_entries:100}).unwrap();
        let group=|name:&str|inv.items.iter().find(|i|i.path==t.0.join(name)).unwrap().detect_group();
        use ContentGroup::*;
        use crate::storage::CopyMode;
        assert_eq!(group("index-a"),PackedZstd);
        assert_eq!(group("index-b"),PackedLz4);
        assert_eq!(group("fake.zst"),Other);
        assert_eq!(group("plain.txt"),Other);
        assert_eq!(group("a.pkg"),Package);
        assert_eq!(group("b.FPKG"),Package);
        assert_eq!(group(""),Folder);
        for g in [Folder,Package,Other,Unknown]{
            assert_eq!(g.display_mode(Some(CopyMode::Dual)),None);
        }
        for g in [PackedZstd,PackedLz4]{
            assert_eq!(g.display_mode(Some(CopyMode::Dual)),Some(CopyMode::Dual));
            assert_eq!(g.display_mode(None),None);
        }
        fs::remove_file(t.0.join("index-a")).unwrap();
        assert_eq!(group("index-a"),Unknown);
    }
    #[test]fn depth_budget_and_missing(){
        let t=Temp::new();fs::create_dir(t.0.join("sub")).unwrap();
        fs::write(t.0.join("sub/deep"),b"x").unwrap();
        let r=scan(std::slice::from_ref(&t.0),Limits{max_depth:1,max_entries:10}).unwrap();
        assert_eq!(r.items.len(),2);
        let r=scan(std::slice::from_ref(&t.0),Limits{max_depth:5,max_entries:1}).unwrap();
        assert_eq!(r.visited,1);assert!(r.truncated);
        assert!(!r.summary().complete);
        let r=scan(&[t.0.join("missing")],Limits{max_depth:1,max_entries:10}).unwrap();
        assert_eq!(r.errors,1);assert!(r.items.is_empty());
    }
    #[cfg(unix)]
    #[test]fn skip_links(){
        let t=Temp::new();std::os::unix::fs::symlink(&t.0,t.0.join("loop")).unwrap();
        let r=scan(std::slice::from_ref(&t.0),Limits{max_depth:10,max_entries:100}).unwrap();
        assert_eq!(r.items.len(),1);assert_eq!(r.skipped_links,1);
    }
}
