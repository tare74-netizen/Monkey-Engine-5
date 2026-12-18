// SPDX-License-Identifier: GPL-3.0-or-later
//! RC8 Banana Network web API projection, independent of the decoder.
//! The application HTTP owner must restrict LAN access, bound the HTTP body,
//! serialize dispatch, and supply its existing Controller and private roots.
//! Native registration and runtime overlays are not emulated here.
#[path="title_copy.rs"]
mod title_copy;
#[path="folder_mount.rs"]
mod folder_mount;
use super::NativeApplication;
use monkey_engine_core::{controller::Controller,home_lifecycle::HomeService,
    offline_archive::ArchiveSession,platform::ActivityProvider,
    persistent_index::NetworkGenerations,title_profiles::{Profile,Profiles,valid_id},
    application_network::NetworkConfig,library_manager::{Library,PackageCandidate},
    application_runtime::InstallationEvidence};
use serde_json::{json,Value};
use std::{io,path::{Path,PathBuf},time::Instant};
const PLUGIN_SLOTS:[(&str,&str);6]=[
    ("Monkey VFS runtime","monkey-vfs.sprx"),
    ("AMPR","libSceAmpr.sprx"),
    ("PlayGo","libScePlayGo.sprx"),
    ("App Content","libSceAppContent.sprx"),
    ("Game Update","libSceGameUpdate.sprx"),
    ("Entitlement Access","libSceNpEntitlementAccess.sprx"),
];
fn plugin_storage(path:&Path)->&'static str{
    use std::os::unix::fs::PermissionsExt;
    match std::fs::symlink_metadata(path){
        Ok(m) if m.is_dir()&&m.permissions().mode()&0o077==0=>"ready",
        Err(e) if e.kind()==io::ErrorKind::NotFound=>"missing",
        _=>"unavailable",
    }
}
// Same private, immutable scan root as component_inventory. No module loading.
fn component_header(root:&Path,name:&str)->&'static str{
    use std::{fs,io::Read};
    let check=||->io::Result<&'static str>{
        if !fs::symlink_metadata(root)?.is_dir(){return Ok("invalid component directory");}
        let path=root.join(name);
        let info=fs::symlink_metadata(&path)?;
        if !info.is_file(){return Ok("not a regular file");}
        if info.len()>monkey_engine_core::component_inventory::MAX_COMPONENT_BYTES{return Ok("oversized");}
        if info.len()<64{return Ok("short header");}
        let mut h=[0;64];
        fs::File::open(path)?.read_exact(&mut h)?;
        if &h[..7]!=b"\x7fELF\x02\x01\x01"||h[18..20]!=[62,0]||h[52..54]!=[64,0]{
            return Ok("unrecognized header");
        }
        Ok("ELF64 x86-64 header found")
    };
    match check(){
        Ok(status)=>status,
        Err(e) if e.kind()==io::ErrorKind::NotFound=>"missing",
        Err(_)=>"unreadable",
    }
}

/// A single browser-driven transfer. Partial files have no installable extension.
/// The operator explicitly enables a private destination and a separate quota.
struct PackageCopy{
    stream:monkey_engine_core::bananapipe::PackageStream,
    file:std::fs::File,
    part:PathBuf,
    target:PathBuf,
    id:String,
    header:String,
    size:u64,
    offset:u64,
    ticket:String,
    last:Instant,
}
impl Drop for PackageCopy{
    fn drop(&mut self){
        if let Some(dir)=self.part.parent(){
            if dir.canonicalize().is_ok_and(|p|p==dir){
                let _=std::fs::remove_file(&self.part);
                let _=std::fs::remove_dir(dir);
            }
        }
    }
}
impl PackageCopy{
    fn start(inbox:&Path,limit:u64,row:&Value,stream:monkey_engine_core::bananapipe::PackageStream)->io::Result<Self>{
        use std::{fs,os::unix::fs::{DirBuilderExt,OpenOptionsExt}};
        let id=row["title_id"].as_str().filter(|v|valid_id(v)).ok_or_else(||invalid("package ID"))?;
        let token=row["transfer"].as_str().filter(|s|s.len()==64&&s.bytes().all(|b|b.is_ascii_hexdigit()))
            .ok_or_else(||invalid("invalid transfer key"))?;
        let size=row["bytes"].as_u64().filter(|n|*n>=100&&*n<=limit).ok_or_else(||invalid("package exceeds inbox limit"))?;
        let mut used=size;
        for entry in fs::read_dir(inbox)?{
            let entry=entry?;
            if !entry.file_type()?.is_dir(){return Err(invalid("unexpected package inbox entry"));}
            for item in fs::read_dir(entry.path())?{
                let item=item?;
                if !item.file_type()?.is_file(){return Err(invalid("unexpected package inbox item"));}
                used=used.checked_add(item.metadata()?.len()).filter(|n|*n<=limit).ok_or_else(||invalid("package inbox full"))?;
            }
        }
        let dir=inbox.join(format!("{id}-{token}"));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let part=dir.join(".partial");
        let file=match fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&part){
            Ok(f)=>f,Err(e)=>{let _=fs::remove_dir(&dir);return Err(e);}
        };
        let ext=if row["path"].as_str().unwrap_or("").to_ascii_lowercase().ends_with(".fpkg"){"fpkg"}else{"pkg"};
        let target=dir.join(format!("{id}.{ext}"));
        let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let ticket=format!("{token}-{}",now.as_nanos());
        Ok(Self{stream,file,part,target,id:id.into(),header:row["header"].as_str().unwrap_or("").into(),
            size,offset:0,ticket,last:Instant::now()})
    }
    fn advance(&mut self)->io::Result<Value>{
        use std::{fs,io::Write};
        let count=(self.size-self.offset).min(4*1024*1024)as usize;
        let mut buf=vec![0;count];
        self.stream.chunk(self.offset,&mut buf)?;
        self.file.write_all(&buf)?;
        self.offset+=count as u64;
        self.last=Instant::now();
        if self.offset<self.size{
            return Ok(json!({"ticket":self.ticket,"offset":self.offset,"size":self.size,"complete":false}));
        }
        self.file.sync_all()?;
        if self.part.canonicalize()?!=self.part{return Err(invalid("package destination changed"));}
        let meta=monkey_engine_core::package_metadata::inspect(&self.part)?;
        if meta.bytes!=self.size||meta.title_id.as_deref()!=Some(&self.id)||package_header(meta.container)!=self.header{
            return Err(invalid("downloaded package metadata changed"));
        }
        match fs::symlink_metadata(&self.target){
            Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
            _=>return Err(invalid("package destination already exists")),
        }
        fs::rename(&self.part,&self.target)?;
        self.part.clear(); // Published files no longer need partial-file cleanup.
        Ok(json!({"complete":true,"title_id":self.id,"source_key":self.target,"size":self.size,
            "metadata_checked":true,"payload_verified":false,"installation_requested":false}))
    }
}

const MAX_LOG:u64=1024*1024;
const MAX_NATIVE_QUERIES:usize=64;

const PREFIX:&str="/api/banana-network/";
fn invalid(s:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidInput,s)}
fn package_header(container:monkey_engine_core::package_metadata::Container)->&'static str{
    use monkey_engine_core::package_metadata::Container;
    match container{Container::Ps5Full=>"FIH",Container::Ps5Patch=>"LIH",Container::Ps4=>"CNT"}
}
fn unavailable()->io::Error{io::Error::new(io::ErrorKind::Unsupported,"native platform service unavailable")}
/// Project confirmed native presence of known catalogue IDs. This is not a
/// list of network-owned registrations and must not authorize a mutation.
fn observed_candidates(catalogue:&Value,local:&Value,mut query:impl FnMut(&str)->io::Result<monkey_engine_core::application_runtime::InstallationEvidence>)->Value{
    use monkey_engine_core::application_runtime::InstallationEvidence as E;
    let mut titles=std::collections::BTreeMap::<&str,Vec<&Value>>::new();
    if let Some(rows)=catalogue["games"].as_array(){
        for row in rows{
            if let Some(id)=row["title_id"].as_str().filter(|id|valid_id(id)){
                titles.entry(id).or_default().push(row);
            }
        }
    }
    let mut local_counts=std::collections::BTreeMap::<&str,usize>::new();
    if let Some(rows)=local["items"].as_array(){
        for row in rows{
            if let Some(id)=row["title_id"].as_str().filter(|id|valid_id(id)){
                *local_counts.entry(id).or_default()+=1;
                titles.entry(id).or_default().push(row);
            }
        }
    }
    let mut present=Vec::new();let mut unknown=0;let mut absent=0;let mut installing=0;
    for (id,rows) in titles.iter().take(MAX_NATIVE_QUERIES){
        let first=rows[0];
        let (state,progress)=match query(id){
            Ok(E::NotInstallingPresent)=>("present",None),
            Ok(E::Installing{raw_progress})=>{installing+=1;("installing",raw_progress)},
            Ok(E::NotInstallingAbsent)=>{absent+=1;continue;},
            Ok(E::Unknown)|Err(_)=>{unknown+=1;continue;},
        };
        let local_count=local_counts.get(*id).copied().unwrap_or_default();
        present.push(json!({"title_id":id,"title_name":first["title_name"].as_str().or_else(||first["name"].as_str()),
            "installation":state,"raw_progress":progress,"network_candidates":rows.len()-local_count,"local_candidates":local_count,
            "network_ownership_verified":false,"home_visibility_verified":false}));
    }
    json!({"available":true,"network_inventory_available":false,"games":present,
        "scope":"observed native presence among current catalogue titles",
        "total_candidates":titles.len(),"checked":titles.len().min(MAX_NATIVE_QUERIES),
        "unknown":unknown,"absent":absent,"installing":installing,
        "truncated":titles.len()>MAX_NATIVE_QUERIES,
        "message":"Native presence does not establish a network Home registration."})
}
/// One read-only logical archive view over the existing staged index.
/// This is not a native filesystem mount; it owns no execution state.
struct ArchiveView{
    id:u64,
    source:&'static str,
    generation:u64,
    session:ArchiveSession,
}
impl ArchiveView{
    fn page(&mut self,start:u64)->io::Result<Value>{
        let total=self.session.catalogue_summary().ok_or_else(||invalid("archive catalogue unavailable"))?.files;
        if start>total{return Err(invalid("archive page offset"));}
        let rows=self.session.page(start,32)?;
        let end=start.checked_add(rows.len() as u64).ok_or_else(||invalid("archive page overflow"))?;
        let members=rows.into_iter().map(|m|json!({"ordinal":m.ordinal,"path":m.name,"bytes":m.length,"packed":m.packed})).collect::<Vec<_>>();
        Ok(json!({"view_id":self.id,"source":self.source,"total":total,"start":start,"end":end,
            "next":(end<total).then_some(end),"previous":(start>0).then_some(start.saturating_sub(32)),
            "members":members,"native_mount":false}))
    }
}

