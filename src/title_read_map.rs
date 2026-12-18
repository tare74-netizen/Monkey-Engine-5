// SPDX-License-Identifier: GPL-3.0-or-later
//! One private verified read map per immutable archive identity. The existing
//! physical index remains authoritative; this map records the existing
//! engine's prepared requests/digests, never a second source selection.
use crate::{controller::Error,disk_cache::Key,multivolume_manifest::MultiVolumeManifest,
    offline_archive::{ArchiveMember,PhysicalMemberLayout},path_index::{FileEntry,PathIndex},
    settings::Settings,storage::{FileSource,ReadSource}};
use std::{collections::BTreeMap,fs::{self,File},io,path::{Path,PathBuf}};

pub(crate) struct PreparedAssets{
    pub root:PathBuf,
    pub files:BTreeMap<String,u64>,
}
#[derive(Clone)]
pub(crate) enum MountedEntry{Packed(u64),Loose(String)}
pub(crate) struct MountedTitle{
    pub map:MultiVolumeManifest,
    pub map_reused:bool,
    paths:PathIndex,
    entries:Vec<MountedEntry>,
    assets:PreparedAssets,
}
pub(crate) fn matches_layout(map:&MultiVolumeManifest,layout:&PhysicalMemberLayout)->bool{
    if map.logical_length!=layout.logical_bytes||map.volumes.len()!=layout.volumes.len()||map.blocks.len()!=layout.blocks.len(){return false;}
    if !layout.volumes.iter().all(|v|map.volumes.iter().any(|m|m.id==v.id&&m.length==v.bytes)){return false;}
    map.blocks.iter().zip(&layout.blocks).all(|(m,b)|{
        let r=&m.request;
        m.volume==b.volume&&r.offset==b.block.offset&&r.packed_len==b.block.packed_len&&
            r.decoded_len==b.block.decoded_len&&r.codec==b.block.codec
    })
}
fn invalid()->io::Error{io::Error::other("invalid private title read map")}
fn name(index:Key)->String{
    use std::fmt::Write as _;
    let mut name=String::with_capacity(64);
    for b in index{write!(&mut name,"{b:02x}").expect("write string");}name
}
fn directory(root:&Path)->io::Result<()>{
    match fs::create_dir(root){Ok(())=>{},Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>{},Err(e)=>return Err(e)}
    if !fs::symlink_metadata(root)?.is_dir(){return Err(invalid());}Ok(())
}
pub(crate) struct ReadMapStore{path:PathBuf,_owner:File}
impl ReadMapStore{
    pub(crate) fn open(root:&Path,index:Key)->io::Result<Self>{
        directory(root)?;
        let owner=File::open(root)?;owner.try_lock().map_err(io::Error::from)?;
        Ok(Self{path:root.join(name(index)),_owner:owner})
    }
    pub(crate) fn load(&self,settings:Settings,budget:usize)->Result<Option<MultiVolumeManifest>,Error>{
        match fs::symlink_metadata(&self.path){
            Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(None),
            Ok(m) if m.is_dir()=>{},Ok(_)=>return Err(Error::Integrity),Err(e)=>return Err(e.into()),
        }
        let map_meta=fs::symlink_metadata(self.path.join("map.bin"))?;
        if !map_meta.is_file()||map_meta.len().saturating_add(32)>settings.disk_bytes{return Err(Error::Budget);}
        let digest_path=self.path.join("map.sha256");
        let meta=fs::symlink_metadata(&digest_path)?;
        if !meta.is_file()||meta.len()!=32{return Err(Error::Integrity);}
        let digest:Key=fs::read(digest_path)?.try_into().map_err(|_|Error::Integrity)?;
        Ok(Some(MultiVolumeManifest::load(&self.path.join("map.bin"),digest,settings,budget)?))
    }
    pub(crate) fn publish(&self,map:&MultiVolumeManifest,settings:Settings,budget:usize)->io::Result<()>{
        let bytes=64u64+44*map.volumes.len() as u64+93*map.blocks.len() as u64;
        if bytes>settings.disk_bytes{return Err(io::Error::other("title read map disk limit"));}
        crate::atomic_storage::publish_dir(&self.path,&["map.bin","map.sha256"],|pending|{
            let digest=map.create(&pending.join("map.bin"),settings,budget).map_err(io::Error::other)?;
            use std::io::Write;
            let mut file=fs::OpenOptions::new().create_new(true).write(true).open(pending.join("map.sha256"))?;
            file.write_all(&digest)?;file.sync_all()
        })
    }
}
impl MountedTitle{
    pub(crate) fn new(map:MultiVolumeManifest,members:impl Iterator<Item=ArchiveMember>,assets:PreparedAssets,map_reused:bool)->io::Result<Self>{
        let mut paths=PathIndex::new(1_000_000);
        let mut entries=Vec::new();
        let mut insert=|path:&str,length:u64,entry:MountedEntry|->io::Result<()>{
            paths.insert(path,FileEntry{id:entries.len(),length}).map_err(|e|io::Error::other(format!("title file namespace: {e:?}")))?;
            entries.push(entry);Ok(())
        };
        let mut used=std::collections::BTreeSet::new();
        for member in members{
            if member.packed{
                if assets.files.contains_key(&member.name){return Err(io::Error::other("packed and loose title path conflict"));}
                insert(&member.name,member.length,MountedEntry::Packed(member.ordinal))?;
            }else{
                if assets.files.get(&member.name)!=Some(&member.length){return Err(io::Error::other("loose title file missing or changed"));}
                insert(&member.name,member.length,MountedEntry::Loose(member.name.clone()))?;
                used.insert(member.name);
            }
        }
        for (path,length) in &assets.files{
            if !used.contains(path){insert(path,*length,MountedEntry::Loose(path.clone()))?;}
        }
        Ok(Self{map,paths,entries,assets,map_reused})
    }
    pub(crate) fn file(&self,path:&str)->Option<(u64,MountedEntry)>{
        let entry=self.paths.file(path)?;
        Some((entry.length,self.entries.get(entry.id)?.clone()))
    }
    pub(crate) fn files(&self)->usize{self.paths.counts().0}
    pub(crate) fn stat(&self,path:&str)->Option<crate::title_mount::Node>{
        if let Some(file)=self.paths.file(path){
            Some(crate::title_mount::Node::File{length:file.length})
        }else if self.paths.children(path).is_some(){
            Some(crate::title_mount::Node::Directory)
        }else{None}
    }
    pub(crate) fn directory_page(&self,path:&str,after:Option<&str>,limit:usize)
        ->io::Result<Vec<crate::title_mount::DirectoryEntry>>{
        let children=self.paths.children(path).ok_or_else(||io::Error::new(io::ErrorKind::NotFound,"title directory not found"))?;
        if !(1..=crate::title_mount::MAX_DIRECTORY_PAGE).contains(&limit)||
            after.is_some_and(|s|s.is_empty()||s.len()>=1024||s.contains(['/', '\\', '\0'])||s=="."||s==".."){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"title directory page"));
        }
        let mut result=Vec::new();
        for name in children.filter(|name|after.is_none_or(|a|*name>a)).take(limit){
            let full=if path.is_empty(){name.to_owned()}else{format!("{path}/{name}")};
            let node=self.stat(&full).ok_or_else(invalid)?;
            result.push(crate::title_mount::DirectoryEntry{name:name.to_owned(),node});
        }
        Ok(result)
    }
    pub(crate) fn read_loose(&self,path:&str,offset:u64,length:usize)->io::Result<Vec<u8>>{
        let expected=*self.assets.files.get(path).ok_or_else(invalid)?;
        let full=self.assets.root.join(path);
        if full.canonicalize()?!=full||!fs::symlink_metadata(&full)?.is_file(){return Err(invalid());}
        let mut file=FileSource::open(&full)?;
        if file.len()!=expected{return Err(invalid());}
        let bytes=crate::storage::read_bounded(&mut file,offset,length,crate::application_data::MAX_READ)?;
        file.validate_length()?;Ok(bytes)
    }
}

