// SPDX-License-Identifier: GPL-3.0-or-later
//! Host library snapshots and selection state. No mounting or execution.
use crate::{library_inventory::{self,Inventory,Item,Limits},format_probe::{self,Header},decoder::{Decoder,Limits as DecodeLimits},
    mounted_file::MountedFile,read_session::Session,source_catalog::{SourceCatalog,SourceKind}};
use std::{io,path::{Path,PathBuf}};

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum SelectionState { None, Present, Unknown, Missing }
/// A packed archive candidate in the application's ordinary-data catalogue.
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct PackedArchive {
    pub index:PathBuf,
    pub format:crate::offline_archive::Format,
}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct PackageCandidate {
    pub path:PathBuf,
    pub bytes:u64,
    pub metadata:Option<crate::package_metadata::PackageMetadata>,
}
/// Result of comparing package headers, independent of payload validation.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum PackageState{HeaderMatched,Unreadable,Changed,Missing}
impl PackageState{
    pub fn label(self)->&'static str{
        match self{Self::HeaderMatched=>"header-matched",Self::Unreadable=>"unreadable",
            Self::Changed=>"changed",Self::Missing=>"missing"}
    }
}
impl PackageCandidate{
    /// Recheck the selected snapshot entry without rescanning or hashing its
    /// entire payload. In particular an unreadable candidate whose length
    /// changes is not reported as the same unreadable candidate.
    pub fn recheck(&self)->PackageState{
        use crate::storage::{FileSource,ReadSource};
        let m=match std::fs::symlink_metadata(&self.path){
            Ok(m)=>m,
            Err(e) if e.kind()==io::ErrorKind::NotFound=>return PackageState::Missing,
            Err(_)=>return PackageState::Unreadable,
        };
        if !m.is_file()||m.len()!=self.bytes{return PackageState::Changed;}
        let mut source=match FileSource::open(&self.path){
            Ok(source)=>source,
            Err(e) if e.kind()==io::ErrorKind::NotFound=>return PackageState::Missing,
            Err(_)=>return PackageState::Unreadable,
        };
        if source.len()!=self.bytes{return PackageState::Changed;}
        let observed=crate::package_metadata::inspect_source(&mut source);
        if source.validate_length().is_err(){return PackageState::Changed;}
        match (self.metadata.as_ref(),observed){
            (Some(expected),Ok(actual)) if *expected==actual=>PackageState::HeaderMatched,
            (None,Err(_))=>PackageState::Unreadable,
            _=>PackageState::Changed,
        }
    }
}
pub struct Library {
    roots:Vec<PathBuf>,
    limits:Limits,
    snapshot:Inventory,
    summary:library_inventory::Summary,
    generation:u64,
    selected:Option<PathBuf>,
}
impl Library{
    pub fn open(roots:Vec<PathBuf>,limits:Limits)->io::Result<Self>{
        let snapshot=library_inventory::scan(&roots,limits)?;
        let summary=snapshot.summary();
        Ok(Self{roots,limits,snapshot,summary,generation:1,selected:None})
    }
    pub fn snapshot(&self)->&Inventory{&self.snapshot}
    /// Persist the complete current host inventory for paged offline inspection.
    pub fn save_disk_inventory(&self,dest:&Path)->io::Result<()>{
        if !self.summary.complete{return Err(io::Error::new(io::ErrorKind::InvalidData,"incomplete inventory"));}
        crate::disk_inventory::DiskInventory::save(&self.snapshot.items,dest)
    }
    /// Classify the existing bounded snapshot during an explicit refresh step,
    /// not in a UI status poll. Each result references its unchanged item.
    /// Unknown denotes missing/changed/unreadable data.
    pub fn classified_items(&self)->impl Iterator<Item=(&Item,library_inventory::ContentGroup)>{
        self.snapshot.items.iter().map(|item|(item,item.detect_group()))
    }
    /// Classify archive indices once during an explicit catalogue refresh.
    /// Volume files, standalone compressed frames and package candidates are
    /// not separate packed-archive library entries. A header match is not a
    /// successful archive preparation.
    pub fn packed_archives(&self,max:usize)->io::Result<Vec<PackedArchive>>{
        use crate::{library_inventory::ContentGroup,offline_archive::Format};
        if !(1..=4096).contains(&max){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"archive catalogue budget"));
        }
        if !self.summary.complete{
            return Err(io::Error::new(io::ErrorKind::InvalidData,"incomplete inventory"));
        }
        let mut entries=Vec::new();
        for (item,group) in self.classified_items(){
            let format=match group{
                ContentGroup::PackedZstd=>Format::Zstd,
                ContentGroup::PackedLz4=>Format::Lz4,
                _=>continue,
            };
            if entries.len()==max{
                return Err(io::Error::new(io::ErrorKind::InvalidData,"archive catalogue limit exceeded"));
            }
            entries.push(PackedArchive{index:item.path.clone(),format});
        }
        Ok(entries)
    }
    /// Package candidates share the current library snapshot. Invalid or
    /// unreadable headers remain visible with no metadata.
    pub fn packages(&self,max:usize)->io::Result<Vec<PackageCandidate>>{
        if !(1..=4096).contains(&max)||!self.summary.complete{
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"package catalogue bounds"));
        }
        let mut entries=Vec::new();
        for item in &self.snapshot.items{
            if item.kind!=library_inventory::Kind::PackageCandidate{continue;}
            if entries.len()==max{return Err(io::Error::other("package catalogue limit"));}
            let bytes=item.bytes.ok_or_else(||io::Error::other("package size missing"))?;
            let metadata=crate::package_metadata::inspect(&item.path).ok().filter(|m|m.bytes==bytes);
            entries.push(PackageCandidate{path:item.path.clone(),bytes,metadata});
        }
        Ok(entries)
    }
    /// Validate the operator's selected package against the same catalogue
    /// generation that supplied it. No OS call or source write occurs.
    /// The runtime rechecks the header before submission.
    /// Both checks are limited to header consistency.
    pub fn validate_package_selection(&self,generation:u64,candidate:&PackageCandidate)->io::Result<()>{
        if generation!=self.generation||!self.summary.complete||
            self.selected()!=Some(candidate.path.as_path()){
            return Err(io::Error::other("stale or incomplete package selection"));
        }
        let item=self.item(&candidate.path).ok_or_else(||io::Error::other("package no longer in library"))?;
        if item.kind!=library_inventory::Kind::PackageCandidate||item.bytes!=Some(candidate.bytes)||
            !candidate.path.is_absolute()||candidate.metadata.as_ref().is_none_or(|m|m.bytes!=candidate.bytes||
                !m.title_id.as_deref().is_some_and(crate::title_profiles::valid_id)){
            return Err(io::Error::other("invalid selected package"));
        }
        Ok(())
    }
    /// RC8-style folder candidates from the existing snapshot. Only the
    /// presence of regular metadata and entry files is inspected.
    pub fn title_folders(&self,max:usize)->io::Result<Vec<PathBuf>>{
        if !(1..=4096).contains(&max)||!self.summary.complete{
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"folder catalogue bounds"));
        }
        let mut entries=Vec::new();
        for item in &self.snapshot.items{
            if item.bytes.is_none()||!item.path.ends_with("sce_sys/param.json"){continue;}
            let Some(root)=item.path.parent().and_then(Path::parent)else{continue;};
            if !self.item(root).is_some_and(|p|p.kind==library_inventory::Kind::Directory){continue;}
            if !["eboot.bin","eboot2.bin"].iter().any(|name|self.item(&root.join(name)).is_some_and(|p|p.bytes.is_some())){continue;}
            if entries.len()==max{return Err(io::Error::other("folder catalogue limit"));}
            entries.push(root.to_path_buf());
        }
        Ok(entries)
    }
    pub fn generation(&self)->u64{self.generation}
    /// Cached aggregate; never scans files or recomputes the inventory.
    pub fn summary(&self)->library_inventory::Summary{self.summary}
    /// Bounded page of the sorted snapshot. Reject stale generations.
    pub fn page(&self,generation:u64,offset:usize,limit:usize)->io::Result<&[Item]>{
        if generation!=self.generation{
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"stale inventory generation"));
        }
        if !(1..=1024).contains(&limit)||offset>self.snapshot.items.len(){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"inventory page bounds"));
        }
        let end=offset.saturating_add(limit).min(self.snapshot.items.len());
        Ok(&self.snapshot.items[offset..end])
    }
    pub fn item(&self,path:&Path)->Option<&Item>{
        self.snapshot.items.binary_search_by(|i|i.path.as_path().cmp(path)).ok()
            .map(|i|&self.snapshot.items[i])
    }
    pub fn select(&mut self,path:&Path)->io::Result<()>{
        if self.item(path).is_none(){
            return Err(io::Error::new(io::ErrorKind::NotFound,"library candidate"));
        }
        self.selected=Some(path.to_path_buf());Ok(())
    }
    /// Explicit header inspection of a selected regular file. Extension-based
    /// inventory labels are not format validation. No extraction or execution.
    pub fn inspect_selected(&self)->io::Result<Header>{
        let path=self.selected().ok_or_else(||io::Error::new(io::ErrorKind::NotFound,"no selected file"))?;
        let item=self.item(path).ok_or_else(||io::Error::new(io::ErrorKind::NotFound,"selection not in snapshot"))?;
        let expected=item.bytes.ok_or_else(||io::Error::new(io::ErrorKind::InvalidInput,"not a file"))?;
        let m=std::fs::symlink_metadata(path)?;
        if !m.is_file()||m.len()!=expected{
            return Err(io::Error::new(io::ErrorKind::InvalidData,"file changed; refresh inventory"));
        }
        format_probe::inspect(path)
    }
    /// Read and validate a selected ordinary compressed file on the host.
    /// No persistent cache for local input, no extraction or source mutation.
    /// Both packed and decoded sizes are capped at 16 MiB.
    pub fn decode_selected(&self,decoded_len:usize)->io::Result<Vec<u8>>{
        const MAX:usize=16*1024*1024;
        if decoded_len>MAX{return Err(io::Error::new(io::ErrorKind::InvalidInput,"decoded size limit"));}
        let header=self.inspect_selected()?;
        if header==Header::Unknown{return Err(io::Error::new(io::ErrorKind::InvalidData,"unknown frame header"));}
        let path=self.selected().ok_or_else(||io::Error::new(io::ErrorKind::NotFound,"no selection"))?;
        let n=self.item(path).and_then(|i|i.bytes).and_then(|n|usize::try_from(n).ok())
            .filter(|n|*n>0&&*n<=MAX).ok_or_else(||io::Error::new(io::ErrorKind::InvalidInput,"packed size limit"))?;
        let mut sources=SourceCatalog::new(1);
        sources.register("selected".into(),SourceKind::Local,MountedFile::open(path)?)?;
        if sources.describe("selected")!=Some((SourceKind::Local,n as u64)){
            return Err(io::Error::new(io::ErrorKind::InvalidData,"file size changed"));
        }
        let mut session=Session::new(sources,MAX)?;
        session.select("selected")?;
        let bytes=session.read(0,n)?;
        let mut decoder=Decoder::new(DecodeLimits{max_input:MAX,max_output:MAX})?;
        if format_probe::identify(&bytes)!=header{
            return Err(io::Error::new(io::ErrorKind::InvalidData,"frame header changed; refresh inventory"));
        }
        Ok(decoder.decode_standard_owned(&bytes,decoded_len)?)
    }
    /// Explicit bounded-memory fingerprint of a selected ordinary file.
    /// Applicable to any opaque file, including package candidates; this
    /// does not validate their format, authenticity, licensing or contents.
    pub fn fingerprint_selected(&self)->io::Result<crate::disk_cache::Key>{
        use crate::storage::{FileSource,ReadSource};
        let path=self.selected().ok_or_else(||io::Error::new(io::ErrorKind::NotFound,"no selected file"))?;
        let expected=self.item(path).and_then(|i|i.bytes)
            .ok_or_else(||io::Error::new(io::ErrorKind::InvalidInput,"not a selected regular file"))?;
        let meta=std::fs::symlink_metadata(path)?;
        if !meta.is_file()||meta.len()!=expected{
            return Err(io::Error::new(io::ErrorKind::InvalidData,"file changed; refresh inventory"));
        }
        let mut source=FileSource::open(path)?;
        if source.len()!=expected{return Err(io::Error::new(io::ErrorKind::InvalidData,"file size changed"));}
        source.sha256()
    }
    pub fn clear_selection(&mut self){self.selected=None;}
    pub fn selected(&self)->Option<&Path>{self.selected.as_deref()}
    pub fn selection_state(&self)->SelectionState{
        match self.selected(){
            None=>SelectionState::None,
            Some(p) if self.item(p).is_some()=>SelectionState::Present,
            Some(p) if self.snapshot.truncated||self.snapshot.errors>0||!self.within_depth(p)=>SelectionState::Unknown,
            Some(_)=>SelectionState::Missing,
        }
    }
    fn within_depth(&self,path:&Path)->bool{
        self.roots.iter().any(|root|path.strip_prefix(root).ok()
            .is_some_and(|relative|relative.components().count()<=self.limits.max_depth))
    }
    /// Explicit refresh only. Selection is preserved even if the source is
    /// absent or the new inventory is incomplete. Never changes source data.
    pub fn refresh(&mut self)->io::Result<SelectionState>{
        let next=library_inventory::scan(&self.roots,self.limits)?;
        self.summary=next.summary();
        self.snapshot=next;self.generation=self.generation.saturating_add(1);
        Ok(self.selection_state())
    }
    pub fn set_limits(&mut self,limits:Limits)->io::Result<SelectionState>{
        let next=library_inventory::scan(&self.roots,limits)?;
        self.summary=next.summary();
        self.limits=limits;self.snapshot=next;self.generation=self.generation.saturating_add(1);
        Ok(self.selection_state())
    }
}
#[cfg(test)]
mod tests{
    #[test]
    fn package_recheck_distinguishes_unreadable_changed_and_missing(){
        let dir=std::env::temp_dir().join(format!("package-recheck-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&dir).unwrap();
        let path=dir.join("sample.fpkg");
        std::fs::write(&path,b"unknown").unwrap();
        let library=Library::open(vec![dir.clone()],Limits{max_depth:1,max_entries:8}).unwrap();
        let entries=library.packages(8).unwrap();
        let candidate=&entries[0];
        assert_eq!(candidate.recheck(),PackageState::Unreadable);
        std::fs::write(&path,b"new length").unwrap();
        assert_eq!(candidate.recheck(),PackageState::Changed);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(candidate.recheck(),PackageState::Missing);
        std::fs::create_dir(&path).unwrap();
        assert_eq!(candidate.recheck(),PackageState::Changed);
        std::fs::remove_dir(&path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    use super::*;
    use std::{fs,sync::atomic::{AtomicU64,Ordering}};
    static NEXT:AtomicU64=AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp{
        fn new()->Self{
            let p=std::env::temp_dir().join(format!("monkey-library-{}-{}-{}",std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
                NEXT.fetch_add(1,Ordering::Relaxed)));
            fs::create_dir(&p).unwrap();Self(p)
        }
    }
    impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
    #[test]fn opaque_file_fingerprint_checks_snapshot_and_preserves_input(){
        let t=Temp::new();let p=t.0.join("sample.bin");
        let data=vec![17;1024*1024+31];fs::write(&p,&data).unwrap();
        let mut l=Library::open(vec![t.0.clone()],Limits{max_depth:3,max_entries:10}).unwrap();
        assert!(l.fingerprint_selected().is_err());
        l.select(&p).unwrap();
        assert_eq!(l.fingerprint_selected().unwrap(),crate::disk_cache::key(&data));
        assert_eq!(fs::read(&p).unwrap(),data);
        fs::write(&p,b"changed").unwrap();
        assert!(l.fingerprint_selected().is_err());
        l.refresh().unwrap();
        assert_eq!(l.fingerprint_selected().unwrap(),crate::disk_cache::key(b"changed"));
    }
    #[test]fn stable_selection_and_refresh(){
        let t=Temp::new();let p=t.0.join("data.zst");fs::write(&p,b"fixture").unwrap();
        let mut l=Library::open(vec![t.0.clone()],Limits{max_depth:3,max_entries:100}).unwrap();
        assert_eq!(l.selection_state(),SelectionState::None);l.select(&p).unwrap();
        assert_eq!(l.selection_state(),SelectionState::Present);
        fs::remove_file(&p).unwrap();
        // Observation is a cached snapshot until explicit refresh.
        assert_eq!(l.selection_state(),SelectionState::Present);
        assert_eq!(l.refresh().unwrap(),SelectionState::Missing);
        assert_eq!(l.selected(),Some(p.as_path()));
        fs::write(&p,b"new fixture").unwrap();
        assert_eq!(l.refresh().unwrap(),SelectionState::Present);
        assert_eq!(l.generation(),3);assert_eq!(l.item(&p).unwrap().bytes,Some(11));
    }
    #[test]fn snapshot_pages_and_cached_summary(){
        let t=Temp::new();
        fs::write(t.0.join("a"),b"abc").unwrap();
        fs::write(t.0.join("b"),b"xy").unwrap();
        let mut l=Library::open(vec![t.0.clone()],Limits{max_depth:2,max_entries:10}).unwrap();
        let generation=l.generation();
        assert_eq!(l.summary().files,2);
        assert_eq!(l.summary().file_bytes,5);
        assert_eq!(l.page(generation,0,2).unwrap().len(),2);
        assert_eq!(l.page(generation,2,2).unwrap().len(),1);
        assert!(l.page(generation,3,2).unwrap().is_empty());
        assert!(l.page(generation,4,2).is_err());
        assert!(l.page(generation,0,0).is_err());
        fs::write(t.0.join("c"),b"1").unwrap();
        assert_eq!(l.summary().files,2);
        l.refresh().unwrap();
        assert_eq!(l.summary().files,3);
        assert_eq!(l.summary().file_bytes,6);
        assert!(l.page(generation,0,2).is_err());
    }
    #[test]fn selected_archive_end_to_end(){
        use std::io::Write;
        let t=Temp::new();let raw=b"ordinary archive fixture";
        let a=t.0.join("sample.zst");let b=t.0.join("sample.lz4");
        fs::write(&a,zstd::bulk::compress(raw,3).unwrap()).unwrap();
        let mut encoder=lz4_flex::frame::FrameEncoder::new(Vec::new());
        encoder.write_all(raw).unwrap();fs::write(&b,encoder.finish().unwrap()).unwrap();
        let mut l=Library::open(vec![t.0.clone()],Limits{max_depth:2,max_entries:10}).unwrap();
        for p in [&a,&b]{
            l.select(p).unwrap();assert_eq!(l.decode_selected(raw.len()).unwrap(),raw);
            assert!(l.decode_selected(raw.len()+1).is_err());
            assert!(l.decode_selected(16*1024*1024+1).is_err());
        }
    }
    #[test]fn explicit_format_check(){
        let t=Temp::new();let p=t.0.join("data.zst");
        fs::write(&p,b"fake").unwrap();
        let mut l=Library::open(vec![t.0.clone()],Limits{max_depth:2,max_entries:10}).unwrap();
        l.select(&p).unwrap();assert_eq!(l.inspect_selected().unwrap(),Header::Unknown);
        fs::write(&p,[0x28,0xb5,0x2f,0xfd,0]).unwrap();
        assert!(l.inspect_selected().is_err());l.refresh().unwrap();
        assert_eq!(l.inspect_selected().unwrap(),Header::ZstdFrame);
        l.select(&t.0).unwrap();assert!(l.inspect_selected().is_err());
    }
    #[test]fn incomplete_is_not_missing(){
        let t=Temp::new();let p=t.0.join("data");fs::write(&p,b"x").unwrap();
        let mut l=Library::open(vec![t.0.clone()],Limits{max_depth:2,max_entries:10}).unwrap();
        l.select(&p).unwrap();
        assert_eq!(l.set_limits(Limits{max_depth:2,max_entries:1}).unwrap(),SelectionState::Unknown);
        assert!(l.set_limits(Limits{max_depth:2,max_entries:0}).is_err());
        assert_eq!(l.selection_state(),SelectionState::Unknown);
        assert_eq!(l.generation(),2);
        assert_eq!(l.set_limits(Limits{max_depth:0,max_entries:10}).unwrap(),SelectionState::Unknown);
        assert_eq!(l.set_limits(Limits{max_depth:2,max_entries:10}).unwrap(),SelectionState::Present);
        l.clear_selection();assert_eq!(l.selection_state(),SelectionState::None);
    }
}
