// SPDX-License-Identifier: GPL-3.0-or-later
//! Network catalogue and ordinary archive preparation for the application owner.
//! No platform registration, mount, launch, or separate engine.
use crate::{
    bananapipe::{self,Bnp2Location,Bnp2Options,CatalogueFile},
    offline_archive::ArchiveSession,settings::Settings,
    persistent_index::NetworkGenerations,
};
use std::{io,net::{SocketAddr,SocketAddrV4,ToSocketAddrs},path::Path};

const MAX_TITLES:usize=4096;
fn invalid(message:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidInput,message)}
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct NetworkConfig{
    pub enabled:bool,pub host:String,pub port:u16,pub root:String,
    pub scan_depth:usize,pub timeout_sec:u64,pub reconnect:bool,
    pub workers:usize,pub ram_mib:usize,pub cache_limit_mib:u64,
    pub prefetch:bool,pub debug:bool,pub logging:bool,pub notifications:bool,pub playgo:bool,
}
impl Default for NetworkConfig{
    fn default()->Self{Self{enabled:false,host:String::new(),port:18773,root:String::new(),
        scan_depth:5,timeout_sec:10,reconnect:true,workers:4,ram_mib:128,cache_limit_mib:1024,prefetch:true,debug:false,logging:false,notifications:true,playgo:true}}
}
impl NetworkConfig{
    pub fn validate(&self)->io::Result<()>{
        if self.port==0||!(1..=10).contains(&self.scan_depth)||!(1..=8).contains(&self.workers)
            ||!(32..=512).contains(&self.ram_mib)||!(32..=4096).contains(&self.cache_limit_mib){
            return Err(invalid("network configuration bounds"));
        }
        self.options()?;
        if self.enabled||!self.host.is_empty(){
            if self.host.len()>253||self.host.is_empty()||!self.host.is_ascii()||
                self.host.split('.').any(|p|p.is_empty()||p.len()>63||p.starts_with('-')||p.ends_with('-')||
                    !p.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'-')){
                return Err(invalid("invalid server name"));
            }
            if let Ok(ip)=self.host.parse::<std::net::Ipv4Addr>(){
                Bnp2Location::new(SocketAddrV4::new(ip,self.port),"catalogue".into())?;
            }
        }
        if !self.root.is_empty(){
            Bnp2Location::new(SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST,self.port),self.root.clone())?;
        }
        Ok(())
    }
    /// Same versioned settings record as the host application.
    pub fn load(root:&Path)->io::Result<Option<Self>>{
        use std::{fs,io::Read};
        if !fs::symlink_metadata(root)?.is_dir(){return Err(invalid("private settings root"));}
        let path=root.join("network-settings.v1.json");
        let m=match fs::symlink_metadata(&path){
            Ok(m) if m.is_file()&&m.len()<=16384=>m,
            Ok(_)=>return Err(invalid("network settings file")),
            Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(None),
            Err(e)=>return Err(e),
        };
        let mut bytes=Vec::new();fs::File::open(path)?.take(16385).read_to_end(&mut bytes)?;
        if bytes.len()as u64!=m.len(){return Err(invalid("network settings size"));}
        let v:serde_json::Value=serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        if v.as_object().is_none_or(|o|o.len()!=2)||v.get("version").and_then(|v|v.as_u64())!=Some(1){
            return Err(invalid("network settings version"));
        }
        let s=v.get("settings").and_then(|v|v.as_object()).ok_or_else(||invalid("network settings record"))?;
        Self::from_json(&serde_json::Value::Object(s.clone())).map(Some)
    }
    pub fn from_json(value:&serde_json::Value)->io::Result<Self>{
        let s=value.as_object().ok_or_else(||invalid("network settings object"))?;
        if s.keys().any(|k|!matches!(k.as_str(),"enabled"|"host"|"port"|"root"|"scan_depth"|"timeout_sec"|"reconnect"|"workers"|"ram_mib"|"cache_limit_mib"|"prefetch"|"debug"|"logging"|"notifications"|"playgo")){return Err(invalid("network settings fields"));}
        macro_rules! field{($name:ident,$kind:ident)=>{s.get(stringify!($name)).and_then(|v|v.$kind()).ok_or_else(||invalid("network settings field"))?}}
        let config=Self{
            enabled:field!(enabled,as_bool),host:field!(host,as_str).to_owned(),
            port:u16::try_from(field!(port,as_u64)).map_err(io::Error::other)?,
            root:field!(root,as_str).to_owned(),
            scan_depth:usize::try_from(field!(scan_depth,as_u64)).map_err(io::Error::other)?,
            timeout_sec:field!(timeout_sec,as_u64),reconnect:field!(reconnect,as_bool),
            workers:usize::try_from(field!(workers,as_u64)).map_err(io::Error::other)?,
            ram_mib:usize::try_from(field!(ram_mib,as_u64)).map_err(io::Error::other)?,
            cache_limit_mib:field!(cache_limit_mib,as_u64),prefetch:field!(prefetch,as_bool),
            debug:field!(debug,as_bool),logging:field!(logging,as_bool),
            notifications:s.get("notifications").map_or(Ok(true),|v|v.as_bool().ok_or_else(||invalid("notifications")) )?,
            playgo:s.get("playgo").map_or(Ok(true),|v|v.as_bool().ok_or_else(||invalid("playgo")) )?,
        };
        config.validate()?;Ok(config)
    }
    pub fn as_json(&self)->serde_json::Value{
        serde_json::json!({"enabled":self.enabled,"host":self.host,"port":self.port,"root":self.root,
            "scan_depth":self.scan_depth,"timeout_sec":self.timeout_sec,"reconnect":self.reconnect,
            "workers":self.workers,"ram_mib":self.ram_mib,"cache_limit_mib":self.cache_limit_mib,
            "prefetch":self.prefetch,"debug":self.debug,"logging":self.logging,
            "notifications":self.notifications,"playgo":self.playgo})
    }
    pub fn save(&self,root:&Path)->io::Result<()>{
        use std::{fs,io::Write};
        self.validate()?;
        if !fs::symlink_metadata(root)?.is_dir(){return Err(invalid("private settings root"));}
        let path=root.join("network-settings.v1.json");
        match fs::symlink_metadata(&path){
            Ok(m) if !m.is_file()=>return Err(invalid("network settings destination")),
            Ok(_)=>{},Err(e) if e.kind()==io::ErrorKind::NotFound=>{},Err(e)=>return Err(e),
        }
        let record=serde_json::json!({"version":1,"settings":self.as_json()});
        let data=serde_json::to_vec(&record).map_err(io::Error::other)?;
        let nonce=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(io::Error::other)?.as_nanos();
        let pending=root.join(format!(".network-settings-{}-{nonce}.pending",std::process::id()));
        let mut options=fs::OpenOptions::new();options.create_new(true).write(true);
        #[cfg(unix)]{use std::os::unix::fs::OpenOptionsExt;options.mode(0o600);}
        let mut file=options.open(&pending)?;
        let result=(||->io::Result<()>{file.write_all(&data)?;file.sync_all()?;drop(file);fs::rename(&pending,&path)?;fs::File::open(root)?.sync_all()})();
        if result.is_err(){let _=fs::remove_file(pending);}
        result
    }
    pub fn options(&self)->io::Result<Bnp2Options>{Bnp2Options::new(self.timeout_sec,self.reconnect)}
    pub fn resolve(&self)->io::Result<SocketAddrV4>{
        self.validate()?;
        if !self.enabled{return Err(invalid("network disabled"));}
        (self.host.as_str(),self.port).to_socket_addrs()?.find_map(|a|{
            if let SocketAddr::V4(v)=a{
                if Bnp2Location::new(v,"catalogue".into()).is_ok(){return Some(v);}
            }None
        }).ok_or_else(||invalid("no private IPv4 endpoint"))
    }
}
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct Candidate{
    pub index:CatalogueFile,pub parameter:CatalogueFile,
}
// Keep package paths out of the archive ordinal and read-map namespaces.
fn package_rows(endpoint:SocketAddrV4,bytes:&[u8],scope:&str,depth:usize)
    ->io::Result<(Vec<serde_json::Value>,bool,u64)>{
    let data:serde_json::Value=serde_json::from_slice(bytes).map_err(io::Error::other)?;
    let rows=data["items"].as_array().filter(|v|v.len()<=MAX_TITLES).ok_or_else(||invalid("package count"))?;
    let mut seen=std::collections::BTreeSet::new();
    let mut out=Vec::new();
    for row in rows{
        let path=row["path"].as_str().ok_or_else(||invalid("package path"))?;
        Bnp2Location::new(endpoint,path.to_owned())?;
        let (parent,name)=path.rsplit_once('/').unwrap_or(("",path));
        if !seen.insert(path)||!matches!(name.rsplit_once('.').map(|(_,e)|e.to_ascii_lowercase()).as_deref(),Some("pkg"|"fpkg")){
            return Err(invalid("invalid or duplicate package"));
        }
        let relative=if scope.is_empty(){Some(parent)}else if parent==scope{Some("")}
            else{parent.strip_prefix(scope).and_then(|p|p.strip_prefix('/'))};
        if relative.is_none_or(|p|!p.is_empty()&&p.split('/').count()>depth){continue;}
        let size=row["size"].as_u64().ok_or_else(||invalid("package size"))?;
        let header=row["header"].as_str().filter(|v|matches!(*v,"CNT"|"FIH"|"LIH"|"unknown"))
            .ok_or_else(||invalid("package header"))?;
        let id=row["title_id"].as_str().filter(|v|matches!(header,"CNT"|"FIH")&&crate::title_profiles::valid_id(v));
        let transfer=row["transfer"].as_str().filter(|s|id.is_some()&&s.len()==64&&s.bytes().all(|b|b.is_ascii_hexdigit()));
        out.push(serde_json::json!({"path":path,"name":name,"format":"Package","title_id":id,"transfer":transfer,
            "bytes":size,"header":header,"header_readable":header!="unknown","metadata_only":true}));
    }
    Ok((out,data["truncated"].as_bool().unwrap_or(false),data["skipped"].as_u64().unwrap_or(0)))
}