/// Local ordinary loose data is read from the selected, canonical owner
/// directory. Only the declared physical volumes are excluded, not arbitrary
/// files whose names happen to end with .pak.
pub(crate) fn local_assets(index:&Path,layout:&crate::title_layout::TitleLayout)->io::Result<PreparedAssets>{
    let root=index.canonicalize()?.parent().ok_or_else(invalid)?.to_path_buf();
    let volumes=layout.volume_paths().map(Path::to_path_buf).collect::<std::collections::BTreeSet<_>>();
    let mut files=BTreeMap::new();let mut directories=vec![root.clone()];let mut visited=0usize;
    while let Some(dir)=directories.pop(){
        for entry in fs::read_dir(dir)?{
            let entry=entry?;visited+=1;
            if visited>100_000{return Err(io::Error::other("local title file budget"));}
            let path=entry.path();
            let relative=path.strip_prefix(&root).map_err(io::Error::other)?;
            let name=relative.to_str().ok_or_else(invalid)?;
            let leaf=entry.file_name();let leaf=leaf.to_str().ok_or_else(invalid)?.to_ascii_lowercase();
            if leaf.starts_with('.')||matches!(leaf.as_str(),"saves"|"save-backups"|"savedata"|"libsceampr.sprx")
                ||volumes.contains(relative){continue;}
            if matches!(leaf.as_str(),"ampr_zstd.index"|"ampr_assets.index"){
                if relative.components().count()!=1{return Err(io::Error::other("nested title source; select separate title root"));}
                continue;
            }
            let kind=entry.file_type()?;
            if kind.is_symlink()||(!kind.is_dir()&&!kind.is_file())||path.canonicalize()?!=path{
                return Err(io::Error::other("local title contains an unsupported file type or link"));
            }
            if kind.is_dir(){directories.push(path);continue;}
            files.insert(name.to_owned(),entry.metadata()?.len());
        }
    }
    if files.get("eboot.bin").copied().unwrap_or(0)==0||files.get("sce_sys/param.json").copied().unwrap_or(0)==0{
        return Err(io::Error::other("nonempty title boot file and identity metadata required"));
    }
    Ok(PreparedAssets{root,files})
}