pub struct NetworkWeb{
    folder:Option<folder_mount::Mount>,
    export:Option<title_copy::Export>,
    copy:Option<PackageCopy>,
    settings:PathBuf,profiles:PathBuf,catalogue:Option<Value>,progress:Value,
    log_state:&'static str,
    recovery_generation:Option<u64>,
    manual_recovery:bool,
    recovery_paused:bool,
    recovery:Value,
    runtime_events:std::collections::VecDeque<Value>,
    started:Instant,
    next_probe:Option<Instant>,
    local_roots:Vec<PathBuf>,
    allowed_local_roots:Vec<PathBuf>,
    local_catalogue:Option<Value>,
    local_generation:u64,
    package_snapshot:Option<(Library,Vec<PackageCandidate>)>,
    stop_requested:bool,
    archive_view:Option<ArchiveView>,
    archive_view_id:u64,
}
impl NetworkWeb{
    pub(super) fn folder_active(&self)->bool{self.folder.is_some()}
    pub fn new(private_root:&Path)->io::Result<Self>{
        if !std::fs::symlink_metadata(private_root)?.is_dir(){return Err(invalid("private web root"));}
        Ok(Self{folder:None,export:None,copy:None,recovery_generation:None,manual_recovery:false,recovery_paused:false,
            recovery:json!({"state":"idle"}),runtime_events:Default::default(),started:Instant::now(),next_probe:None,
            settings:private_root.to_path_buf(),profiles:private_root.join("title-profiles"),
            catalogue:None,progress:json!({"active":false,"phase":"idle"}),log_state:"ready",local_roots:Vec::new(),allowed_local_roots:Vec::new(),local_catalogue:None,local_generation:0,package_snapshot:None,stop_requested:false,archive_view:None,archive_view_id:0})
    }
    fn runtime_event(&mut self,event:&str,ok:bool){
        if self.runtime_events.len()>=64{self.runtime_events.pop_front();}
        self.runtime_events.push_back(json!({"elapsed_ms":self.started.elapsed().as_millis() as u64,
            "event":event,"ok":ok,"reader_generation":self.recovery_generation}));
    }
    fn reset_recovery(&mut self,generation:Option<u64>){
        self.recovery_generation=generation;self.next_probe=None;
        self.manual_recovery=false;
        self.recovery_paused=false;
        self.recovery=json!({"state":"idle","reader_generation":generation});
    }
    fn recovery_state(&mut self,state:&str,ok:bool){
        if self.recovery["state"].as_str()!=Some(state){self.runtime_event(state,ok);}
        self.recovery=json!({"state":state,"reader_generation":self.recovery_generation});
    }
    // Called only between HTTP requests. Each check reads at most one 1 MiB window.
    pub(super) fn recovery_tick<P:ActivityProvider,S:HomeService>(&mut self,
        app:&mut NativeApplication<P,ArchiveSession,S>,controller:&mut Controller<'_>){
        self.expire_copy();
        use monkey_engine_core::storage::CopyRefresh as R;
        let Some(generation)=self.recovery_generation else{return;};
        if self.next_probe.is_some_and(|at|Instant::now()<at){return;}
        self.next_probe=Some(Instant::now()+std::time::Duration::from_millis(500));
        if generation!=app.status().preview_generation{self.reset_recovery(None);return;}
        if self.recovery_paused||(!self.manual_recovery&&!app.reconnect_enabled()){return;}
        let Some(status)=app.network_source_status() else{return;};
        if status.missing_copies==0&&status.pending==0{
            if self.manual_recovery||self.recovery["state"]=="checking"{self.recovery_state("healthy",true);}
            self.manual_recovery=false;return;
        }
        if controller.maintenance_blocked()||controller.native_activity()!=monkey_engine_core::guard::NativeActivity::Idle{
            self.recovery_state("waiting-for-idle",true);return;
        }
        match app.network_recover(controller,!self.manual_recovery){
            Ok(Some(R::Checking{bytes,total}))=>{
                self.next_probe=None;
                self.recovery_state("checking",true);
                self.recovery["bytes"]=json!(bytes);self.recovery["total"]=json!(total);
            },
            Ok(Some(R::Added|R::Reopened))=>self.recovery_state("copy-restored",true),
            Ok(Some(R::Rejected(_)))=>{
                self.recovery_paused=true;self.manual_recovery=false;
                self.recovery_state("verification-rejected",false);
            },
            Ok(Some(R::RetryLater(_)|R::Waiting))=>self.recovery_state("retry-wait",false),
            Ok(Some(R::Idle))|Ok(None)=>self.recovery_state("waiting-for-idle",true),
            Err(_)=>{self.recovery_paused=true;self.manual_recovery=false;self.recovery_state("recovery-error",false);}
        }
    }

    pub fn stop_requested(&self)->bool{self.stop_requested}
    /// Local roots are supplied by the embedding application, never by HTTP.
    pub fn bind_local_roots(&mut self,roots:Vec<PathBuf>)->io::Result<()>{
        if roots.len()>16{return Err(invalid("local root budget"));}
        // A configured removable directory may be absent at boot. Keep
        // its exact owner-supplied path and revalidate it on every scan.
        let mut allowed=Vec::new();
        for root in roots{
            if !root.is_absolute()||root.parent().is_none()||
                root.components().any(|c|matches!(c,std::path::Component::ParentDir)){
                return Err(invalid("local source directory"));
            }
            match std::fs::symlink_metadata(&root){
                Ok(meta) if meta.is_dir()=>{
                    let resolved=root.canonicalize()?;
                    if resolved.parent().is_none(){return Err(invalid("local source directory"));}
                    allowed.push(resolved);
                }
                Err(e) if e.kind()==io::ErrorKind::NotFound=>allowed.push(root),
                _=>return Err(invalid("local source directory")),
            }
        }
        allowed.sort();allowed.dedup();
        let selected=match self.load_root_selection(){
            Ok(Some(saved))=>saved.into_iter().filter(|p|allowed.contains(p)).collect(),
            Ok(None)=>allowed.clone(),
            Err(e)=>return Err(e),
        };
        self.allowed_local_roots=allowed;self.local_roots=selected;self.local_catalogue=None;self.package_snapshot=None;self.archive_view=None;Ok(())
    }
    fn roots_path(&self)->PathBuf{self.settings.join("local-roots.v1.json")}
    fn load_root_selection(&self)->io::Result<Option<Vec<PathBuf>>>{
        use std::{fs,io::Read};
        let path=self.roots_path();
        let metadata=match fs::symlink_metadata(&path){
            Ok(m) if m.is_file()&&m.len()<=16384=>m,
            Ok(_)=>return Err(invalid("local roots file")),
            Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(None),
            Err(e)=>return Err(e),
        };
        let mut bytes=Vec::new();
        fs::File::open(path)?.take(16385).read_to_end(&mut bytes)?;
        if bytes.len()as u64!=metadata.len(){return Err(invalid("local roots file changed"));}
        let data:Value=serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        if data["version"].as_u64()!=Some(1){return Err(invalid("local roots version"));}
        let roots:Vec<PathBuf>=serde_json::from_value(data["roots"].clone()).map_err(io::Error::other)?;
        if roots.len()>16{return Err(invalid("local roots limit"));}
        Ok(Some(roots))
    }
    fn save_root_selection(&mut self,roots:Vec<PathBuf>)->io::Result<()>{
        use std::{fs,io::Write};
        if roots.len()>16||roots.iter().any(|p|!self.allowed_local_roots.contains(p)){
            return Err(invalid("source root not supplied by application owner"));
        }
        let mut roots=roots;roots.sort();roots.dedup();
        let path=self.roots_path();
        match fs::symlink_metadata(&path){
            Ok(m) if !m.is_file()=>return Err(invalid("local roots destination")),
            Ok(_)=>{},Err(e) if e.kind()==io::ErrorKind::NotFound=>{},Err(e)=>return Err(e),
        }
        let data=serde_json::to_vec(&json!({"version":1,"roots":roots})).map_err(io::Error::other)?;
        if data.len()>16384{return Err(invalid("local roots file budget"));}
        let nonce=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(io::Error::other)?.as_nanos();
        let pending=self.settings.join(format!(".local-roots-{}-{nonce}.pending",std::process::id()));
        let mut opts=fs::OpenOptions::new();opts.create_new(true).write(true);
        #[cfg(unix)]{use std::os::unix::fs::OpenOptionsExt;opts.mode(0o600);}
        let mut f=opts.open(&pending)?;
        let result=(||->io::Result<()>{f.write_all(&data)?;f.sync_all()?;drop(f);fs::rename(&pending,&path)})();
        if result.is_err(){let _=fs::remove_file(pending);return result;}
        self.local_roots=roots;self.local_catalogue=None;self.package_snapshot=None;self.archive_view=None;
        fs::File::open(&self.settings)?.sync_all()
    }
    fn root_status(&self)->Value{
        json!({"roots":self.local_roots,"allowed_roots":self.allowed_local_roots,
            "owner_configured":true,"editable":!self.allowed_local_roots.is_empty()})
    }
    fn inbox(&self)->Option<(PathBuf,u64)>{
        use std::os::unix::fs::PermissionsExt;
        let inbox=self.settings.join("package-inbox");
        let config=self.settings.join("package-inbox-mib");
        let m=std::fs::symlink_metadata(&config).ok()?;
        if !self.local_roots.contains(&inbox)||!m.is_file()||m.len()>16||inbox.canonicalize().ok()?!=inbox{return None;}
        let dir=std::fs::symlink_metadata(&inbox).ok()?;
        if !dir.is_dir()||dir.permissions().mode()&0o077!=0{return None;}
        let mib=std::fs::read_to_string(config).ok()?.trim().parse::<u64>().ok()?;
        (1..=4_194_304).contains(&mib).then_some((inbox,mib*1024*1024))
    }
    fn expire_copy(&mut self){
        if self.export.as_ref().is_some_and(|job|job.last.elapsed().as_secs()>=60){self.export=None;}
        if self.copy.as_ref().is_some_and(|job|job.last.elapsed().as_secs()>=60){self.copy=None;}
    }
    fn local_library(&mut self)->io::Result<Value>{
        self.local_catalogue=None;self.package_snapshot=None;self.archive_view=None;
        self.local_generation=self.local_generation.checked_add(1).ok_or_else(||invalid("local generation exhausted"))?;
        use monkey_engine_core::{library_inventory::Limits,title_metadata};
        if self.local_roots.is_empty(){return Ok(json!({"available":false,"items":[],"message":"No local source roots supplied by the application owner"}));}
        let (online,offline):(Vec<_>,Vec<_>)=self.local_roots.iter().cloned().partition(|root|
            std::fs::symlink_metadata(root).is_ok_and(|m|m.is_dir())&&
            root.canonicalize().is_ok_and(|path|path==*root)&&std::fs::read_dir(root).is_ok());
        if online.is_empty(){
            return Ok(json!({"available":false,"generation":self.local_generation,"items":[],
                "offline_roots":offline,"message":"Local sources unavailable. Reconnect storage and rescan."}));
        }
        let library=Library::open(online,Limits{max_depth:5,max_entries:100000})?;
        let mut items=Vec::new();
        for archive in library.packed_archives(4096)?{
            let parent=archive.index.parent().ok_or_else(||invalid("archive parent"))?;
            let meta=title_metadata::param(parent).ok().and_then(|b|serde_json::from_slice::<Value>(&b).ok());
            let id=meta.as_ref().and_then(|v|v["titleId"].as_str()).filter(|id|valid_id(id));
            let name=meta.as_ref().and_then(|v|v["titleName"].as_str())
                .or_else(||parent.file_name().and_then(|s|s.to_str())).unwrap_or("Packed archive");
            items.push(json!({"name":name,"title_id":id,"format":format!("{:?}",archive.format),"source":"local","source_key":archive.index.to_string_lossy(),"packed_archive":true}));
        }
        let packed_parents:std::collections::BTreeSet<_>=items.iter().filter_map(|v|v["source_key"].as_str())
            .filter_map(|p|Path::new(p).parent().map(Path::to_path_buf)).collect();
        for folder in library.title_folders(4096)?{
            if packed_parents.contains(&folder){continue;}
            let meta=title_metadata::param(&folder).ok().and_then(|b|serde_json::from_slice::<Value>(&b).ok());
            let id=meta.as_ref().and_then(|v|v["titleId"].as_str()).filter(|id|valid_id(id));
            let name=meta.as_ref().and_then(|v|v["titleName"].as_str())
                .or_else(||folder.file_name().and_then(|s|s.to_str())).unwrap_or("Folder");
            let registerable=id.is_some_and(|id|crate::native_actions::validate_title_dir(&folder,id).is_ok());
            items.push(json!({"name":name,"title_id":id,"directory_ready":registerable,"format":"Folder","source":"local","source_key":folder.to_string_lossy()}));
        }
        let packages=library.packages(4096)?;
        for package in &packages{
            items.push(json!({"name":package.path.file_name().and_then(|s|s.to_str()).unwrap_or("Package"),
                "title_id":package.metadata.as_ref().and_then(|m|m.title_id.as_deref()),
                "header":package.metadata.as_ref().map(|m|package_header(m.container)),
                "format":"Package","source":"local","source_key":package.path.to_string_lossy(),"bytes":package.bytes,"header_readable":package.metadata.is_some()}));
        }
        let total=items.len();
        let value=json!({"available":true,"items":items,"total":total,"complete":offline.is_empty()&&library.summary().complete,"offline_roots":offline,"generation":self.local_generation});
        self.package_snapshot=(!packages.is_empty()).then_some((library,packages));
        self.local_catalogue=Some(value.clone());Ok(value)
    }
    /// Exact public snapshot, then the original typed candidate. The HTTP
    /// payload cannot introduce a path that was not in the owner inventory.
    fn select_local_package(&mut self,generation:u64,key:&str,id:&str)->io::Result<(&Library,PackageCandidate)>{
        let row=self.local_catalogue.as_ref().filter(|v|v["generation"].as_u64()==Some(generation))
            .and_then(|v|v["items"].as_array()).and_then(|rows|rows.iter().find(|r|
                r["source_key"].as_str()==Some(key)&&r["format"]=="Package"&&r["title_id"].as_str()==Some(id)
                &&r["header_readable"].as_bool()==Some(true)))
            .ok_or_else(||invalid("refresh and select a readable local package"))?;
        let path=Path::new(row["source_key"].as_str().ok_or_else(||invalid("local package key"))?);
        if !path.is_absolute()||!std::fs::symlink_metadata(path)?.is_file()||path.canonicalize()?!=path||
            !self.local_roots.iter().any(|root|path.starts_with(root)){
            return Err(invalid("local package source changed"));
        }
        let (library,packages)=self.package_snapshot.as_mut().ok_or_else(||invalid("refresh local package catalogue"))?;
        let candidate=packages.iter().find(|p|p.path==path&&p.metadata.as_ref().and_then(|m|m.title_id.as_deref())==Some(id))
            .ok_or_else(||invalid("package snapshot mismatch"))?.clone();
        library.select(&candidate.path)?;
        library.validate_package_selection(library.generation(),&candidate)?;
        Ok((library,candidate))
    }