/// Derive ordinary archive candidates from one validated server catalogue.
/// Metadata is not an installation or content-admission proof.
fn candidates(files:&[CatalogueFile],scope:&str,depth:usize)->io::Result<Vec<Candidate>>{
    let paths:std::collections::BTreeMap<_,_>=files.iter().map(|f|(f.path.as_str(),f)).collect();
    let mut out=Vec::new();
    for index in files{
        let (parent,name)=index.path.rsplit_once('/').unwrap_or(("",index.path.as_str()));
        if !matches!(name,"ampr_zstd.index"|"ampr_assets.index")||!(128..=512*1024*1024).contains(&index.size){continue;}
        let relative=if scope.is_empty(){Some(parent)}else if parent==scope{Some("")}
            else{parent.strip_prefix(scope).and_then(|p|p.strip_prefix('/'))};
        if relative.is_none_or(|p|!p.is_empty()&&p.split('/').count()>depth){continue;}
        let param=if parent.is_empty(){"sce_sys/param.json".to_owned()}else{format!("{parent}/sce_sys/param.json")};
        if let Some(f)=paths.get(param.as_str()){
            if !(1..=crate::title_metadata::MAX_PARAM as u64).contains(&f.size){continue;}
            if out.len()>=MAX_TITLES{return Err(invalid("network title budget"));}
            out.push(Candidate{index:index.clone(),parameter:(**f).clone()});
        }
    }
    Ok(out)
}
#[derive(Default)]
pub struct NetworkCatalogue{
    config:NetworkConfig,generation:u64,endpoint:Option<SocketAddrV4>,entries:Vec<Candidate>,files:Vec<CatalogueFile>,
}
struct PreparationOptions{
    force:bool,
    owner_limit:u64,
    network:Bnp2Options,
}
/// Probe the selected server once before opening a reader. A missing or
/// ambiguous capability must never turn an ordinary read into operation 5.
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub struct ServerLearning{pub active:bool,pub mirror:bool,pub plan:bool}
impl ServerLearning{
    pub fn from_stats(bytes:&[u8])->Self{
        let Ok(stats)=serde_json::from_slice::<serde_json::Value>(bytes)else{return Self::default();};
        let active=stats["learning"]["mode"].as_str()==Some("active");
        let mirror=active&&stats["mirror_read_v1"]==true&&stats["mirror_active"]==true;
        Self{active,mirror,plan:mirror&&stats["mirror_plan_v1"]==true}
    }
}
impl NetworkCatalogue{
    pub fn mirror_plan(&self,generation:u64,title:usize)->io::Result<Vec<(String,u64,usize)>>{
        let row=self.page(generation,title,1)?.first().ok_or_else(||invalid("missing title"))?;
        bananapipe::mirror_plan(self.endpoint.ok_or_else(||invalid("missing endpoint"))?,&row.index.path)
    }
    pub fn server_learning(&self)->ServerLearning{
        let Some(address)=self.endpoint else{return ServerLearning::default();};
        let Ok(options)=Bnp2Options::new(1,false) else{return ServerLearning::default();};
        bananapipe::server_stats(address,options).map(|b|ServerLearning::from_stats(&b)).unwrap_or_default()
    }
    pub fn config(&self)->&NetworkConfig{&self.config}
    pub fn generation(&self)->u64{self.generation}
    pub fn count(&self)->usize{self.entries.len()}
    fn invalidate(&mut self)->io::Result<()>{
        self.generation=self.generation.checked_add(1).ok_or_else(||invalid("catalogue generation exhausted"))?;
        self.endpoint=None;self.entries.clear();self.files.clear();Ok(())
    }
    pub fn configure(&mut self,config:NetworkConfig)->io::Result<()>{
        config.validate()?;if config!=self.config{self.invalidate()?;self.config=config;}Ok(())
    }
    pub fn test(&self)->io::Result<Vec<u8>>{
        let endpoint=match self.endpoint{Some(a)=>a,None=>self.config.resolve()?};
        bananapipe::server_stats(endpoint,self.config.options()?)
    }
    pub fn scan(&mut self)->io::Result<u64>{
        self.invalidate()?;
        let endpoint=self.config.resolve()?;
        let raw=bananapipe::catalogue_with_options(endpoint,self.config.options()?)?;
        let files=bananapipe::parse_catalogue(endpoint,&raw)?;
        self.entries=candidates(&files,&self.config.root,self.config.scan_depth)?;
        self.files=files;self.endpoint=Some(endpoint);Ok(self.generation)
    }
    pub fn page(&self,generation:u64,start:usize,limit:usize)->io::Result<&[Candidate]>{
        if generation!=self.generation||self.endpoint.is_none()||start>self.entries.len()||!(1..=16).contains(&limit){
            return Err(invalid("stale or invalid network page"));
        }
        Ok(&self.entries[start..self.entries.len().min(start+limit)])
    }
    /// Resolve a descriptive title ID from the selected generation only.
    /// Used for user preferences, not source admission or Home ownership.
    pub fn title_id(&self,generation:u64,ordinal:usize)->io::Result<Option<String>>{
        use crate::storage::ReadSource;
        let row=self.page(generation,ordinal,1)?.first().ok_or_else(||invalid("network title ordinal"))?;
        let endpoint=self.endpoint.ok_or_else(||invalid("network catalogue unavailable"))?;
        let mut file=bananapipe::Bnp2File::open(&Bnp2Location::new(endpoint,row.parameter.path.clone())?.with_options(self.config.options()?))?;
        if file.len()!=row.parameter.size{return Err(invalid("metadata changed; rescan"));}
        let mut bytes=vec![0;row.parameter.size as usize];file.read_exact_at(0,&mut bytes)?;file.validate_length()?;
        let meta:serde_json::Value=serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        Ok(meta["titleId"].as_str().filter(|s|crate::title_profiles::valid_id(s)).map(str::to_owned))
    }
    pub fn open_package_stream(&self,generation:u64,row:&serde_json::Value)->io::Result<bananapipe::PackageStream>{
        self.recheck_package(generation,row)?;
        let endpoint=self.endpoint.ok_or_else(||invalid("missing package endpoint"))?;
        let key=row["transfer"].as_str().ok_or_else(||invalid("server package copy disabled"))?;
        let len=row["bytes"].as_u64().ok_or_else(||invalid("missing package size"))?;
        let location=Bnp2Location::new(endpoint,key.to_owned())?.with_options(self.config.options()?);
        bananapipe::PackageStream::connect(location,len)
    }
    /// Refresh the server snapshot before comparing package metadata. A match is
    /// insufficient to admit a payload or submit a local installation.
    pub fn recheck_package(&self,generation:u64,row:&serde_json::Value)->io::Result<()>{
        if generation!=self.generation||!self.config.enabled||row["format"]!="Package"||row["metadata_only"]!=true{
            return Err(invalid("refresh network package catalogue"));
        }
        let endpoint=self.endpoint.ok_or_else(||invalid("network catalogue unavailable"))?;
        // BNP2 operation 7 returns a cached projection. Operation 1 initiates
        // the actual rescan. Do not replace the active UI catalogue in place.
        let options=self.config.options()?;
        let _=bananapipe::catalogue_with_options(endpoint,options)?;
        let bytes=bananapipe::package_catalogue(endpoint,options)?;
        let (current,_,_)=package_rows(endpoint,&bytes,&self.config.root,self.config.scan_depth)?;
        if !current.contains(row){return Err(invalid("package metadata changed or missing; rescan"));}
        Ok(())
    }
    /// RC8's catalogue projection. All identity fields are descriptive metadata,
    /// never evidence of installation or permission to launch.
    pub fn browse_json(&self)->io::Result<serde_json::Value>{
        use crate::storage::ReadSource;
        let endpoint=self.endpoint.ok_or_else(||invalid("network catalogue unavailable"))?;
        let options=self.config.options()?;
        let mut folders=std::collections::BTreeSet::new();
        let mut sizes=std::collections::BTreeMap::<&str,u64>::new();
        for f in &self.files{
            let relative=if self.config.root.is_empty(){Some(f.path.as_str())}else{
                f.path.strip_prefix(&self.config.root).and_then(|p|p.strip_prefix('/'))
            };
            if let Some((folder,_))=relative.and_then(|r|r.split_once('/')){
                folders.insert(if self.config.root.is_empty(){folder.to_owned()}else{format!("{}/{folder}",self.config.root)});
            }
            if let Some((parent,name))=f.path.rsplit_once('/'){
                if name.ends_with(".pak"){
                    let value=sizes.entry(parent).or_default();*value=value.saturating_add(f.size);
                }
            }
        }
        let mut games=Vec::new();
        for (ordinal,row) in self.entries.iter().enumerate(){
            let (parent,name)=row.index.path.rsplit_once('/').unwrap_or(("",row.index.path.as_str()));
            let format=if name=="ampr_zstd.index"{"zstd"}else{"lz4"};
            let mut item=serde_json::json!({"ordinal":ordinal,"path":parent,"name":parent.rsplit('/').next().unwrap_or(parent),
                "format":format,"packed_bytes":sizes.get(parent).copied().unwrap_or(0),
                "ownership":{"state":"unknown","detail":"Native ownership not verified"}});
            let result=(||->io::Result<serde_json::Value>{
                let mut file=bananapipe::Bnp2File::open(&Bnp2Location::new(endpoint,row.parameter.path.clone())?.with_options(options))?;
                if file.len()!=row.parameter.size{return Err(invalid("metadata changed"));}
                let mut bytes=vec![0;row.parameter.size as usize];file.read_exact_at(0,&mut bytes)?;file.validate_length()?;
                serde_json::from_slice(&bytes).map_err(io::Error::other)
            })();
            if let Ok(meta)=result{
                if let Some(id)=meta.get("titleId").and_then(|v|v.as_str()).filter(|s|crate::title_profiles::valid_id(s)){
                    item["title_id"]=serde_json::json!(id);
                }
                if let Some(name)=meta.get("titleName").and_then(|v|v.as_str()).or_else(||meta.pointer("/localizedParameters/en-US/titleName").and_then(|v|v.as_str())).filter(|s|s.len()<=256){
                    item["title_name"]=serde_json::json!(name);
                }
                if let Some(version)=meta.get("contentVersion").and_then(|v|v.as_str()).filter(|s|s.len()<=64){
                    item["version"]=serde_json::json!(version);
                }
            }else{item["identity_error"]=serde_json::json!("Remote title metadata unavailable");}
            games.push(item);
        }
        // A missing extension, timeout or malformed package reply cannot invalidate
        // working archive discovery on older servers.
        let mut package_status="unavailable";
        let mut skipped=0;
        let mut server_version=None;
        if let Ok(raw)=bananapipe::server_stats(endpoint,Bnp2Options::new(1,false)?){
            if let Ok(stats)=serde_json::from_slice::<serde_json::Value>(&raw){
                server_version=stats["network_server_version"].as_str().filter(|v|v.len()<=40).map(str::to_owned);
                if stats["package_catalogue_v1"]==true{
                    if let Ok((rows,truncated,n))=bananapipe::package_catalogue(endpoint,options)
                        .and_then(|bytes|package_rows(endpoint,&bytes,&self.config.root,self.config.scan_depth)){
                        package_status=if truncated{"truncated"}else{"available"};
                        skipped=n;
                        for row in rows{
                            if let Some(path)=row["path"].as_str(){
                                let relative=if self.config.root.is_empty(){path}else{&path[self.config.root.len()+1..]};
                                if let Some((folder,_))=relative.split_once('/'){
                                    folders.insert(if self.config.root.is_empty(){folder.to_owned()}else{format!("{}/{folder}",self.config.root)});
                                }
                            }
                            games.push(row);
                        }
                    }
                }else{package_status="unsupported";}
            }
        }
        Ok(serde_json::json!({"games":games,"folders":folders,"root":self.config.root,"launch_ready":false,
            "package_catalogue":package_status,"packages_skipped":skipped,"server_version":server_version,
            "generation":self.generation}))
    }
    /// Verify and stage only the private immutable index and catalogue.
    /// No selected member, source write, native installation or launch.
    pub fn stage_metadata(&self,generation:u64,title:usize,maps:&NetworkGenerations)->io::Result<ArchiveSession>{
        self.stage_metadata_with_options(generation,title,maps,self.config.options()?)
    }
    fn stage_metadata_with_options(&self,generation:u64,title:usize,maps:&NetworkGenerations,options:Bnp2Options)->io::Result<ArchiveSession>{
        let row=self.page(generation,title,1)?.first().ok_or_else(||invalid("network title ordinal"))?;
        let endpoint=self.endpoint.ok_or_else(||invalid("network catalogue unavailable"))?;
        let mut session=ArchiveSession::open_network_with_options(endpoint,&row.index.path,maps.indexes(),options)?;
        if session.summary().index_bytes!=row.index.size{return Err(invalid("network index changed; rescan"));}
        session.prepare_disk_catalogue(maps.indexes(),250_000,4_000_000)?;
        maps.record(endpoint,&row.index.path,session.network_index().ok_or_else(||invalid("missing staged index"))?)?;
        Ok(session)
    }
    /// Prepare a complete selected source's ordinary loose files and checked
    /// archive geometry. The immutable packed volumes stay at the source.
    pub fn prepare_source_cache(&self,generation:u64,title:usize,maps:&NetworkGenerations,
        force:bool,owner_limit:u64,gate:impl FnMut()->io::Result<()>)->io::Result<serde_json::Value>{
        self.prepare_source_cache_session(generation,title,maps,
            PreparationOptions{force,owner_limit,network:self.config.options()?},gate).map(|(_,result)|result)
    }
    fn prepare_source_cache_session(&self,generation:u64,title:usize,maps:&NetworkGenerations,
        preparation:PreparationOptions,mut gate:impl FnMut()->io::Result<()>)->io::Result<(ArchiveSession,serde_json::Value)>{
        let PreparationOptions{force,owner_limit,network:options}=preparation;
        let row=self.page(generation,title,1)?.first().ok_or_else(||invalid("network title ordinal"))?;
        let parent=row.index.path.rsplit_once('/').map_or("",|(p,_)|p);
        // A nested title would make ownership of its ordinary files ambiguous.
        if self.entries.iter().any(|other|{
            let p=other.index.path.rsplit_once('/').map_or("",|(p,_)|p);
            p!=parent&&(parent.is_empty()||p.strip_prefix(parent).is_some_and(|s|s.starts_with('/')))
        }){return Err(invalid("nested titles; select a distinct source root"));}
        let limit=(self.config.cache_limit_mib*1024*1024).min(owner_limit);
        if row.index.size>limit{return Err(invalid("archive index exceeds preparation cache limit"));}
        gate()?;
        let session=self.stage_metadata_with_options(generation,title,maps,options)?;
        let staged=session.network_index().ok_or_else(||invalid("missing staged index"))?;
        let identity=session.title_identity().ok_or_else(||invalid("missing title geometry"))?;
        // Check the entire archive's volume lengths and headers, not only one selected member.
        let layout=session.title_layout(&staged.path)?;
        let volumes=layout.volume_paths().map(|p|p.to_str().map(str::to_owned).ok_or_else(||invalid("volume path encoding")))
            .collect::<io::Result<std::collections::BTreeSet<_>>>()?;
        gate()?;
        let endpoint=self.endpoint.ok_or_else(||invalid("network catalogue unavailable"))?;
        let mut result=crate::network_preparation::stage(maps,endpoint,options,parent,&self.files,&volumes,
            identity.index,staged.bytes,limit,force,gate)?;
        result["index_verified"]=serde_json::json!(true);
        result["index_reused"]=serde_json::json!(staged.reused);
        result["catalogue_verified"]=serde_json::json!(true);
        result["volume_layout_checked"]=serde_json::json!(true);
        result["volumes"]=serde_json::json!(layout.volume_count());
        result["rebuilt"]=serde_json::json!(force);
        result["payload_verified"]=serde_json::json!(false);
        result["launch_ready"]=serde_json::json!(false);
        Ok((session,result))
    }
    /// Open one complete ordinary title reader from an actual current
    /// preparation, with a durable title-wide map and admitted source handles.
    /// This does not publish an executable or a native filesystem mount.
    pub fn prepare_title_mount(&self,generation:u64,title:usize,maps:&NetworkGenerations,
        settings:Settings,reconnect:bool,mut gate:impl FnMut()->io::Result<()>)->io::Result<(ArchiveSession,serde_json::Value)>{
        let row=self.page(generation,title,1)?.first().ok_or_else(||invalid("network title ordinal"))?;
        let parent=row.index.path.rsplit_once('/').map_or("",|(p,_)|p);
        let options=Bnp2Options::new(self.config.timeout_sec,self.config.reconnect&&reconnect)?;
        let (mut session,mut result)=self.prepare_source_cache_session(generation,title,maps,
            PreparationOptions{force:false,owner_limit:settings.disk_bytes,network:options},&mut gate)?;
        let prep=result["preparation_generation"].as_str().ok_or_else(||invalid("source preparation generation missing"))?;
        let identity=session.title_identity().ok_or_else(||invalid("title identity missing"))?;
        let endpoint=self.endpoint.ok_or_else(||invalid("network catalogue unavailable"))?;
        let assets=crate::network_preparation::prepared_assets(maps,endpoint,parent,identity.index,prep)?;
        let root=maps.shared_title_map_root()?;
        session.prepare_title_mount(&root,assets,settings,gate)?;
        crate::title_read_map::bind(&root,identity.index,&format!("network:{endpoint}/{}",row.index.path))?;
        result["reader_open"]=serde_json::json!(true);
        result["reader_files"]=serde_json::json!(session.mounted_title_files());
        result["source_bytes_admitted"]=serde_json::json!(true);
        result["verified_read_map_ready"]=serde_json::json!(true);
        result["native_mount"]=serde_json::json!(false);
        Ok((session,result))
    }
    /// Prepare a selected ordinary member through the existing verified reader.
    /// Expected digests are supplied independently by the application owner.
    /// A failed stage leaves the caller's existing preview untouched.
    // Keep the explicit owner-supplied admission inputs at this API boundary.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare(&self,generation:u64,title:usize,member:u64,maps:&NetworkGenerations,
        expected:&std::collections::BTreeMap<u32,crate::disk_cache::Key>,
        replicas:&std::collections::BTreeMap<u32,Vec<crate::storage::CopyEndpoint>>,
        settings:Settings,limits:(usize,usize,usize))->io::Result<ArchiveSession>{
        self.prepare_with_reconnect(generation,title,member,maps,expected,replicas,settings,limits,self.config.reconnect)
    }
    // Same explicit admission contract plus a per-session reconnect preference.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_with_reconnect(&self,generation:u64,title:usize,member:u64,maps:&NetworkGenerations,
        expected:&std::collections::BTreeMap<u32,crate::disk_cache::Key>,
        replicas:&std::collections::BTreeMap<u32,Vec<crate::storage::CopyEndpoint>>,
        settings:Settings,limits:(usize,usize,usize),reconnect:bool)->io::Result<ArchiveSession>{
        let row=self.page(generation,title,1)?.first().ok_or_else(||invalid("network title ordinal"))?;
        let endpoint=self.endpoint.ok_or_else(||invalid("network catalogue unavailable"))?;
        let options=Bnp2Options::new(self.config.timeout_sec,self.config.reconnect&&reconnect)?;
        let mut session=ArchiveSession::open_network_with_options(endpoint,&row.index.path,maps.indexes(),options)?;
        if session.summary().index_bytes!=row.index.size{return Err(invalid("network index changed; rescan"));}
        session.prepare_disk_catalogue(maps.indexes(),limits.0,limits.1)?;
        if session.select(member,limits.2)?.entry.packed{
            session.initialize_selected(expected,replicas,settings,limits.2).map_err(io::Error::other)?;
        }else{session.initialize_selected_loose()?;}
        maps.record(endpoint,&row.index.path,session.network_index().ok_or_else(||invalid("missing staged index"))?)?;
        Ok(session)
    }
}
/// Open the same title map and reader from an owner-selected local archive.
/// Network and local sources use the same persistent map namespace.
pub fn prepare_local_title_mount(index:&Path,maps:&NetworkGenerations,settings:Settings,
    mut gate:impl FnMut()->io::Result<()>)->io::Result<(ArchiveSession,String)>{
    let index=index.canonicalize()?;
    let parent=index.parent().ok_or_else(||invalid("local title root"))?;
    let meta:serde_json::Value=serde_json::from_slice(&crate::title_metadata::param(parent)?).map_err(io::Error::other)?;
    let id=meta["titleId"].as_str().filter(|id|crate::title_profiles::valid_id(id)).ok_or_else(||invalid("local title identity"))?.to_owned();
    gate()?;
    let mut session=ArchiveSession::open(&index)?;
    session.prepare_catalogue(250_000,crate::extent_inventory::MAX_EXTENTS)?;
    let layout=session.title_layout(&index)?;
    let assets=crate::title_read_map::local_assets(&index,&layout)?;
    let root=maps.shared_title_map_root()?;
    session.prepare_title_mount(&root,assets,settings,gate)?;
    bind_local_map(&session,maps,&index)?;
    Ok((session,id))
}
/// Reclaim checked superseded source-preparation generations only.
pub fn maintain_source_preparation(maps:&NetworkGenerations,clear:bool)->io::Result<(usize,u64)>{
    crate::network_preparation::maintain(maps,clear)
}
/// Open the private map owner once for the lifetime of the application.
pub fn open_maps(root:&Path)->io::Result<NetworkGenerations>{NetworkGenerations::open(root)}

