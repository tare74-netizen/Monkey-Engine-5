// SPDX-License-Identifier: GPL-3.0-or-later
//! Staging and initialization for ordinary verified host datasets.
//! One Controller and one optional private cache owner. No platform lifecycle,
//! executable preparation or archive-specific runtime adapter.
use crate::{
    banana_maintenance::CacheLock,
    controller::{Controller,Error,MaintenanceReport,MaintenanceStep,Request,Status},
    layered_cache::LayeredCache,
    mounted_file::MountedFile,
    prepared_file::{FileManifest,PreparedFile},
    multivolume_manifest::MultiVolumeManifest,
    prepared_volumes::PreparedVolumes,
    settings::Settings,
    source_catalog::{SourceCatalog,SourceKind,SourceStatus},
    storage::{CopyEndpoint,CopyMode,CopyRefresh,ReadSource},
    worker_pool::SharedBytes,
};
use std::{collections::BTreeMap,io,path::{Path,PathBuf}};

#[derive(Debug,Clone)]
pub struct PrivateCacheConfig{
    /// An existing private BananaCache directory initialized by its owner.
    pub root:PathBuf,
    pub promotion_bytes:usize,
}

#[derive(Debug,Clone)]
pub struct RuntimeInitConfig{
    pub settings_path:Option<PathBuf>,
    pub settings:Settings,
    pub max_sources:usize,
    pub cache:Option<PrivateCacheConfig>,
    pub learning_capacity:Option<(usize,u64)>,
    pub ram_tiers:Option<(usize,usize)>,
}
impl Default for RuntimeInitConfig{
    fn default()->Self{
        Self{settings_path:None,settings:Settings::default(),max_sources:64,
            cache:None,learning_capacity:None,ram_tiers:None}
    }
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum RegisteredSourceKind{LocalFile,PreparedFile}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct RegisteredSourceInfo{
    pub id:String,
    pub logical_bytes:u64,
    pub kind:RegisteredSourceKind,
}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct PreparedStatus{
    pub mode:CopyMode,
    pub blocks:usize,
    pub rejected_candidates:usize,
    pub pending_candidates:usize,
}
#[derive(Debug,Clone,PartialEq,Eq)]
pub enum IdleStep{Deferred,Cache(MaintenanceStep),Source{id:String,step:CopyRefresh},NoSources}
fn invalid(message:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidInput,message)}
fn missing()->Error{Error::Io(io::Error::new(io::ErrorKind::NotFound,"unregistered ordinary dataset"))}
fn validate_id(id:&str)->io::Result<()>{
    if id.trim().is_empty()||id.len()>128||id.contains(['/','\\'])||id.chars().any(char::is_control){
        return Err(invalid("invalid source identifier"));
    }
    Ok(())
}
pub struct EngineRegistry{
    settings:Settings,
    settings_path:Option<PathBuf>,
    max_sources:usize,
    sources:SourceCatalog<'static>,
    entries:BTreeMap<String,RegisteredSourceInfo>,
    prepared:BTreeMap<String,PreparedFile>,
    multi:BTreeMap<String,PreparedVolumes>,
    cache:Option<PrivateCacheConfig>,
    learning_capacity:Option<(usize,u64)>,
    ram_tiers:Option<(usize,usize)>,
}
impl EngineRegistry{
    pub fn initialize(config:RuntimeInitConfig)->io::Result<Self>{
        let settings=match &config.settings_path{
            Some(path)=>match std::fs::symlink_metadata(path){
                Ok(_)=>Settings::load(path)?,
                Err(e) if e.kind()==io::ErrorKind::NotFound=>config.settings,
                Err(e)=>return Err(e),
            },
            None=>config.settings,
        }.validate()?;
        if !(1..=4096).contains(&config.max_sources){
            return Err(invalid("source limit"));
        }
        if config.learning_capacity.is_some_and(|(n,us)|!(1..=65536).contains(&n)||us==0){
            return Err(invalid("learning bounds"));
        }
        let promotion=config.cache.as_ref().map_or(0,|c|c.promotion_bytes);
        let (packed,decoded)=config.ram_tiers.unwrap_or((0,0));
        if packed.checked_add(decoded).and_then(|n|n.checked_add(promotion))
            .is_none_or(|n|n>settings.memory_bytes){
            return Err(invalid("combined cache memory budget"));
        }
        Ok(Self{settings,settings_path:config.settings_path,max_sources:config.max_sources,
            sources:SourceCatalog::new(config.max_sources),entries:BTreeMap::new(),
            prepared:BTreeMap::new(),multi:BTreeMap::new(),cache:config.cache,learning_capacity:config.learning_capacity,
            ram_tiers:config.ram_tiers})
    }
    pub fn settings(&self)->Settings{self.settings}
    pub fn registered_count(&self)->usize{self.entries.len()}
    pub fn registered_sources(&self)->&BTreeMap<String,RegisteredSourceInfo>{&self.entries}
    pub fn persist_initial_settings(&self)->io::Result<bool>{
        let Some(path)=&self.settings_path else{return Ok(false);};
        match self.settings.create(path){
            Ok(())=>Ok(true),
            Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>{
                Settings::load(path)?;
                Ok(false)
            }
            Err(e)=>Err(e),
        }
    }
    fn check_slot(&self,id:&str)->io::Result<()>{
        validate_id(id)?;
        if self.entries.contains_key(id){
            return Err(io::Error::new(io::ErrorKind::AlreadyExists,"duplicate dataset identifier"));
        }
        if self.entries.len()>=self.max_sources{return Err(invalid("source limit"));}
        Ok(())
    }
    pub fn register_local_file(&mut self,id:&str,path:&Path)->io::Result<RegisteredSourceInfo>{
        self.check_slot(id)?;
        let source=MountedFile::open(path)?;
        let info=RegisteredSourceInfo{id:id.to_owned(),logical_bytes:source.len(),kind:RegisteredSourceKind::LocalFile};
        self.sources.register(id.to_owned(),SourceKind::Local,source)?;
        self.entries.insert(id.to_owned(),info.clone());
        Ok(info)
    }
    /// Register an independently supplied manifest. Does not infer trust from
    /// a filename, format checksum, source count or archive metadata.
    pub fn register_prepared_file(&mut self,id:&str,paths:&[PathBuf],manifest:FileManifest,
        record_budget:usize)->Result<RegisteredSourceInfo,Error>{
        self.check_slot(id)?;
        let prepared=PreparedFile::prepare(paths,manifest,self.settings,record_budget)?;
        let info=RegisteredSourceInfo{id:id.to_owned(),logical_bytes:prepared.len(),
            kind:RegisteredSourceKind::PreparedFile};
        self.prepared.insert(id.to_owned(),prepared);
        self.entries.insert(id.to_owned(),info.clone());
        Ok(info)
    }
    /// Register explicit local and BNP2 replicas through the same Controller.
    pub fn register_prepared_copies(&mut self,id:&str,endpoints:&[CopyEndpoint],manifest:FileManifest,
        record_budget:usize)->Result<RegisteredSourceInfo,Error>{
        self.check_slot(id)?;
        let prepared=PreparedFile::prepare_mixed(endpoints,manifest,self.settings,record_budget)?;
        let info=RegisteredSourceInfo{id:id.to_owned(),logical_bytes:prepared.len(),
            kind:RegisteredSourceKind::PreparedFile};
        self.prepared.insert(id.to_owned(),prepared);
        self.entries.insert(id.to_owned(),info.clone());
        Ok(info)
    }
    /// Register a generic immutable multi-volume dataset with explicit
    /// independently verified map and candidate endpoints.
    pub fn register_prepared_volumes(&mut self,id:&str,endpoints:&BTreeMap<u32,Vec<CopyEndpoint>>,
        manifest:MultiVolumeManifest,record_budget:usize)->Result<RegisteredSourceInfo,Error>{
        self.check_slot(id)?;
        let prepared=PreparedVolumes::prepare(endpoints,manifest,self.settings,record_budget)?;
        let info=RegisteredSourceInfo{id:id.to_owned(),logical_bytes:prepared.len(),
            kind:RegisteredSourceKind::PreparedFile};
        self.multi.insert(id.to_owned(),prepared);
        self.entries.insert(id.to_owned(),info.clone());
        Ok(info)
    }
    /// Activate the ordinary-data controller. Existing private cache and ledger
    /// are opened under the same exclusive lock as the maintenance utility.
    /// No implicit cache creation, ledger resets or maintenance writes.
    pub fn build_controller(self)->Result<InitializedController,Error>{
        let (persistent,lock)=match self.cache{
            Some(cfg)=>{
                let lock=CacheLock::take(&cfg.root)?;
                if lock.capacity()?>self.settings.disk_bytes{return Err(Error::Budget);}
                let (disk,ledger)=lock.open_parts(self.settings.max_block_bytes)?;
                let cache=LayeredCache::new(disk,cfg.promotion_bytes,self.settings.memory_entries);
                (Some((cache,ledger)),Some(lock))
            }
            None=>(None,None),
        };
        let mut controller=Controller::new(self.settings,self.sources,persistent)?;
        if let Some((packed,decoded))=self.ram_tiers{controller.enable_ram_tiers(packed,decoded)?;}
        if let Some((entries,slow_us))=self.learning_capacity{controller.enable_learning(entries,slow_us)?;}
        Ok(InitializedController{settings:self.settings,entries:self.entries,prepared:self.prepared,multi:self.multi,
            controller,idle_cursor:None,idle_cache_turn:true,_cache_lock:lock})
    }
}
pub struct InitializedController{
    settings:Settings,
    entries:BTreeMap<String,RegisteredSourceInfo>,
    prepared:BTreeMap<String,PreparedFile>,
    multi:BTreeMap<String,PreparedVolumes>,
    controller:Controller<'static>,
    idle_cursor:Option<String>,
    idle_cache_turn:bool,
    // Fields drop in declaration order: close controller before releasing lock.
    _cache_lock:Option<CacheLock>,
}
impl InitializedController{
    pub fn settings(&self)->Settings{self.settings}
    pub fn registered_sources(&self)->&BTreeMap<String,RegisteredSourceInfo>{&self.entries}
    pub fn status(&self)->Status{self.controller.status()}
    pub fn source_status(&self,id:&str)->Option<SourceStatus>{self.controller.source_status(id)}
    pub fn prepared_status(&self,id:&str)->Option<PreparedStatus>{
        self.prepared.get(id).map(|p|PreparedStatus{mode:p.mode(),blocks:p.block_count(),
            rejected_candidates:p.rejected().len(),pending_candidates:p.pending_copies()})
            .or_else(||self.multi.get(id).map(|p|PreparedStatus{mode:p.mode(),blocks:p.block_count(),
                rejected_candidates:p.rejected_count(),pending_candidates:p.pending_count()}))
    }
    pub fn read_batch(&mut self,id:&str,requests:&[Request],pressure:bool)->Result<Vec<SharedBytes>,Error>{
        if self.entries.get(id).is_none_or(|i|i.kind!=RegisteredSourceKind::LocalFile){return Err(missing());}
        self.controller.read_batch(id,requests,pressure)
    }
    pub fn read_prepared(&mut self,id:&str,offset:u64,length:usize,pressure:bool)->Result<Vec<u8>,Error>{
        if let Some(p)=self.prepared.get_mut(id){return p.read(&mut self.controller,offset,length,pressure);}
        self.multi.get_mut(id).ok_or_else(missing)?.read(&mut self.controller,offset,length,pressure)
    }
    pub fn set_native_activity(&mut self,activity:crate::guard::NativeActivity){self.controller.set_native_activity(activity);}
    pub fn sync_home_lifecycle<S:crate::home_lifecycle::HomeService>(&mut self,home:&crate::home_lifecycle::HomeLifecycle<S>){self.controller.sync_home_lifecycle(home);}
    pub fn set_workload(&mut self,busy:bool,pressure:bool){self.controller.set_workload(busy,pressure);}
    pub fn maintenance_step(&mut self,remove_corrupt:bool)->Result<MaintenanceStep,Error>{
        self.controller.maintenance_step(remove_corrupt)
    }
    pub fn maintenance_report(&self)->MaintenanceReport{self.controller.maintenance_report()}
    pub fn set_maintenance_paused(&mut self,paused:bool){self.controller.set_maintenance_paused(paused);}
    /// Reopen explicit ordinary-file handles only while idle. Mode reports
    /// open handles, not a fresh whole-file verification.
    pub fn reconnect_prepared(&mut self,id:&str)->Result<CopyMode,Error>{
        let s=self.controller.status();
        if s.foreground_busy||s.resource_pressure||s.maintenance_paused{
            return Err(Error::Io(io::Error::new(io::ErrorKind::WouldBlock,"foreground work or maintenance pause")));
        }
        Ok(self.prepared.get_mut(id).ok_or_else(missing)?.reconnect())
    }
    /// Queue a caller-selected ordinary replica. The actual verification is
    /// driven by the idle scheduler; this operation performs no I/O.
    pub fn queue_prepared_copy(&mut self,id:&str,endpoint:CopyEndpoint)->Result<bool,Error>{
        Ok(self.prepared.get_mut(id).ok_or_else(missing)?.queue_copy(endpoint)?)
    }
    /// One cooperative idle step: alternate cache maintenance and source
    /// verification, round-robin across prepared datasets. No background
    /// thread competes with the Controller. The owner calls this only when idle.
    pub fn idle_step(&mut self,remove_corrupt:bool)->Result<IdleStep,Error>{
        let s=self.controller.status();
        if s.foreground_busy||s.resource_pressure||s.maintenance_paused{return Ok(IdleStep::Deferred);}
        let cache_turn=self.idle_cache_turn;
        self.idle_cache_turn = !self.idle_cache_turn;
        if cache_turn&&s.cache.is_some(){
            return Ok(IdleStep::Cache(self.controller.maintenance_step(remove_corrupt)?));
        }
        use std::ops::Bound::{Excluded,Unbounded};
        let next_file=self.idle_cursor.as_ref().and_then(|last|self.prepared.range((Excluded(last.clone()),Unbounded)).next()).map(|(id,_)|id);
        let next_multi=self.idle_cursor.as_ref().and_then(|last|self.multi.range((Excluded(last.clone()),Unbounded)).next()).map(|(id,_)|id);
        let id=next_file.into_iter().chain(next_multi).min()
            .or_else(||self.prepared.keys().next().into_iter().chain(self.multi.keys().next()).min()).cloned();
        if let Some(id)=id{
            self.idle_cursor=Some(id.clone());
            let step=if let Some(p)=self.prepared.get_mut(&id){p.refresh_copy_step()}
                else{self.multi.get_mut(&id).ok_or_else(missing)?.refresh_step()};
            return Ok(IdleStep::Source{id,step});
        }
        if s.cache.is_some(){return Ok(IdleStep::Cache(self.controller.maintenance_step(remove_corrupt)?));}
        Ok(IdleStep::NoSources)
    }
    /// Versioned, aggregate-only telemetry for an external owner to consume.
    /// No identifiers, paths, network requests or background activity.
    pub fn telemetry_json(&self)->String{
        let s=self.controller.status();
        let m=self.maintenance_report();
        let cache=s.cache.map_or("null".to_owned(),|c|format!(
            "{{\"disk_bytes\":{},\"remaining_capacity\":{},\"remaining_write_budget\":{},\"memory_hits\":{},\"disk_hits\":{},\"misses\":{},\"errors\":{}}}",
            c.disk_bytes,c.remaining_capacity,c.remaining_write_budget,c.reads.memory_hits,c.reads.disk_hits,c.reads.misses,c.reads.errors));
        let learning=s.learning.map_or("null".to_owned(),|l|format!(
            "{{\"tracked_entries\":{},\"reads\":{},\"slow_reads\":{},\"total_wait_us\":{},\"slow_threshold_us\":{},\"dropped_observations\":{}}}",
            l.tracked_entries,l.reads,l.slow_reads,l.total_wait_us,l.slow_threshold_us,l.dropped_observations));
        let budget=s.remaining_write_budget.map_or("null".to_owned(),|n|n.to_string());
        format!("{{\"schema\":\"monkey-engine-telemetry-1\",\"busy\":{},\"pressure\":{},\"paused\":{},\"remaining_write_budget\":{budget},\"cache\":{cache},\"learning\":{learning},\"maintenance\":{{\"healthy\":{},\"skipped\":{},\"corrupt\":{},\"removed\":{},\"deferred\":{},\"passes\":{}}}}}",
            s.foreground_busy,s.resource_pressure,s.maintenance_paused,m.healthy,m.skipped,m.corrupt,m.removed,m.deferred,m.passes)
    }
    /// Live engine state for a user interface. No I/O. Contains no file paths.
    pub fn status_json(&self)->String{
        let s=self.controller.status();
        let m=self.maintenance_report();
        let sources:Vec<String>=self.entries.values().map(|e|{
            let id=e.id.replace('"',"\\\"");
            let detail=match self.prepared.get(&e.id){
                Some(p)=>{
                    let copies:Vec<String>=p.copy_available().iter().zip(p.copy_statistics()).map(|(a,c)|
                        format!("{{\"available\":{a},\"verified_bytes\":{},\"failed_ranges\":{}}}",
                            c.verified_bytes,c.failed_ranges)).collect();
                    format!("\"kind\":\"prepared\",\"mode\":\"{:?}\",\"blocks\":{},\"pending_candidates\":{},\"copies\":[{}]",
                        p.mode(),p.block_count(),p.pending_copies(),copies.join(","))
                }
                None=>if let Some(p)=self.multi.get(&e.id){
                    let volumes:Vec<_>=p.volume_modes().iter().map(|(id,mode)|
                        format!("{{\"id\":{id},\"mode\":\"{mode:?}\"}}")).collect();
                    format!("\"kind\":\"prepared_volumes\",\"mode\":\"{:?}\",\"blocks\":{},\"pending_candidates\":{},\"volumes\":[{}]",
                        p.mode(),p.block_count(),p.pending_count(),volumes.join(","))
                }else{"\"kind\":\"local\"".to_owned()},
            };
            format!("{{\"id\":\"{id}\",\"logical_bytes\":{},{detail}}}",e.logical_bytes)
        }).collect();
        let budget=s.remaining_write_budget.map_or("null".to_owned(),|n|n.to_string());
        let disk=s.cache.map_or("null".to_owned(),|c|c.disk_bytes.to_string());
        format!("{{\"sources\":[{}],\"active_workers\":{},\"foreground_busy\":{},\"resource_pressure\":{},\
\"cache_disk_bytes\":{disk},\"remaining_write_budget\":{budget},\"maintenance\":{{\"healthy\":{},\
\"skipped\":{},\"corrupt\":{},\"removed\":{},\"deferred\":{},\"passes\":{}}}}}",
            sources.join(","),s.active_workers,s.foreground_busy,s.resource_pressure,
            m.healthy,m.skipped,m.corrupt,m.removed,m.deferred,m.passes)
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use crate::{budget_ledger::BudgetLedger,decoder::Codec,disk_cache::key,prepared_file::BlockLayout};
    use std::{fs,sync::atomic::{AtomicU64,Ordering}};
    static NEXT:AtomicU64=AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp{
        fn new()->Self{
            let path=std::env::temp_dir().join(format!("monkey-registry-{}-{}-{}",
                std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
                NEXT.fetch_add(1,Ordering::Relaxed)));
            fs::create_dir(&path).unwrap();Self(path)
        }
    }
    impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
    #[test]
    fn one_controller_for_ordinary_verified_sources(){
        let t=Temp::new();
        let data=b"ordinary test data";
        let original=t.0.join("original");
        let packed=t.0.join("packed");
        let settings_path=t.0.join("settings");
        fs::write(&original,data).unwrap();
        let encoded=zstd::bulk::compress(data,3).unwrap();
        fs::write(&packed,&encoded).unwrap();
        let cfg=RuntimeInitConfig{settings_path:Some(settings_path),max_sources:2,
            ram_tiers:Some((4096,4096)),learning_capacity:Some((16,1)),..RuntimeInitConfig::default()};
        let mut reg=EngineRegistry::initialize(cfg).unwrap();
        assert!(reg.persist_initial_settings().unwrap());
        assert!(!reg.persist_initial_settings().unwrap());
        reg.register_local_file("raw",&original).unwrap();
        assert!(reg.register_local_file("raw",&original).is_err());
        let layout=[BlockLayout{offset:0,packed_len:encoded.len(),decoded_len:data.len(),codec:Codec::Zstd}];
        let manifest=FileManifest::from_reference(&packed,&original,key(&encoded),&layout,reg.settings(),2).unwrap();
        reg.register_prepared_file("compressed",&[packed],manifest,2).unwrap();
        assert_eq!(reg.registered_count(),2);
        assert!(reg.register_local_file("extra",&original).is_err());
        let mut active=reg.build_controller().unwrap();
        assert_eq!(active.registered_sources().len(),2);
        assert_eq!(active.prepared_status("compressed").unwrap().mode,CopyMode::Single);
        let r=Request{offset:0,packed_len:data.len(),decoded_len:data.len(),codec:Codec::Raw,
            packed_sha256:key(data),decoded_sha256:key(data)};
        assert_eq!(active.read_batch("raw",&[r],false).unwrap()[0].as_slice(),data);
        assert_eq!(active.read_prepared("compressed",9,4,false).unwrap(),b"test");
        assert!(active.read_prepared("raw",0,1,false).is_err());
        assert_eq!(active.status().ram_capacity,(4096,4096));
        assert!(active.status().learning.is_some());
    }
    #[test]
    fn cache_owner_keeps_exclusive_lock_until_controller_drops(){
        let t=Temp::new();
        let root=t.0.join("cache");
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("data")).unwrap();
        let settings=Settings::default();
        BudgetLedger::create(&root.join("budget"),settings.write_budget).unwrap();
        let cfg=RuntimeInitConfig{cache:Some(PrivateCacheConfig{root:root.clone(),promotion_bytes:4096}),
            ..RuntimeInitConfig::default()};
        let active=EngineRegistry::initialize(cfg).unwrap().build_controller().unwrap();
        assert!(CacheLock::take(&root).is_err());
        assert_eq!(active.status().remaining_write_budget,Some(settings.write_budget));
        drop(active);
        assert!(CacheLock::take(&root).is_ok());
    }
}