    fn select_local_archive(&self,generation:u64,key:&str)->io::Result<PathBuf>{
        let row=self.local_catalogue.as_ref().filter(|v|v["generation"].as_u64()==Some(generation))
            .and_then(|v|v["items"].as_array()).and_then(|v|v.iter().find(|r|r["source_key"].as_str()==Some(key)&&r["packed_archive"].as_bool()==Some(true)))
            .ok_or_else(||invalid("refresh local archive catalogue"))?;
        let path=Path::new(row["source_key"].as_str().ok_or_else(||invalid("local archive path"))?);
        if !std::fs::symlink_metadata(path)?.is_file()||path.canonicalize()?!=path||
            !self.local_roots.iter().any(|root|path.starts_with(root)){
            return Err(invalid("local archive source changed"));
        }
        Ok(path.to_path_buf())
    }

    fn select_network_archive(&self,generation:u64,path:&str,ordinal:Option<&Value>)->io::Result<usize>{
        let catalogue=self.catalogue.as_ref().filter(|v|v["generation"].as_u64()==Some(generation))
            .ok_or_else(||invalid("refresh network catalogue"))?;
        let rows=catalogue["games"].as_array().ok_or_else(||invalid("network catalogue"))?;
        let mut matches=rows.iter().filter(|r|r["path"].as_str()==Some(path)&&
            ordinal.is_none_or(|o|o.as_u64()==r["ordinal"].as_u64()));
        let row=matches.next().ok_or_else(||invalid("unknown catalogue path"))?;
        if matches.next().is_some(){return Err(invalid("ambiguous catalogue path"));}
        usize::try_from(row["ordinal"].as_u64().ok_or_else(||invalid("catalogue ordinal"))?).map_err(io::Error::other)
    }

    fn check_archive_identity(&self,network:&monkey_engine_core::application_network::NetworkCatalogue,
        generation:u64,ordinal:usize)->io::Result<()>{
        let selected=self.catalogue.as_ref().and_then(|c|c["games"].as_array())
            .and_then(|rows|rows.iter().find(|r|r["ordinal"].as_u64()==Some(ordinal as u64)))
            .and_then(|row|row["title_id"].as_str()).filter(|id|valid_id(id));
        if selected.is_none()||network.title_id(generation,ordinal)?.as_deref()!=selected{
            return Err(invalid("network title changed; rescan"));
        }
        Ok(())
    }

    fn selected_title_exists(&self,source:&str,generation:u64,id:&str,network_generation:u64)->bool{
        let rows=match source{
            "local"=>self.local_catalogue.as_ref().filter(|v|v["generation"].as_u64()==Some(generation))
                .and_then(|v|v["items"].as_array()),
            "network" if generation==network_generation=>self.catalogue.as_ref().filter(|v|v["generation"].as_u64()==Some(generation))
                .and_then(|v|v["games"].as_array()),
            _=>None,
        };
        rows.is_some_and(|rows|rows.iter().any(|row|row["title_id"].as_str()==Some(id)))
    }