pub fn bind_local_map(session:&ArchiveSession,maps:&NetworkGenerations,index:&Path)->io::Result<()>{
    let id=session.title_identity().ok_or_else(||invalid("missing title identity"))?;
    crate::title_read_map::bind(&maps.shared_title_map_root()?,id.index,&local_key(index)?)
}
fn local_key(path:&Path)->io::Result<String>{
    let path=path.canonicalize()?;
    Ok(format!("local:{}",path.to_str().ok_or_else(||invalid("local index path"))?))
}
pub fn maintain_local_map(index:&Path,maps:&NetworkGenerations,controller:&mut crate::controller::Controller<'_>,
    rebuild:bool,gate:impl FnMut(&mut crate::controller::Controller<'_>)->io::Result<()>)->io::Result<serde_json::Value>{
    crate::title_read_map::maintain(&maps.shared_title_map_root()?,index,&local_key(index)?,controller,rebuild,gate)
}
impl NetworkCatalogue{
    pub fn maintain_map(&self,generation:u64,title:usize,maps:&NetworkGenerations,controller:&mut crate::controller::Controller<'_>,
        rebuild:bool,gate:impl FnMut(&mut crate::controller::Controller<'_>)->io::Result<()>)->io::Result<serde_json::Value>{
        use crate::storage::ReadSource;
        let row=self.page(generation,title,1)?.first().ok_or_else(||invalid("network title ordinal"))?;
        let endpoint=self.endpoint.ok_or_else(||invalid("network catalogue unavailable"))?;
        let mut file=bananapipe::Bnp2File::open(&Bnp2Location::new(endpoint,row.index.path.clone())?.with_options(self.config.options()?))?;
        if file.len()!=row.index.size||!(128..=512*1024*1024).contains(&file.len()){return Err(invalid("network index changed; rescan"));}
        let key=file.sha256()?;
        let (_,index)=crate::persistent_index::stage_verified(&mut file,maps.indexes(),key)?;
        maps.track_check(&index)?;
        crate::title_read_map::maintain(&maps.shared_title_map_root()?,&index.path,&format!("network:{endpoint}/{}",row.index.path),controller,rebuild,gate)
    }
}
pub fn retired_maps(maps:&NetworkGenerations,clear:bool)->io::Result<(usize,u64)>{
    crate::title_read_map::retired(&maps.shared_title_map_root()?,clear)
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn settings_roundtrip_preserves_host_format(){
        let root=std::env::temp_dir().join(format!("network-settings-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&root).unwrap();
        assert_eq!(NetworkConfig::load(&root).unwrap(),None);
        let c=NetworkConfig{enabled:true,host:"fileserver.local".into(),workers:2,logging:true,..Default::default()};
        c.save(&root).unwrap();assert_eq!(NetworkConfig::load(&root).unwrap(),Some(c));
        std::fs::write(root.join("network-settings.v1.json"),b"{}").unwrap();
        assert!(NetworkConfig::load(&root).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn package_catalogue_is_scoped_and_never_grants_archive_access(){
        let endpoint="127.0.0.1:18773".parse().unwrap();
        let data=br#"{"items":[
            {"path":"A/one.pkg","size":100,"header":"CNT","title_id":"PPSA12345","ordinal":0},
            {"path":"A/Patch.FPKG","size":20,"header":"LIH","title_id":"PPSA12345"},
            {"path":"AA/no.pkg","size":100,"header":"CNT"},
            {"path":"A/b/c/deep.pkg","size":100,"header":"CNT"}
        ],"truncated":true,"skipped":1}"#;
        let (rows,partial,n)=package_rows(endpoint,data,"A",1).unwrap();
        assert!(partial);
        assert_eq!((rows.len(),n),(2,1));
        assert!(rows[0].get("ordinal").is_none());
        assert_eq!(rows[0]["title_id"],"PPSA12345");
        assert!(rows[1]["title_id"].is_null());
        for path in ["../bad.pkg","A/file.pak","/file.pkg","A//file.fpkg"]{
            let row=serde_json::json!({"path":path,"size":100,"header":"CNT"});
            let bad=serde_json::json!({"items":[row]}).to_string();
            assert!(package_rows(endpoint,bad.as_bytes(),"",5).is_err());
        }
    }

    #[test]
    fn bounded_settings_and_scoped_catalogue(){
        let mut c=NetworkConfig{enabled:true,host:"192.168.1.5".into(),..Default::default()};
        assert!(c.validate().is_ok());
        c.host="8.8.8.8".into();assert!(c.validate().is_err());
        c.host="fileserver.local".into();assert!(c.validate().is_ok());
        c.workers=9;assert!(c.validate().is_err());
        let addr="127.0.0.1:18773".parse().unwrap();
        let data=br#"[{"path":"Games/A/ampr_zstd.index","size":128},{"path":"Games/A/sce_sys/param.json","size":32},{"path":"Games/B/C/ampr_assets.index","size":128},{"path":"Games/B/C/sce_sys/param.json","size":32},{"path":"GamesExtra/ampr_zstd.index","size":128},{"path":"GamesExtra/sce_sys/param.json","size":32}]"#;
        let files=bananapipe::parse_catalogue(addr,data).unwrap();
        assert_eq!(candidates(&files,"Games",1).unwrap().len(),1);
        assert_eq!(candidates(&files,"Games",2).unwrap().len(),2);
        let mut cat=NetworkCatalogue::default();
        cat.configure(NetworkConfig::default()).unwrap();
        assert!(cat.page(0,0,1).is_err());
        assert!(cat.scan().is_err());assert!(cat.page(cat.generation(),0,1).is_err());
    }
}