// Source identities are independent of the content-addressed map. Offline
// owners stay registered until replaced or explicitly retired.
type Bindings=(BTreeMap<String,String>,BTreeMap<String,Key>);
const MAX_BINDINGS:u64=4*1024*1024;
fn registry(root:&Path)->io::Result<Bindings>{
    let path=root.join("bindings-v1");
    match fs::symlink_metadata(&path){
        Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(Default::default()),
        Ok(m) if m.is_file()&&m.len()<=MAX_BINDINGS=>{},
        _=>return Err(invalid()),
    }
    let bytes=fs::read(path)?;
    if bytes.len()<32||crate::disk_cache::key(&bytes[32..]).as_slice()!=&bytes[..32]{return Err(invalid());}
    let data:Bindings=serde_json::from_slice(&bytes[32..]).map_err(io::Error::other)?;
    if data.1.keys().any(|id|id.len()!=64||!id.bytes().all(|b|b.is_ascii_hexdigit()&&!b.is_ascii_uppercase()))||
        data.0.values().any(|id|!data.1.contains_key(id)){return Err(invalid());}
    Ok(data)
}
fn save_registry(root:&Path,data:&Bindings)->io::Result<()>{
    use std::io::Write;
    let bytes=serde_json::to_vec(data).map_err(io::Error::other)?;
    if bytes.len() as u64+32>MAX_BINDINGS{return Err(invalid());}
    let tmp=root.join(".bindings-v1.pending");
    match fs::symlink_metadata(&tmp){
        Ok(m) if m.is_file()=>fs::remove_file(&tmp)?,
        Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
        _=>return Err(invalid()),
    }
    let mut f=fs::OpenOptions::new().create_new(true).write(true).open(&tmp)?;
    f.write_all(&crate::disk_cache::key(&bytes))?;f.write_all(&bytes)?;f.sync_all()?;drop(f);
    fs::rename(tmp,root.join("bindings-v1"))?;File::open(root)?.sync_all()
}
fn regular_digest(path:&Path)->io::Result<Key>{
    let meta=fs::symlink_metadata(path)?;
    if !meta.is_file()||meta.len()!=32{return Err(invalid());}
    fs::read(path)?.try_into().map_err(|_|invalid())
}
pub(crate) fn bind(root:&Path,index:Key,source:&str)->io::Result<()>{
    let store=ReadMapStore::open(root,index)?;
    let id=name(index);
    let digest=regular_digest(&store.path.join("map.sha256"))?;
    let mut data=registry(root)?;
    if data.1.get(&id).is_some_and(|old|*old!=digest){return Err(invalid());}
    if data.0.get(source)==Some(&id){return Ok(());}
    data.1.insert(id.clone(),digest);
    data.0.insert(source.to_owned(),id);
    save_registry(root,&data)
}
/// Read only the original index and the private manifest. Never open a pack.
pub(crate) fn maintain(root:&Path,path:&Path,source:&str,controller:&mut crate::controller::Controller<'_>,rebuild:bool,
    mut gate:impl FnMut(&mut crate::controller::Controller<'_>)->io::Result<()>)->io::Result<serde_json::Value>{
    gate(controller)?;
    let (title,layout)=crate::offline_archive::maintenance_layout(path)?;
    gate(controller)?;
    let index=title.index;
    let settings=controller.current_settings();
    let store=ReadMapStore::open(root,index)?;
    let mut data=registry(root)?;
    let id=name(index);
    let missing=|state:&str|serde_json::json!({"map_before":state,"verified_read_map_ready":false,
        "rebuilt":false,"payload_verified":false,"requires_preparation":true});
    if !store.path.try_exists()?{return Ok(missing("missing"));}
    if !fs::symlink_metadata(&store.path)?.is_dir(){return Err(invalid());}
    let bin=store.path.join("map.bin");
    if !bin.try_exists()?{return Ok(missing("missing map.bin"));}
    let m=fs::symlink_metadata(&bin)?;
    if !m.is_file()||m.len().saturating_add(32)>settings.disk_bytes{return Err(invalid());}
    let side=store.path.join("map.sha256");
    let recorded=regular_digest(&side).ok();
    let Some(digest)=data.1.get(&id).copied().or(recorded) else{return Ok(missing("missing trusted digest"));};
    let mut geometry=false;
    let map=match MultiVolumeManifest::load(&bin,digest,settings,crate::extent_inventory::MAX_EXTENTS){
        Ok(v)=>v,
        Err(Error::Integrity)=>{
            geometry=true;
            match MultiVolumeManifest::recover_geometry(&bin,&layout,digest,settings){
                Ok(map)=>map,
                Err(Error::Integrity)=>return Ok(missing("missing or damaged block proofs")),
                Err(e)=>return Err(io::Error::other(e)),
            }
        },
        Err(e)=>return Err(io::Error::other(e)),
    };
    if !matches_layout(&map,&layout){return Ok(missing("index geometry mismatch"));}
    let available=controller.title_cached_blocks(title);
    let mut checked=0usize;
    let mut bad=0usize;
    if available.is_some(){
        let mut seen=vec![false;title.blocks as usize];
        let volumes=map.volumes.iter().map(|v|(v.id,v)).collect::<BTreeMap<_,_>>();
        for (physical,b) in layout.blocks.iter().zip(&map.blocks){
            let ordinal=u32::try_from(physical.ordinal).map_err(io::Error::other)?;
            let mark=seen.get_mut(ordinal as usize).ok_or_else(invalid)?;
            if *mark{continue;}
            *mark=true;
            gate(controller)?;
            let v=volumes.get(&b.volume).ok_or_else(invalid)?;
            let r=&b.request;
            let location=crate::sparse_mirror::Location{volume:v.sha256,volume_len:v.length,offset:r.offset};
            let block=crate::title_cache::Block{title,ordinal,location};
            let (total,invalid_count)=controller.maintenance_cache().ok_or_else(invalid)?
                .audit_mark(block,r.packed_sha256,r.packed_len,rebuild)?;
            checked+=total;bad+=invalid_count;
        }
        if Some(checked)!=available{return Err(io::Error::other("cache contains unmapped marks"));}
    }
    gate(controller)?;
    let repair=recorded!=Some(digest);
    let linked=data.0.get(source)==Some(&id);
    if rebuild{
        if geometry{
            let tmp=store.path.join(".geometry.pending");
            match fs::symlink_metadata(&tmp){
                Ok(meta) if meta.is_file()=>fs::remove_file(&tmp)?,
                Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
                _=>return Err(invalid()),
            }
            if map.create(&tmp,settings,layout.blocks.len()).map_err(io::Error::other)?!=digest{
                fs::remove_file(tmp)?;return Err(invalid());
            }
            fs::rename(tmp,&bin)?;File::open(&store.path)?.sync_all()?;
        }
        if repair{
            let tmp=store.path.join(".digest.pending");
            match fs::symlink_metadata(&tmp){
                Ok(meta) if meta.is_file()=>fs::remove_file(&tmp)?,
                Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
                _=>return Err(invalid()),
            }
            use std::io::Write;
            let mut f=fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
            f.write_all(&digest)?;f.sync_all()?;drop(f);
            if let Ok(meta)=fs::symlink_metadata(&side){if !meta.is_file(){return Err(invalid());}}
            fs::rename(tmp,&side)?;File::open(&store.path)?.sync_all()?;
        }
        if !linked{
            data.1.insert(id.clone(),digest);
            data.0.insert(source.to_owned(),id);
            save_registry(root,&data)?;
        }
    }
    Ok(serde_json::json!({"map_before":if geometry{"damaged geometry"}else if bad>0{"invalid cache marks"}else if repair{"damaged digest"}else if !linked{"unlinked"}else{"valid"},
        "verified_read_map_ready":(!geometry&&!repair&&bad==0)||rebuild,"map_reused":!geometry,"rebuilt":rebuild&&(geometry||repair||!linked||bad>0),
        "cache_attached":available.is_some(),"cache_checked":checked,"cache_invalid":bad,"cache_cleared":if rebuild{bad}else{0},
        "source_linked":linked||rebuild,"blocks":map.blocks.len(),"volumes":map.volumes.len(),
        "logical_bytes":map.logical_length,"payload_verified":false}))
}

pub(crate) fn retired(root:&Path,clear:bool)->io::Result<(usize,u64)>{
    if !root.try_exists()?{return Ok((0,0));}
    let _lock=ReadMapStore::open(root,[0;32])?;
    let mut data=registry(root)?;
    let mut old=Vec::new();
    let mut bytes=0u64;
    let names=["map.bin","map.sha256"];
    for (id,digest) in &data.1{
        if data.0.values().any(|current|current==id){continue;}
        let path=root.join(id);
        if path.try_exists()?{
            if crate::atomic_storage::known_files(&path,&names)?.len()!=2||
                regular_digest(&path.join("map.sha256"))?!=*digest{return Err(invalid());}
            let mut file=FileSource::open(&path.join("map.bin"))?;
            if file.sha256()?!=*digest{return Err(invalid());}
            bytes=bytes.checked_add(file.len()).and_then(|n|n.checked_add(32)).ok_or_else(invalid)?;
        }
        old.push(id.clone());
    }
    if clear&&!old.is_empty(){
        for id in &old{
            let path=root.join(id);
            if path.try_exists()?{crate::atomic_storage::remove_known_dir(&path,&names)?;}
            data.1.remove(id);
        }
        save_registry(root,&data)?;
    }
    Ok((old.len(),bytes))
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn retired_maps_require_last_owner_and_known_files(){
        let root=std::env::temp_dir().join(format!("mm-retired-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&root).unwrap();
        let create=|id:Key|{
            let path=root.join(name(id));fs::create_dir(&path).unwrap();
            fs::write(path.join("map.bin"),id).unwrap();
            fs::write(path.join("map.sha256"),crate::disk_cache::key(&id)).unwrap();
            path
        };
        let old=create([1;32]);let current=create([2;32]);
        bind(&root,[1;32],"usb").unwrap();bind(&root,[1;32],"lan").unwrap();
        bind(&root,[2;32],"lan").unwrap();
        assert_eq!(retired(&root,true).unwrap(),(0,0));
        bind(&root,[2;32],"usb").unwrap();
        assert_eq!(retired(&root,false).unwrap(),(1,64));
        fs::write(old.join("unknown"),b"preserve").unwrap();
        assert!(retired(&root,true).is_err());
        assert!(old.join("map.bin").exists());
        fs::remove_file(old.join("unknown")).unwrap();
        assert_eq!(retired(&root,true).unwrap(),(1,64));
        assert!(!old.exists()&&current.exists());
        fs::remove_dir_all(root).unwrap();
    }
}