    fn log_path(&self)->PathBuf{self.settings.join("network-management.jsonl")}
    fn record(&mut self,op:&str,success:bool){
        use std::{fs,io::Write};
        // Only fixed operation names and outcomes, no addresses, title IDs,
        // paths, server-supplied values, tokens or exception messages.
        if !matches!(op,"settings"|"browse"|"test"|"profile"|"read-map"|"stage"|"clear-old-cache"|"home-status"|"recover-reader"|"prepare-title"|"check-package"|"reader-open"|"reader-close"|"launch-installed-copy"|"mount-home"|"mount-and-launch"|"unmount-home"|"launch-mounted"|"title-profile"|"local-stage"|"local-roots"|"maintenance-pause"|"clear-ram"|"learning-checkpoint"|"assistance-baseline"|"assistance-step"|"management-stop"|"install"|"register-folder"|"cancel-follow-up"|"launch"){return;}
        let result=(||->io::Result<&'static str>{
            let path=self.log_path();
            let mut opts=fs::OpenOptions::new();opts.append(true);
            match fs::symlink_metadata(&path){
                Ok(m) if m.is_file()&&m.len()<=MAX_LOG=>{},
                Ok(_)=>return Err(invalid("private log file")),
                Err(e) if e.kind()==io::ErrorKind::NotFound=>{opts.create_new(true);},
                Err(e)=>return Err(e),
            }
            #[cfg(unix)]{use std::os::unix::fs::OpenOptionsExt;opts.mode(0o600);}
            let mut file=opts.open(path)?;
            let info=file.metadata()?;if !info.is_file(){return Err(invalid("private log file"));}
            let line=format!("{{\"event\":\"{op}\",\"ok\":{success}}}\n");
            if info.len().saturating_add(line.len()as u64)>MAX_LOG{return Ok("full");}
            file.write_all(line.as_bytes())?;file.sync_data()?;Ok("ready")
        })();
        self.log_state=result.unwrap_or("unavailable");
    }
    fn logs(&self,logging:bool)->io::Result<Value>{
        use std::{fs,io::Read};
        let path=self.log_path();
        let m=match fs::symlink_metadata(&path){
            Ok(m) if m.is_file()&&m.len()<=MAX_LOG=>m,
            Ok(_)=>return Err(invalid("private log file")),
            Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(json!({"available":true,"logging":logging,"state":self.log_state,"log":""})),
            Err(e)=>return Err(e),
        };
        let mut s=String::new();fs::File::open(path)?.take(MAX_LOG+1).read_to_string(&mut s)?;
        if s.len()as u64!=m.len(){return Err(invalid("log changed"));}
        let mut events=Vec::new();
        for line in s.lines().rev().take(128){
            let v:Value=serde_json::from_str(line).map_err(io::Error::other)?;
            let event=v["event"].as_str().filter(|e|matches!(*e,"settings"|"browse"|"test"|"profile"|"read-map"|"stage"|"clear-old-cache"|"home-status"|"recover-reader"|"prepare-title"|"check-package"|"reader-open"|"reader-close"|"launch-installed-copy"|"mount-home"|"mount-and-launch"|"unmount-home"|"launch-mounted"|"title-profile"|"local-stage"|"local-roots"|"maintenance-pause"|"clear-ram"|"learning-checkpoint"|"assistance-baseline"|"assistance-step"|"management-stop"|"install"|"register-folder"|"cancel-follow-up"|"launch"))
                .ok_or_else(||invalid("invalid log entry"))?;
            let ok=v["ok"].as_bool().ok_or_else(||invalid("invalid log entry"))?;
            events.push(json!({"event":event,"ok":ok}));
        }
        events.reverse();
        Ok(json!({"available":true,"logging":logging,"state":self.log_state,"events":events}))
    }

    /// Load settings before accepting requests. No network request is made.
    pub fn initialize<P:ActivityProvider,S:HomeService>(&mut self,app:&mut NativeApplication<P,ArchiveSession,S>)->io::Result<()>{
        app.load_network_settings(&self.settings)?;Ok(())
    }
    pub fn dispatch<P:ActivityProvider,S:HomeService>(&mut self,app:&mut NativeApplication<P,ArchiveSession,S>,
        controller:&mut Controller<'_>,maps:&NetworkGenerations,method:&str,path:&str,body:&[u8])->Option<(u16,Value)>{
        let op=path.strip_prefix(PREFIX)?;
        let result=self.handle(app,controller,maps,method,op,body);
        if method=="POST"&&app.network_catalogue().config().logging{self.record(op,result.is_ok());}
        if (result.is_ok()&&matches!(op,"reader-open"|"reader-close"))||(op=="launch-installed-copy"&&!app.status().preview_open){
            let generation=app.network_source_status().map(|_|app.status().preview_generation);
            self.reset_recovery(generation);
        }
        if method=="POST"&&matches!(op,"test"|"settings"|"browse"|"clear-old-cache"|"recover-reader"|"read-map"|"stage"|"prepare-title"|"check-package"|"reader-open"|"reader-close"|"launch-installed-copy"|"mount-home"|"mount-and-launch"|"unmount-home"|"launch-mounted"){
            self.runtime_event(op,result.is_ok());
            self.progress=json!({"operation":op,"active":false,"phase":if result.is_ok(){"complete"}else{"failed"}});
        }
        Some(match result{
            Ok(v)=>(200,v),
            Err(e)=>(if e.kind()==io::ErrorKind::Unsupported{501}else{409},
                json!({"error":e.to_string(),"launch_ready":false})),
        })
    }
    fn handle<P:ActivityProvider,S:HomeService>(&mut self,app:&mut NativeApplication<P,ArchiveSession,S>,
        controller:&mut Controller<'_>,maps:&NetworkGenerations,method:&str,op:&str,body:&[u8])->io::Result<Value>{
        self.expire_copy();
        if body.len()>16384{return Err(invalid("network web body budget"));}
        if method=="GET"{
            if !body.is_empty(){return Err(invalid("unexpected GET body"));}
            return match op{
                "settings"=>Ok(app.network_catalogue().config().as_json()),
                "library"=>self.local_library(),
                "local-roots"=>Ok(self.root_status()),
                "source-status"=>{
                    let source=app.archive_source_status();
                    let cache=controller.title_cache_usage();
                    Ok(json!({"mounted_title":app.mounted_title_status(),"reader":source.map(|s|json!({"referenced":s.referenced,"verified":s.verified,
                        "available":s.available,"pending":s.pending,"missing_copies":s.missing_copies,
                        "mode":s.mode.map(|m|format!("{m:?}"))})),
                        "title_cache":cache.map(|(bytes,blocks)|json!({"charged_bytes":bytes,"present_blocks":blocks})),
                        "bitmap_bytes":controller.title_bitmap_bytes(),"sparse_mirror":controller.sparse_mirror_usage().map(|(bytes,records)|json!({"bytes":bytes,"records":records})),
                        "idle_ssd_allowed":controller.current_settings().local_writes_allowed,
                        "learning_owner":app.learning_owner(),"server_assistance_enabled":controller.server_assistance_enabled(),"advice_pending":controller.advised_pending(),"maintenance_blocked":controller.maintenance_blocked()}))
                },
                "catalogue"=>{
                    let generation=app.network_catalogue().generation();
                    Ok(self.catalogue.as_ref().filter(|v|v["generation"].as_u64()==Some(generation))
                        .cloned().unwrap_or_else(||json!({"available":false,"generation":generation,"games":[],"folders":[]})))
                },
                "engine-limits"=>{
                    let s=controller.current_settings();
                    Ok(json!({"max_workers":s.max_workers,"initial_workers":s.initial_workers,"max_jobs":s.max_jobs,
                        "max_block_bytes":s.max_block_bytes,"max_batch_bytes":s.max_batch_bytes,
                        "memory_bytes":s.memory_bytes,"memory_entries":s.memory_entries,"disk_bytes":s.disk_bytes,
                        "write_budget":s.write_budget,"local_writes_allowed":s.local_writes_allowed,"editable":false}))
                },
                "engine-status"=>{
                    let s=controller.status();let r=app.status();
                    Ok(json!({"environment":"Independent Monkey Engine application","product":"Monkey Mount 5.x.x.x",
                        "product_version":monkey_engine_core::product_version(),
                        "management_stop_available":!self.folder_active()&&app.can_stop_management()&&!self.stop_requested,
                        "management_stop_requested":self.stop_requested,
                        "standard_actions_available":!self.folder_active()&&app.standard_actions_available(controller),
                        "install_recovery_ready":app.install_recovery_ready(),
                        "follow_up":app.follow_up_status(),
                        "installation":r.installation.as_ref().map(|job|json!({"generation":job.generation,"title_id":job.title.as_str(),
                            "evidence":format!("{:?}",job.evidence),"request_accepted":job.request_accepted,"saw_active":job.saw_active,"settled":job.settled})),
                        "external_launch":r.external_launch.as_ref().map(|job|json!({"generation":job.generation,"title_id":job.title.as_str(),
                            "outcome":format!("{:?}",job.outcome)})),
                        "generation":app.network_catalogue().generation(),"network_sources":app.network_catalogue().count(),
                        "active_workers":s.active_workers,"ram_used":s.ram_used,"ram_capacity":s.ram_capacity,
                        "remaining_write_budget":s.remaining_write_budget,"maintenance_paused":s.maintenance_paused,
                        "manually_paused":controller.manually_paused(),"maintenance_blocked":controller.maintenance_blocked(),
                        "foreground_busy":s.foreground_busy,"resource_pressure":s.resource_pressure,
                        "bottleneck":format!("{:?}",s.bottleneck),"preview_open":r.preview_open,
                        "mounted_title":app.mounted_title_status(),
                        "home_state":format!("{:?}",r.home.state),"home_ownership":format!("{:?}",r.home.ownership),
                        "native_activity":format!("{:?}",r.native_activity),
                        "stats":format!("{:?}",s.stats),"learning":format!("{:?}",s.learning),
                        "native_modules_verified":false}))
                },
                "modules"=>{
                    let s=controller.status();
                    let mut components=vec![
                        json!({"name":"Monkey Engine","status":"application controller connected","evidence":"active_workers","value":s.active_workers}),
                        json!({"name":"ZSTD","status":"compiled portable codec"}),
                        json!({"name":"LZ4","status":"compiled portable codec"}),
                        json!({"name":"BananaPipe BNP2","status":if app.network_catalogue().config().enabled{"configured enabled; connection checked separately"}else{"disabled in settings"}}),
                        json!({"name":"Dual RAM","status":if s.ram_capacity!=(0,0){"allocated"}else{"not allocated"},"capacity":s.ram_capacity,"used":s.ram_used}),
                        json!({"name":"Learning","status":if s.learning.is_some(){"enabled"}else{"not enabled"},"persistent_revision_profile":app.persistent_network_learning()}),
                        json!({"name":"Layered cache","status":if s.cache.is_some(){"attached"}else{"not attached"}}),
                        json!({"name":"Title cache","status":if controller.title_cache_usage().is_some(){"attached"}else{"not attached"}}),
                        json!({"name":"Sparse Mirror","status":if controller.sparse_mirror_usage().is_some(){"attached"}else{"not attached"}}),
                        json!({"name":"Server assistance","status":if controller.server_assistance_enabled(){"enabled"}else{"disabled"},"pending":controller.advised_pending()}),
                    ];
                    let plugins=self.settings.join("plugins");
                    let storage=plugin_storage(&plugins);
                    for (name,file) in PLUGIN_SLOTS{
                        let primary=match storage{
                            "ready"=>component_header(&plugins,file),
                            "missing"=>"missing",
                            _=>"plugin storage unavailable",
                        };
                        let (header,location)=if primary=="missing"&&matches!(name,"AMPR"|"PlayGo"){
                            let old=component_header(&self.settings.join("components"),file);
                            (old,if old=="missing"{"plugins"}else{"components"})
                        }else{(primary,"plugins")};
                        let preference=if name=="PlayGo"{match app.active_network_profile(){
                            Some((_,true))=>" · requested on",Some((_,false))=>" · requested off",None=>"",
                        }}else{""};
                        components.push(json!({"name":name,"file":file,"header":header,"location":location,"loaded":false,
                            "status":format!("{header}{preference} · runtime unverified")}));
                    }
                    for (name,status) in [("FakeLib / Backport","native service unavailable"),("DLC / external runtime","native service unavailable")]{
                        components.push(json!({"name":name,"status":status}));
                    }
                    Ok(json!({"components":components,"native_module_count":null,"native_ampr_status":null,
                        "plugin_storage":{"directory":plugins,"status":storage,"slots":PLUGIN_SLOTS.len(),"loading_enabled":false}}))
                },
                "component-files"|"plugin-files"=>{
                    let root=self.settings.join(if op=="plugin-files"{"plugins"}else{"components"});
                    if op=="plugin-files"&&plugin_storage(&root)!="ready"{
                        return Ok(json!({"available":false,"files":[]}));
                    }
                    match std::fs::symlink_metadata(&root){
                        Ok(m) if m.is_dir()=>{},
                        Ok(_)=>return Err(invalid("private component directory")),
                        Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(json!({"available":false,"files":[]})),
                        Err(e)=>return Err(e),
                    }
                    let files=monkey_engine_core::component_inventory::inventory(&root)?.into_iter().map(|f|
                        json!({"name":f.name,"bytes":f.bytes,"sha256":f.sha256.iter().map(|b|format!("{b:02x}")).collect::<Vec<_>>().join("")}))
                        .collect::<Vec<_>>();
                    Ok(json!({"available":true,"files":files,"loaded_verified":false,"abi_verified":false}))
                },
                "learning-status"=>{
                    let report=controller.learning_report().map(|r|json!({"tracked_entries":r.tracked_entries,"reads":r.reads,
                        "slow_reads":r.slow_reads,"total_wait_us":r.total_wait_us,"slow_threshold_us":r.slow_threshold_us,
                        "dropped_observations":r.dropped_observations}));
                    Ok(json!({"report":report,"occupancy":controller.learning_occupancy(),
                        "owner":app.learning_owner(),"usage":app.learning_plan(controller),"persistent_network_profile":app.persistent_network_learning()}))
                },
                "progress"=>Ok(self.progress.clone()),
                "runtime-log"=>Ok(json!({"scope":"management session","events":self.runtime_events,
                    "recovery":self.recovery,"last_operation":self.progress,"automatic":app.reconnect_enabled(),
                    "manual":self.manual_recovery,"paused":self.recovery_paused,
                    "mounted_title":app.mounted_title_status(),
                    "sources":app.network_source_status().map(|s|json!({"volumes":s.referenced,
                        "available":s.available,"missing_copies":s.missing_copies,"pending":s.pending}))})),
                "installed"=>{
                    let network=self.catalogue.as_ref().filter(|v|v["generation"].as_u64()==Some(app.network_catalogue().generation()));
                    let local=self.local_catalogue.as_ref().filter(|v|v["generation"].as_u64()==Some(self.local_generation));
                    if network.is_none()&&local.is_none(){
                        return Ok(json!({"available":false,"network_inventory_available":false,"games":[],
                            "message":"Scan local or network sources first."}));
                    }
                    Ok(observed_candidates(network.unwrap_or(&Value::Null),local.unwrap_or(&Value::Null),
                        crate::native_observe::installation_evidence))
                },
                "capabilities"=>Ok(json!({"folder_mount":cfg!(target_os="freebsd"),
                    "folder_view":self.folder.as_ref().map(|m|m.status()),"settings":true,"browse":true,"test":true,"profile":true,
                    "cache_maintenance":true,"stage_metadata":true,"read_map_maintenance":true,"archive_catalogue_view":true,"rebuild_cache":true,"local_rebuild_cache":controller.title_cache_usage().is_some(),"reader_recovery":true,"reader_installed_launch":true,"title_export":title_copy::slot(&self.settings,&self.local_roots).is_some(),"package_copy":self.inbox().is_some(),"title_preparation":true,"title_reader":true,"reader_directory":true,"reader_sample":true,"socket_sample":true,"dual_reader":true,"adaptive_network":controller.current_settings().local_writes_allowed&&controller.title_cache_usage().is_some(),"direct_reader":true,"native_mount":app.archive_home_available(),"mounted_workflow":app.archive_home_available(),"export_workflow":app.install_recovery_ready()&&crate::native_actions::title_dir_available(),
                    "home_diagnostics":true,"installed_candidate_observation":true,"management_log":true,"management_stop":true,"standard_install_request":true,"directory_registration":crate::native_actions::title_dir_available(),"standard_launch_request":true,"follow_installation":true,"native_install":false,"native_repair":false,
                    "native_home":app.status().home.state!=monkey_engine_core::home_lifecycle::State::Unavailable,"native_playgo":false,"native_notifications":false,"runtime_log":true})),
                "logs"=>self.logs(app.network_catalogue().config().logging),
                _=>Err(invalid("unknown network GET operation")),
            };
        }
        if method!="POST"{return Err(invalid("invalid network method"));}
        let data:Value=serde_json::from_slice(body).map_err(io::Error::other)?;
        let obj=data.as_object().ok_or_else(||invalid("network request object"))?;
        if self.folder_active()&&!matches!(op,"unmount-folder"|"home-status"){
            return Err(invalid("unmount the folder view first"));
        }
        if op=="cancel-follow-up"{
            let generation=data["installation_generation"].as_u64().ok_or_else(||invalid("installation generation"))?;
            let id=data["title_id"].as_str().ok_or_else(||invalid("title ID"))?;
            if obj.len()!=3||data["confirm"]!="cancel-launch-only"{return Err(invalid("confirm cancellation"));}
            app.cancel_follow_up(id,generation)?;
            return Ok(json!({"follow_up":app.follow_up_status(),"installation_cancelled":false}));
        }
        if app.follow_up_pending()&&matches!(op,"install"|"register-folder"|"launch"|"launch-installed-copy"|
            "mount-home"|"mount-and-launch"|"launch-mounted"|"reader-open"|"title-export"|"package-copy"|"management-stop"){
            return Err(invalid("finish or cancel pending launch first"));
        }
        if self.copy.is_some()&&!matches!(op,"package-next"|"package-cancel"){
            return Err(invalid("finish or cancel the current package copy"));
        }
        if self.export.is_some()&&!matches!(op,"export-next"|"export-cancel"){
            return Err(invalid("finish or cancel the current title export"));
        }
        match op{
            "title-export"=>{
                let generation=data["reader_generation"].as_u64().ok_or_else(||invalid("reader generation"))?;
                let workflow=data["confirm"]=="export-register-and-launch";
                if obj.len()!=2||(!workflow&&data["confirm"]!="export-full-title"){return Err(invalid("confirm full export"));}
                let (out,limit)=title_copy::slot(&self.settings,&self.local_roots).ok_or_else(||invalid("empty private export slot required"))?;
                let report=controller.warm_verified_ram(|c|Ok(app.check_home_reader(c,generation))).map_err(io::Error::other)??;
                let id=report["title_id"].as_str().ok_or_else(||invalid("missing title"))?;
                if workflow{
                    if !app.install_recovery_ready()||!crate::native_actions::title_dir_available(){
                        return Err(invalid("directory registration and recovery required"));
                    }
                    match crate::native_observe::installation_evidence(id)?{
                        InstallationEvidence::NotInstallingAbsent=>{},
                        InstallationEvidence::NotInstallingPresent=>return Err(invalid("already installed; use Launch installed copy")),
                        _=>return Err(invalid("installation state unresolved")),
                    }
                }
                let job=title_copy::Export::start(out,limit,id,generation)?;
                let response=job.status();
                self.export=Some(job);Ok(response)
            }
            "export-next"|"export-cancel"=>{
                let job=self.export.as_ref().ok_or_else(||invalid("export expired"))?;
                if obj.len()!=2||data["ticket"]!=job.ticket||data["step"]!=job.step{return Err(invalid("stale export step"));}
                let mut job=self.export.take().ok_or_else(||invalid("export expired"))?;
                if op=="export-cancel"{return Ok(json!({"cancelled":true}));}
                app.tick(controller)?;
                if controller.native_activity()!=monkey_engine_core::guard::NativeActivity::Idle||
                    app.runtime.installation_blocks()||app.runtime.launch_pending()||
                    app.runtime.archive_attachment_status().is_some(){return Err(invalid("export interrupted by activity"));}
                // Copy traffic is not gameplay evidence. Preserve the active
                // profile and restore it even when a source read fails.
                controller.warm_verified_ram(|c|Ok(app.title_port(c,job.generation)
                    .and_then(|mut port|job.advance(&mut port)))).map_err(io::Error::other)??;
                let response=job.status();
                if response["complete"]==false{self.export=Some(job);}
                else{self.local_catalogue=None;self.package_snapshot=None;}
                Ok(response)
            }
            "package-copy"=>{
                let generation=data["generation"].as_u64().ok_or_else(||invalid("package generation"))?;
                let key=data["path"].as_str().ok_or_else(||invalid("package path"))?;
                if obj.len()!=3||data["confirm"]!="copy-local-package"{return Err(invalid("confirm package copy"));}
                let (inbox,limit)=self.inbox().ok_or_else(||invalid("private package inbox disabled"))?;
                let row=self.catalogue.as_ref().filter(|v|v["generation"].as_u64()==Some(generation))
                    .and_then(|v|v["games"].as_array()).and_then(|rows|rows.iter().find(|r|
                        r["format"]=="Package"&&r["path"]==key&&r["transfer"].is_string()))
                    .ok_or_else(||invalid("refresh transferable package catalogue"))?;
                app.tick(controller)?;
                if !app.standard_actions_available(controller){return Err(invalid("package copy requires idle"));}
                let stream=app.network_catalogue().open_package_stream(generation,row)?;
                app.tick(controller)?;
                if !app.standard_actions_available(controller){return Err(invalid("package copy requires idle"));}
                let job=PackageCopy::start(&inbox,limit,row,stream)?;
                let response=json!({"ticket":job.ticket,"offset":0,"size":job.size,"complete":false});
                self.copy=Some(job);Ok(response)
            },
            "package-next"|"package-cancel"=>{
                let job=self.copy.as_ref().ok_or_else(||invalid("no active package copy"))?;
                if obj.len()!=2||data["ticket"].as_str()!=Some(job.ticket.as_str())||data["offset"].as_u64()!=Some(job.offset){
                    return Err(invalid("stale package copy request"));
                }
                let mut job=self.copy.take().ok_or_else(||invalid("no active package copy"))?;
                if op=="package-cancel"{return Ok(json!({"cancelled":true}));}
                app.tick(controller)?;
                if !app.standard_actions_available(controller){return Err(invalid("package copy interrupted by activity"));}
                let result=job.advance()?;
                if job.offset<job.size{self.copy=Some(job);}
                Ok(result)
            },
            "management-stop"=>{
                if obj.len()!=1||data["confirm"].as_str()!=Some("stop-management"){
                    return Err(invalid("confirm management stop"));
                }
                if !app.can_stop_management(){
                    return Err(io::Error::new(io::ErrorKind::WouldBlock,"owned operation or reader still active"));
                }
                self.archive_view=None;
                self.stop_requested=true;
                Ok(json!({"accepted":true,"state":"stopping"}))
            },
            "local-roots"=>{
                let roots:Vec<PathBuf>=serde_json::from_value(data["roots"].clone()).map_err(io::Error::other)?;
                app.tick(controller)?;
                if app.status().preview_open||controller.maintenance_blocked(){
                    return Err(io::Error::new(io::ErrorKind::WouldBlock,"close reader; wait for confirmed idle"));
                }
                self.save_root_selection(roots)?;Ok(self.root_status())
            },
            "assistance-baseline"=>{
                let enabled=data["enabled"].as_bool().ok_or_else(||invalid("assistance flag"))?;
                app.tick(controller)?;
                if controller.maintenance_blocked()||app.status().preview_open{
                    return Err(io::Error::new(io::ErrorKind::WouldBlock,"close reader; wait for confirmed idle"));
                }
                controller.set_server_assistance(enabled);
                Ok(json!({"enabled":controller.server_assistance_enabled(),"persistent":false,
                    "title_profile_overrides":true,"pending":controller.advised_pending()}))
            },
            "assistance-step"=>{
                if !controller.current_settings().local_writes_allowed{return Err(invalid("private cache writes are disabled"));}
                app.tick(controller)?;
                if controller.maintenance_blocked(){return Err(io::Error::new(io::ErrorKind::WouldBlock,"maintenance blocked"));}
                let stored=controller.advised_step().map_err(io::Error::other)?;
                Ok(json!({"processed":stored.is_some(),"result":stored.map(|s|format!("{s:?}")),
                    "pending":controller.advised_pending(),"remaining_write_budget":controller.remaining_write_budget()}))
            },
            "learning-checkpoint"=>{
                app.tick(controller)?;
                if controller.maintenance_blocked(){return Err(io::Error::new(io::ErrorKind::WouldBlock,"maintenance blocked"));}
                let saved=app.checkpoint_network_learning(controller)?;
                Ok(json!({"saved":saved,"persistent_network_profile":app.persistent_network_learning()}))
            },
            "clear-ram"=>{
                app.tick(controller)?;
                if controller.maintenance_blocked()||app.status().preview_open{
                    return Err(io::Error::new(io::ErrorKind::WouldBlock,"close reader; wait for confirmed idle"));
                }
                if data["confirm"].as_str()!=Some("clear-ram"){return Err(invalid("RAM clear confirmation"));}
                controller.clear_ram();Ok(json!({"ram_used":controller.ram_usage()}))
            },
            "check-package"=>{
                let generation=data["generation"].as_u64().ok_or_else(||invalid("catalogue generation"))?;
                let key=data["source_key"].as_str().ok_or_else(||invalid("package source"))?;
                let id=data["title_id"].as_str().filter(|s|valid_id(s)).ok_or_else(||invalid("title ID"))?;
                if obj.len()!=4||app.status().preview_open{return Err(invalid("close reader and select a package"));}
                match data["source"].as_str(){
                    Some("local")=>{
                        use monkey_engine_core::library_manager::PackageState;
                        let (_,candidate)=self.select_local_package(generation,key,id)?;
                        if candidate.recheck()!=PackageState::HeaderMatched{return Err(invalid("package changed; rescan"));}
                        let meta=candidate.metadata.ok_or_else(||invalid("package metadata missing"))?;
                        let header=package_header(meta.container);
                        Ok(json!({"source":"local","title_id":id,"header":header,"bytes":meta.bytes.to_string(),
                            "content_id":meta.content_id,"metadata_checked":true,"payload_verified":false,"launch_ready":false}))
                    },
                    Some("network")=>{
                        let row=self.catalogue.as_ref().filter(|v|v["generation"].as_u64()==Some(generation))
                            .and_then(|v|v["games"].as_array()).and_then(|rows|rows.iter().find(|r|
                                r["format"]=="Package"&&r["path"]==key&&r["title_id"]==id&&r["header_readable"]==true))
                            .ok_or_else(||invalid("refresh network package catalogue"))?;
                        app.network_catalogue().recheck_package(generation,row)?;
                        Ok(json!({"source":"network","title_id":id,"header":row["header"],"bytes":row["bytes"].to_string(),
                            "metadata_checked":true,"metadata_only":true,"payload_verified":false,"launch_ready":false}))
                    },
                    _=>Err(invalid("package source")),
                }
            },
            "reader-open"|"prepare-title"=>{
                use super::ReaderAction;
                let prepare=op=="prepare-title";
                let action=if prepare{ReaderAction::Prepare}else{ReaderAction::Open};
                let generation=data["generation"].as_u64().ok_or_else(||invalid("catalogue generation"))?;
                if data["confirm"].as_str()!=Some(if prepare{"prepare-title"}else{"open-title-reader"}){return Err(invalid("confirm source reader preparation"));}
                let result=match data["source"].as_str(){
                    Some("dual"|"adaptive-network") if obj.len()==7&&generation==app.network_catalogue().generation()=>{
                        let path=data["path"].as_str().ok_or_else(||invalid("network source path"))?;
                        let ordinal=self.select_network_archive(generation,path,Some(data.get("ordinal").ok_or_else(||invalid("network ordinal"))?))?;
                        let local_generation=data["local_generation"].as_u64().ok_or_else(||invalid("local generation"))?;
                        let key=data["source_key"].as_str().ok_or_else(||invalid("local source key"))?;
                        let index=self.select_local_archive(local_generation,key)?;
                        self.check_archive_identity(app.network_catalogue(),generation,ordinal)?;
                        let action=if data["source"]=="adaptive-network"{
                            if prepare{return Err(invalid("adaptive mode requires an open reader"));}
                            ReaderAction::Adaptive
                        }else{action};
                        app.network_title_action(controller,generation,ordinal,maps,Some(index),action)?
                    },
                    Some("network") if obj.len()==5&&generation==app.network_catalogue().generation()=>{
                        let path=data["path"].as_str().ok_or_else(||invalid("network source path"))?;
                        let ordinal=self.select_network_archive(generation,path,Some(data.get("ordinal").ok_or_else(||invalid("network ordinal"))?))?;
                        self.check_archive_identity(app.network_catalogue(),generation,ordinal)?;
                        app.network_title_action(controller,generation,ordinal,maps,None,action)?
                    },
                    Some("local"|"local-direct") if obj.len()==4=>{
                        let key=data["source_key"].as_str().ok_or_else(||invalid("local source key"))?;
                        let path=self.select_local_archive(generation,key)?;
                        let root=path.parent().ok_or_else(||invalid("missing archive root"))?;
                        let meta:Value=serde_json::from_slice(&monkey_engine_core::title_metadata::param(root)?)
                            .map_err(io::Error::other)?;
                        let selected=self.local_catalogue.as_ref().and_then(|v|v["items"].as_array())
                            .and_then(|rows|rows.iter().find(|r|r["source_key"]==key&&r["packed_archive"]==true))
                            .and_then(|row|row["title_id"].as_str()).filter(|id|valid_id(id));
                        if selected.is_none()||meta["titleId"].as_str()!=selected{
                            return Err(invalid("local title changed; rescan"));
                        }
                        if prepare{
                            if data["source"]!="local"{return Err(invalid("select local archive"));}
                            app.local_title_action(controller,generation,&path,maps,super::LocalAction::Prepare)?
                        }else if data["source"]=="local-direct"{
                            app.open_local_reader(controller,generation,&path,maps,true)?
                        }else{app.open_local_title(controller,generation,&path,maps)?}
                    },
                    _=>return Err(invalid("refresh source catalogue")),
                };
                self.archive_view=None;
                Ok(result)
            },
            "reader-sample"|"socket-sample"=>{
                use monkey_engine_core::title_mount::Node;
                let generation=data["reader_generation"].as_u64().ok_or_else(||invalid("reader generation"))?;
                let path=data["path"].as_str().ok_or_else(||invalid("title file"))?;
                if obj.len()!=2||path.len()>4096||path.contains(['\\','\0'])||
                    path.split('/').any(|p|matches!(p,""|"."|"..")){
                    return Err(invalid("relative title file required"));
                }
                app.tick(controller)?;
                if controller.maintenance_blocked()||app.runtime.archive_attachment_status().is_some()||
                    app.follow_up_pending(){return Err(invalid("idle unattached reader required"));}
                let Node::File{length}=app.title_port(controller,generation)?.stat(path)? else{
                    return Err(invalid("select a file"));
                };
                if length==0{return Err(invalid("empty file"));}
                const WINDOW:u64=64*1024;
                // Small files are covered once. Larger files get three disjoint windows.
                let windows=if length<=3*WINDOW{vec![(0,length)]}
                    else{vec![(0,WINDOW),((length-WINDOW)/2,WINDOW),(length-WINDOW,WINDOW)]};
                let before=controller.stats();
                let start=Instant::now();
                let socket=op=="socket-sample";
                let total=if socket{
                    controller.warm_verified_ram(|c|Ok(super::reader_socket::check_ranges(
                        app,c,generation,path,length,&windows))).map_err(io::Error::other)??
                }else{
                    let mut total=0;
                    for &(offset,count) in &windows{
                        let bytes=controller.warm_verified_ram(|c|Ok(app.read_mounted_title_file(c,generation,
                            path,offset,count as usize,false))).map_err(io::Error::other)??;
                        if bytes.len()!=count as usize{return Err(invalid("short title read"));}
                        total+=count;
                    }
                    total
                };
                Ok(json!({"reader_generation":generation,"path":path,"via_socket":socket,"file_bytes":length.to_string(),
                    "sample_bytes":total,"windows":windows.len(),"elapsed_us":start.elapsed().as_micros() as u64,
                    "blocks":super::read_activity::Activity::between(before,controller.stats()).json()}))
            }
            "reader-directory"=>{
                use monkey_engine_core::title_mount::Node;
                let generation=data["reader_generation"].as_u64().ok_or_else(||invalid("reader generation"))?;
                let path=data["path"].as_str().ok_or_else(||invalid("title directory"))?;
                if obj.len()!=3||!obj.contains_key("after")||path.len()>4096||
                    (!path.is_empty()&&path.split('/').any(|p|matches!(p,""|"."|"..")||p.contains(['\\','\0']))){
                    return Err(invalid("relative title directory required"));
                }
                let after=match &data["after"]{
                    Value::Null=>None,Value::String(name)=>Some(name.as_str()),
                    _=>return Err(invalid("directory cursor")),
                };
                // Query the live title namespace only. Never resolve a host path
                // or create another archive session for the browser.
                let port=app.title_port(controller,generation)?;
                const PAGE:usize=48;
                let page=port.directory(path,after,PAGE+1)?;
                let next=(page.len()>PAGE).then(||page[PAGE-1].name.as_str());
                let entries=page.iter().take(PAGE).map(|entry|match entry.node{
                    Node::Directory=>json!({"name":entry.name,"directory":true}),
                    Node::File{length}=>json!({"name":entry.name,"directory":false,"bytes":length.to_string()}),
                }).collect::<Vec<_>>();
                Ok(json!({"reader_generation":generation,"path":path,"entries":entries,"next":next}))
            },
            "launch-installed-copy"=>{
                let generation=data["reader_generation"].as_u64().ok_or_else(||invalid("reader generation"))?;
                let id=data["title_id"].as_str().filter(|s|valid_id(s)).ok_or_else(||invalid("title ID"))?;
                if obj.len()!=3||data["confirm"]!="close-reader-and-launch-installed-copy"{
                    return Err(invalid("confirm installed copy launch"));
                }
                let job=app.launch_installed_from_reader(controller,generation,id)?;
                Ok(json!({"accepted":true,"title_id":id,"launch_generation":job,"reader_open":false,
                    "native_mount":false,"started_verified":false}))
            },
            "check-home-reader"=>{
                let generation=data["reader_generation"].as_u64().ok_or_else(||invalid("reader generation"))?;
                if obj.len()!=1{return Err(invalid("unexpected reader check field"));}
                controller.warm_verified_ram(|c|Ok(app.check_home_reader(c,generation))).map_err(io::Error::other)?
            },
            "mount-and-launch"=>{
                let generation=data["reader_generation"].as_u64().ok_or_else(||invalid("reader generation"))?;
                let id=data["title_id"].as_str().filter(|id|valid_id(id)).ok_or_else(||invalid("title ID"))?;
                if obj.len()!=3||data["confirm"]!="mount-and-launch-prepared"{
                    return Err(invalid("confirm attachment and launch"));
                }
                app.mount_and_launch(controller,generation,id)
            }
            "mount-home"=>{
                let generation=data["reader_generation"].as_u64().ok_or_else(||invalid("reader generation"))?;
                if obj.len()!=2||data["confirm"].as_str()!=Some("mount-prepared-title"){return Err(invalid("confirm prepared title mount"));}
                app.request_mounted_home(controller,generation)
            },
            "unmount-home"=>{
                let generation=data["reader_generation"].as_u64().ok_or_else(||invalid("reader generation"))?;
                if obj.len()!=2||data["confirm"].as_str()!=Some("unmount-keep-reader"){return Err(invalid("confirm unmount"));}
                app.unmount_keep_reader(controller,generation)?;
                Ok(json!({"unmounted":true,"mounted_title":app.mounted_title_status()}))
            },
            "launch-mounted"=>{
                let generation=data["reader_generation"].as_u64().ok_or_else(||invalid("reader generation"))?;
                if obj.len()!=2||data["confirm"].as_str()!=Some("launch-mounted-title"){return Err(invalid("confirm mounted title launch"));}
                app.launch_mounted_home(controller,generation)
            },
            "reader-close"=>{
                let generation=data["reader_generation"].as_u64().ok_or_else(||invalid("reader generation"))?;
                if obj.len()!=2||data["confirm"].as_str()!=Some("close-title-reader"){return Err(invalid("confirm reader close"));}
                app.close_mounted_title(controller,generation)?;
                Ok(json!({"closed":true,"reader_open":false,"native_mount":false}))
            },
            "archive-open"=>{
                let generation=data["generation"].as_u64().ok_or_else(||invalid("archive generation"))?;
                app.tick(controller)?;
                if controller.maintenance_blocked()||app.status().preview_open{
                    return Err(io::Error::new(io::ErrorKind::WouldBlock,"close reader; wait for confirmed idle"));
                }
                let (source,session)=match data["source"].as_str(){
                    Some("local")=>{
                        let key=data["source_key"].as_str().ok_or_else(||invalid("local source key"))?;
                        let path=self.select_local_archive(generation,key)?;
                        ("local",app.open_local_catalogue(&path,&self.settings)?)
                    },
                    Some("network") if generation==app.network_catalogue().generation()=>{
                        let path=data["path"].as_str().ok_or_else(||invalid("catalogue path"))?;
                        let ordinal=self.select_network_archive(generation,path,Some(data.get("ordinal").ok_or_else(||invalid("catalogue ordinal"))?))?;
                        ("network",app.network_catalogue().stage_metadata(generation,ordinal,maps)?)
                    },
                    _=>return Err(invalid("refresh archive source catalogue")),
                };
                let id=self.archive_view_id.checked_add(1).ok_or_else(||invalid("archive view generation exhausted"))?;
                let mut view=ArchiveView{id,source,generation,session};
                let page=view.page(0)?;
                self.archive_view_id=id;
                self.archive_view=Some(view);
                Ok(page)
            },
            "archive-page"=>{
                let id=data["view_id"].as_u64().ok_or_else(||invalid("archive view ID"))?;
                let start=data["start"].as_u64().ok_or_else(||invalid("archive page offset"))?;
                app.tick(controller)?;
                if controller.maintenance_blocked()||app.status().preview_open{
                    return Err(io::Error::new(io::ErrorKind::WouldBlock,"wait for confirmed idle"));
                }
                let view=self.archive_view.as_mut().filter(|v|v.id==id).ok_or_else(||invalid("open archive view again"))?;
                let generation=if view.source=="local"{self.local_generation}else{app.network_catalogue().generation()};
                if view.generation!=generation{return Err(invalid("archive catalogue changed; reopen view"));}
                view.page(start)
            },
            "archive-close"=>{
                let id=data["view_id"].as_u64().ok_or_else(||invalid("archive view ID"))?;
                if self.archive_view.as_ref().is_none_or(|v|v.id!=id){return Err(invalid("archive view changed"));}
                self.archive_view=None;
                Ok(json!({"closed":true,"native_mount":false}))
            },
            "local-stage"=>{
                let generation=data["generation"].as_u64().ok_or_else(||invalid("local generation"))?;
                let key=data["source_key"].as_str().ok_or_else(||invalid("local source key"))?;
                let rebuild=data["force"].as_bool().ok_or_else(||invalid("force flag"))?;
                self.archive_view=None;
                let path=self.select_local_archive(generation,key)?;
                app.local_stage_metadata(controller,&path,&self.settings,rebuild)
            },
            "maintenance-pause"=>{
                let paused=data["paused"].as_bool().ok_or_else(||invalid("pause flag"))?;
                controller.set_maintenance_paused(paused);
                Ok(json!({"paused":paused,"maintenance_blocked":controller.maintenance_blocked()}))
            },
            "title-profile"=>{
                let id=data["title_id"].as_str().filter(|s|valid_id(s)).ok_or_else(||invalid("title ID"))?;
                let mut profiles=Profiles::load(&self.profiles)?;
                let mut profile=profiles.get(id)?.unwrap_or_default();
                if data["action"].as_str()==Some("save"){
                    if let Some(flags)=data.get("engine_flags"){
                        profile=Profile::parse(flags.as_str().ok_or_else(||invalid("engine flags"))?)?;
                    }
                    if let Some(value)=data.get("ssd_learning"){
                        profiles.set_ssd_learning(id,value.as_bool().ok_or_else(||invalid("SSD Learning preference"))?)?;
                    }
                    if let Some(playgo)=data.get("playgo"){
                        profiles.set_playgo(id,playgo.as_bool().ok_or_else(||invalid("PlayGo preference"))?)?;
                    }
                    profiles.set(id,profile)?;profiles.save(&self.profiles)?;
                }else if data["action"].as_str()!=Some("get"){return Err(invalid("profile action"));}
                Ok(json!({"title_id":id,"engine_flags":profile.encode(),"ssd_learning":profiles.ssd_learning(id)?,"playgo":profiles.playgo(id)?,"native_applied":false}))
            },
            "settings"=>{
                let mut merged=app.network_catalogue().config().as_json();
                for(k,v)in obj{if merged.get(k).is_none(){return Err(invalid("unknown network setting"));}
                    merged[k]=v.clone();}
                let config=NetworkConfig::from_json(&merged)?;
                if &config!=app.network_catalogue().config(){
                    app.save_network_settings(&self.settings,config)?;
                    self.catalogue=None;self.archive_view=None;
                }
                Ok(app.network_catalogue().config().as_json())
            },
            "test"=>{
                let start=Instant::now();
                let raw:Value=serde_json::from_slice(&app.network_test()?).map_err(io::Error::other)?;
                let mut stats=serde_json::Map::new();
                for k in ["hits","misses","cache_bytes","budget_bytes","prefetch_bytes","prefetch_blocks","prefetch_hits"]{
                    if let Some(n)=raw.get(k).and_then(Value::as_u64){stats.insert(k.into(),json!(n.to_string()));}
                }
                Ok(json!({"connected":true,"ms":start.elapsed().as_millis().min(u64::MAX as u128)as u64,"stats":stats}))
            },
            "browse"=>{
                if app.status().preview_open{return Err(io::Error::other("close active reader before rescanning"));}
                self.catalogue=None;self.archive_view=None;
                app.network_scan()?;
                let result=app.network_catalogue().browse_json()?;
                self.catalogue=Some(result.clone());Ok(result)
            },
            "profile"=>{
                let path=data.get("path").and_then(Value::as_str).ok_or_else(||invalid("profile path"))?;
                let catalogue=self.catalogue.as_ref().filter(|v|v["generation"].as_u64()==Some(app.network_catalogue().generation()))
                    .ok_or_else(||invalid("refresh network catalogue"))?;
                let game=catalogue["games"].as_array().and_then(|rows|rows.iter().find(|r|r["path"].as_str()==Some(path)))
                    .ok_or_else(||invalid("unknown catalogue path"))?;
                let id=game["title_id"].as_str().filter(|id|valid_id(id)).ok_or_else(||invalid("title metadata unavailable"))?;
                let mut profiles=Profiles::load(&self.profiles)?;
                let mut profile=profiles.get(id)?.unwrap_or_default();
                match data["action"].as_str(){
                    Some("get")=>{},
                    Some("save")=>{
                        // RC8 native overlay options cannot be reported as applied.
                        for (k,v) in obj{
                            match k.as_str(){
                                "path"|"action"=>{},
                                "ssd_learning"=>profiles.set_ssd_learning(id,v.as_bool().ok_or_else(||invalid("SSD Learning preference"))?)?,
                                "playgo"=>profiles.set_playgo(id,v.as_bool().ok_or_else(||invalid("PlayGo preference"))?)?,
                                "reconnect"=>profile.0[1]=v.as_bool().ok_or_else(||invalid("reconnect preference"))?,
                                "engine_flags"=>profile=Profile::parse(v.as_str().ok_or_else(||invalid("engine flags"))?)?,
                                "ampr"|"fakelib"|"dlc" if v.as_str()==Some("auto")=>{},
                                "debug"|"logging"|"emulators_only"|"force_playgo" if v.as_bool()==Some(false)=>{},
                                _=>return Err(unavailable()),
                            }
                        }
                        profiles.set(id,profile)?;profiles.save(&self.profiles)?;
                    },
                    _=>return Err(invalid("profile action")),
                }
                Ok(json!({"title_id":id,"engine_flags":profile.encode(),"ssd_learning":profiles.ssd_learning(id)?,"playgo":profiles.playgo(id)?,
                    "reconnect":profile.0[1],"ampr":"auto","fakelib":"auto","dlc":"auto","debug":false,
                    "logging":false,"emulators_only":false,"force_playgo":false,"native_applied":false}))
            },
            "read-map"=>{
                use super::MapSource;
                let generation=data["generation"].as_u64().ok_or_else(||invalid("catalogue generation"))?;
                let force=data["force"].as_bool().ok_or_else(||invalid("explicit rebuild flag required"))?;
                self.archive_view=None;
                match data["source"].as_str(){
                    Some("network") if obj.len()==5&&generation==app.network_catalogue().generation()=>{
                        let path=data["path"].as_str().ok_or_else(||invalid("network source path"))?;
                        let ordinal=self.select_network_archive(generation,path,Some(&data["ordinal"]))?;
                        app.maintain_title_map(controller,maps,MapSource::Network(generation,ordinal),force)
                    },
                    Some("local") if obj.len()==4=>{
                        let key=data["source_key"].as_str().ok_or_else(||invalid("local source key"))?;
                        let index=self.select_local_archive(generation,key)?;
                        app.maintain_title_map(controller,maps,MapSource::Local(&index),force)
                    },
                    _=>Err(invalid("refresh source catalogue")),
                }
            },
            "stage"=>{
                let path=data["path"].as_str().ok_or_else(||invalid("catalogue path"))?;
                let generation=app.network_catalogue().generation();
                if data.get("generation").is_some_and(|v|v.as_u64()!=Some(generation)){return Err(invalid("stale network catalogue"));}
                self.archive_view=None;
                let ordinal=self.select_network_archive(generation,path,data.get("ordinal"))?;
                let rebuild=match data.get("force"){None=>false,Some(v)=>v.as_bool().ok_or_else(||invalid("force flag"))?};
                app.network_stage_metadata(controller,generation,ordinal,maps,rebuild)
            },
            "unmount-folder"=>{
                let current=self.folder.as_ref().ok_or_else(||invalid("no active folder view"))?;
                if obj.len()!=2||data["confirm"]!="unmount-read-only"||data["ticket"]!=current.ticket(){
                    return Err(invalid("refresh folder view before unmount"));
                }
                app.tick(controller)?;
                if !app.standard_actions_available(controller){return Err(invalid("unmount requires idle"));}
                folder_mount::Mount::detach(&mut self.folder)?;
                Ok(json!({"folder_view":null}))
            },
            "mount-folder"|"register-folder"=>{
                let generation=data["generation"].as_u64().ok_or_else(||invalid("local generation"))?;
                let key=data["source_key"].as_str().ok_or_else(||invalid("folder source"))?;
                let id=data["title_id"].as_str().filter(|id|valid_id(id)).ok_or_else(||invalid("title ID"))?;
                let follow=data["confirm"]=="register-folder-and-launch";
                let mount=op=="mount-folder";
                let valid=if mount{data["confirm"]=="mount-read-only"}else{follow||data["confirm"]=="register-local-folder"};
                if obj.len()!=4||!valid{return Err(invalid("confirm selected folder action"));}
                let catalogue=self.local_catalogue.as_ref().filter(|c|c["generation"].as_u64()==Some(generation))
                    .ok_or_else(||invalid("refresh local catalogue"))?;
                let row=catalogue["items"].as_array().and_then(|items|items.iter().find(|r|r["format"]=="Folder"&&
                    r["source_key"].as_str()==Some(key)&&r["title_id"].as_str()==Some(id)&&r["directory_ready"]==true))
                    .ok_or_else(||invalid("select an extracted local title directory"))?;
                let folder=Path::new(row["source_key"].as_str().ok_or_else(||invalid("source key"))?);
                if !self.local_roots.iter().any(|root|folder.starts_with(root)){return Err(invalid("folder outside configured roots"));}
                if mount{
                    app.tick(controller)?;
                    if self.stop_requested||!app.standard_actions_available(controller){return Err(invalid("folder mount requires idle"));}
                    let view=folder_mount::Mount::attach(&mut self.folder,&self.settings,folder,id)?;
                    return Ok(json!({"folder_view":view}));
                }
                let job=app.register_title_dir(controller,folder,monkey_engine_core::home_lifecycle::ApplicationId::new(id)?)?;
                let confirmed=app.status().installation.is_some_and(|s|s.generation==job&&s.settled&&s.evidence==InstallationEvidence::NotInstallingPresent);
                app.follow_installation(job,follow);
                Ok(json!({"accepted":true,"title_id":id,"installation_generation":job,"follow_up":app.follow_up_status(),"presence_confirmed":confirmed,
                    "state":if confirmed{"installed-presence-confirmed"}else{"request-accepted"},"native_mount":false}))
            },
            "install"=>{
                let generation=data["generation"].as_u64().ok_or_else(||invalid("local generation"))?;
                let key=data["source_key"].as_str().ok_or_else(||invalid("local package key"))?;
                let id=data["title_id"].as_str().filter(|id|valid_id(id)).ok_or_else(||invalid("title ID"))?;
                let follow=data["confirm"]=="install-package-and-launch";
                if obj.len()!=4||(!follow&&data["confirm"].as_str()!=Some("install-selected-package")){return Err(invalid("confirm selected package install"));}
                app.tick(controller)?;
                if !app.standard_actions_available(controller)||!app.install_recovery_ready(){
                    return Err(io::Error::new(io::ErrorKind::WouldBlock,"confirmed idle and installation recovery required"));
                }
                self.archive_view=None;
                let (library,candidate)=self.select_local_package(generation,key,id)?;
                let job=app.request_package(controller,library,library.generation(),&candidate)?;
                app.follow_installation(job,follow);
                Ok(json!({"accepted":true,"title_id":id,"installation_generation":job,"follow_up":app.follow_up_status(),"state":"request-accepted",
                    "home_registration_verified":false,"launch_ready":false}))
            },
            "launch"=>{
                let generation=data["generation"].as_u64().ok_or_else(||invalid("catalogue generation"))?;
                let source=data["source"].as_str().ok_or_else(||invalid("catalogue source"))?;
                let id=data["title_id"].as_str().filter(|id|valid_id(id)).ok_or_else(||invalid("title ID"))?;
                if obj.len()!=4||data["confirm"].as_str()!=Some("launch-installed-title"){return Err(invalid("confirm installed title launch"));}
                if !self.selected_title_exists(source,generation,id,app.network_catalogue().generation()){
                    return Err(invalid("refresh and select current title"));
                }
                app.tick(controller)?;
                if !app.standard_actions_available(controller){
                    return Err(io::Error::new(io::ErrorKind::WouldBlock,"confirmed idle required for installed-title launch"));
                }
                self.archive_view=None;
                let title=monkey_engine_core::home_lifecycle::ApplicationId::new(id)?;
                app.request_installed_launch(controller,&title)?;
                let launch=app.status().external_launch.filter(|job|job.title==title)
                    .ok_or_else(||io::Error::other("launch tracking unavailable"))?;
                Ok(json!({"accepted":true,"title_id":id,"launch_generation":launch.generation,
                    "state":"request-accepted","started_verified":false}))
            },
            "home-status"=>{
                let id=data["title_id"].as_str().filter(|id|valid_id(id)).ok_or_else(||invalid("title ID"))?;
                let id=monkey_engine_core::home_lifecycle::ApplicationId::new(id)?;
                let obs=app.observe_package_title(&id)?;
                let status=app.status();
                let home=status.home;
                let identity_matches=home.application.as_ref()==Some(&id);
                let candidates=self.catalogue.as_ref().filter(|v|v["generation"].as_u64()==Some(app.network_catalogue().generation()))
                    .and_then(|v|v["games"].as_array()).map(|rows|rows.iter()
                        .filter(|r|r["title_id"].as_str()==Some(id.as_str()))
                        .map(|r|json!({"path":r["path"],"format":r["format"],"ordinal":r["ordinal"]})).collect::<Vec<_>>());
                let (profile,playgo)=app.title_profile(id.as_str())?;
                Ok(json!({"installation":format!("{:?}",obs.installation),"foreground_match":obs.foreground_match,
                    "home_service":format!("{:?}",home.state),"registered_identity_matches":identity_matches,
                    "home_ownership":if identity_matches{format!("{:?}",home.ownership)}else{"Unknown".to_owned()},
                    "network_candidates":candidates,"reader_open":status.preview_open,
                    "engine_flags":profile.encode(),"desired_playgo":playgo,
                    "maintenance_blocked":controller.maintenance_blocked(),
                    "standard_install_available":app.standard_actions_available(controller)&&app.install_recovery_ready(),
                    "standard_launch_available":app.standard_actions_available(controller)&&obs.installation==InstallationEvidence::NotInstallingPresent,
                    "network_ownership_verified":false,"playgo_readiness_verified":false,
                    "source_switch_available":false}))
            },
            "recover-reader"=>{
                let generation=data["reader_generation"].as_u64().ok_or_else(||invalid("reader generation required"))?;
                if obj.keys().any(|k|!matches!(k.as_str(),"reader_generation"|"pause"))||self.recovery_generation!=Some(generation)||app.status().preview_generation!=generation{
                    return Err(invalid("network reader changed"));
                }
                let status=app.network_source_status().ok_or_else(||invalid("no network reader"))?;
                if data.get("pause").is_some(){
                    if data["pause"]!=true{return Err(invalid("invalid recovery pause"));}
                    self.manual_recovery=false;self.recovery_paused=true;
                    self.recovery_state("paused",true);
                    return Ok(json!({"queued":false,"recovery":self.recovery,"native_mount_repair":false}));
                }
                self.next_probe=None;
                self.manual_recovery=status.pending>0||status.missing_copies>0;
                self.recovery_paused=false;
                self.recovery_state(if self.manual_recovery{"queued"}else{"healthy"},true);
                Ok(json!({"queued":self.manual_recovery,"recovery":self.recovery,"native_mount_repair":false}))
            },
            "clear-old-cache"=>{
                if data["confirm"].as_str()!=Some("clear-old-cache"){return Err(invalid("cleanup confirmation required"));}
                let preview=data["preview"].as_bool().ok_or_else(||invalid("explicit cache preview flag required"))?;
                self.archive_view=None;
                let (count,bytes)=app.network_old_cache(controller,maps,!preview)?;
                let (pending,pending_bytes)=app.network_pending_cache(controller,maps,!preview)?;
                let (retired,map_bytes)=monkey_engine_core::application_network::retired_maps(maps,!preview)?;
                let total=bytes.checked_add(pending_bytes).and_then(|n|n.checked_add(map_bytes)).ok_or_else(||invalid("cache size overflow"))?;
                Ok(json!({"preview":preview,"eligible_bytes":if preview{total}else{0},
                    "freed_bytes":if preview{0}else{total},"count":count,"pending":pending,
                    "retired_maps":retired,"map_bytes":map_bytes,"scope":"superseded private indexes, preparations and unreferenced registered maps"}))
            },
            // Never translate installation/repair/registration into a preview,
            // or report success for a service that is not connected.
            "uninstall"|"repair"|"runtime-log"=>Err(unavailable()),
            _=>Err(invalid("unknown network operation")),
        }
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use monkey_engine_core::application_runtime::InstallationEvidence as E;
    #[test]
    fn offline_usb_keeps_ssd_and_rejoins_only_at_the_configured_path(){
        let root=std::env::temp_dir().join(format!("mm-offline-{}",std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let root=root.canonicalize().unwrap();
        let usb=root.join("usb");let ssd=root.join("ssd");
        std::fs::create_dir(&ssd).unwrap();
        let mut bytes=[0u8;0x174];bytes[..4].copy_from_slice(b"\x7fFIH");
        bytes[0x58..0x60].copy_from_slice(&0x100u64.to_le_bytes());bytes[0x100..0x104].copy_from_slice(b"\x7fCNT");
        let id=b"EP0000-PPSA12345_00-TEST000000000000";bytes[0x140..0x140+id.len()].copy_from_slice(id);
        std::fs::write(ssd.join("internal.pkg"),bytes).unwrap();
        let mut web=NetworkWeb::new(&root).unwrap();
        web.bind_local_roots(vec![ssd.clone(),usb.clone()]).unwrap();
        let first=web.local_library().unwrap();
        assert_eq!(first["offline_roots"],json!([usb]));
        assert_eq!(first["items"].as_array().unwrap().len(),1);
        assert_eq!(first["complete"],false);
        std::fs::create_dir(&usb).unwrap();
        std::fs::write(usb.join("external.FPKG"),bytes).unwrap();
        let joined=web.local_library().unwrap();
        assert_eq!(joined["items"].as_array().unwrap().len(),2);
        assert_ne!(first["generation"],joined["generation"]);
        let generation=joined["generation"].as_u64().unwrap();
        let key=usb.join("external.FPKG");
        let key=key.to_str().unwrap();
        struct Offline;
        impl ActivityProvider for Offline{
            fn complete_activity(&mut self)->io::Result<monkey_engine_core::guard::NativeActivity>{
                Ok(monkey_engine_core::guard::NativeActivity::Idle)
            }
        }
        let mut controller=Controller::new(Default::default(),monkey_engine_core::source_catalog::SourceCatalog::new(1),None).unwrap();
        let mut app=NativeApplication::<_,ArchiveSession>::new(Offline,&mut controller).unwrap();
        assert!(!app.network_catalogue().config().enabled);
        let maps=monkey_engine_core::application_network::open_maps(&root).unwrap();
        for row in joined["items"].as_array().unwrap(){
            assert_eq!(row["header_readable"],true);
            assert_eq!(row["title_id"],"PPSA12345");
            let request=json!({"source":"local","generation":generation,"title_id":row["title_id"],"source_key":row["source_key"]});
            let (code,checked)=web.dispatch(&mut app,&mut controller,&maps,"POST","/api/banana-network/check-package",
                request.to_string().as_bytes()).unwrap();
            assert_eq!(code,200,"{checked}");
            assert_eq!(checked["source"],"local");
            assert_eq!(checked["metadata_checked"],true);
            assert_eq!(checked["payload_verified"],false);
            assert!(app.status().installation.is_none());
            assert!(!app.status().preview_open);
        }
        std::fs::rename(&usb,root.join("other")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("other"),&usb).unwrap();
        let gone=web.local_library().unwrap();
        assert!(web.select_local_package(generation,key,"PPSA12345").is_err());
        assert_eq!(gone["items"].as_array().unwrap().len(),1);
        web.save_root_selection(vec![usb]).unwrap();
        assert_eq!(web.local_library().unwrap()["available"],false);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn root_selection_cannot_expand_owner_scope(){
        let root=std::env::temp_dir().join(format!("monkey-web-roots-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&root).unwrap();
        let a=root.join("a");let b=root.join("b");std::fs::create_dir(&a).unwrap();std::fs::create_dir(&b).unwrap();
        let a=a.canonicalize().unwrap();let b=b.canonicalize().unwrap();
        let mut web=NetworkWeb::new(&root).unwrap();
        web.bind_local_roots(vec![a.clone(),b.clone()]).unwrap();
        assert!(web.save_root_selection(vec![root.clone()]).is_err());
        web.save_root_selection(vec![b.clone()]).unwrap();
        let mut reopened=NetworkWeb::new(&root).unwrap();
        reopened.bind_local_roots(vec![a.clone(),b.clone()]).unwrap();
        assert_eq!(reopened.local_roots,vec![b]);
        reopened.bind_local_roots(vec![a]).unwrap();
        assert!(reopened.local_roots.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn native_presence_does_not_infer_network_ownership(){
        let catalogue=json!({"games":[{"title_id":"PPSA12345","title_name":"Example"},
            {"title_id":"PPSA12345"},{"title_id":"CUSA12345"},{"title_id":"PPSA00001"},
            {"title_id":"PPSA00002"},{"title_id":"bad"}]});
        let mut calls=0;
        let local=json!({"items":[{"title_id":"PPSA12345","name":"Local copy"},{"title_id":"PPSA99999","name":"USB only"}]});
        let v=observed_candidates(&catalogue,&local,|id|{
            calls+=1;Ok(match id{
                "PPSA12345"|"PPSA99999"=>E::NotInstallingPresent,
                "CUSA12345"=>E::Installing{raw_progress:Some(10)},
                "PPSA00001"=>E::NotInstallingAbsent,
                _=>E::Unknown,
            })
        });
        assert_eq!(calls,5);
        assert_eq!(v["network_inventory_available"],false);
        assert_eq!(v["games"].as_array().unwrap().len(),3);
        assert_eq!(v["unknown"],1);assert_eq!(v["absent"],1);
        for row in v["games"].as_array().unwrap(){assert_eq!(row["network_ownership_verified"],false);}
        assert_eq!(v["games"][1]["network_candidates"],2);
        assert_eq!(v["games"][1]["local_candidates"],1);
        assert_eq!(v["games"][2]["network_candidates"],0);
        assert_eq!(v["games"][2]["title_name"],"USB only");
    }
}
