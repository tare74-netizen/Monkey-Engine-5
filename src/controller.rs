// SPDX-License-Identifier: GPL-3.0-or-later
//! Portable controller for ordinary independently encoded, caller-authorized data.
//! Explicit source selection, verified reads and policy-gated idle cache writes.
use crate::{budget_ledger::BudgetLedger,cache_policy::{Decision,Policy,Proposal},
    decoder::{Codec,Limits},integrity::{self,IntegritySpec,PackedCheck,CheckedDecodeError},disk_cache::{key,Key},layered_cache::{Hit,LayeredCache,Store},
    dual_ram::{DualRam,Tier,DecodedIdentity},learning::{Learning,Evidence},
    guard::{Guard,GuardReport,BatchTiming,Bottleneck},settings::Settings,source_catalog::SourceCatalog,worker_pool::{AdaptivePool,Job,PoolConfig,PoolError,SharedBytes}};
use std::{io,sync::Arc,time::Instant};
use crate::runtime_observation::{Observation,RuntimeObserver,Stage,NO_BLOCK};

#[derive(Debug,Clone)]
pub struct Request {
    pub offset:u64,
    pub packed_len:usize,
    pub decoded_len:usize,
    pub codec:Codec,
    pub packed_sha256:Key,
    pub decoded_sha256:Key,
}
impl Request{
    /// Adapt an independently supplied pair of digests without weakening
    /// the digest-backed cache contract. Format checks belong to checked
    /// ordinary decoding and do not provide a substitute cache identity.
    pub fn from_integrity(offset:u64,packed_len:usize,decoded_len:usize,codec:Codec,
        integrity:IntegritySpec)->Result<Self,Error>{
        let PackedCheck::Sha256(packed_sha256)=integrity.packed else{
            return Err(Error::Integrity);
        };
        let decoded_sha256=integrity.decoded_sha256.ok_or(Error::Integrity)?;
        if packed_len==0||decoded_len==0||
            offset.checked_add(u64::try_from(packed_len).map_err(|_|Error::Budget)?).is_none(){
            return Err(Error::Budget);
        }
        Ok(Self{offset,packed_len,decoded_len,codec,packed_sha256,decoded_sha256})
    }
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct CheckedRequest {
    pub offset:u64,
    pub packed_len:usize,
    pub decoded_len:usize,
    pub codec:Codec,
    pub integrity:IntegritySpec,
}
impl CheckedRequest{
    pub fn new(offset:u64,packed_len:usize,decoded_len:usize,codec:Codec,
        integrity:IntegritySpec)->Result<Self,Error>{
        if packed_len==0||decoded_len==0||
            offset.checked_add(u64::try_from(packed_len).map_err(|_|Error::Budget)?).is_none(){
            return Err(Error::Budget);
        }
        Ok(Self{offset,packed_len,decoded_len,codec,integrity})
    }
}
#[derive(Debug)]
pub enum Error { Io(io::Error), Pool(PoolError), Budget, Integrity }
impl std::fmt::Display for Error{
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{
        match self{
            Self::Io(e)=>write!(f,"data input or output failed: {e}"),
            Self::Pool(e)=>write!(f,"data processing failed: {e}"),
            Self::Budget=>f.write_str("controller budget exceeded"),
            Self::Integrity=>f.write_str("data integrity check failed"),
        }
    }
}
impl std::error::Error for Error{
    fn source(&self)->Option<&(dyn std::error::Error+'static)>{
        match self{Self::Io(e)=>Some(e),Self::Pool(e)=>Some(e),_=>None}
    }
}
impl From<io::Error> for Error{fn from(e:io::Error)->Self{Self::Io(e)}}
impl From<PoolError> for Error{fn from(e:PoolError)->Self{Self::Pool(e)}}
fn system_integrity_error(e:CheckedDecodeError)->Error{
    match e{CheckedDecodeError::Integrity=>Error::Integrity,CheckedDecodeError::Decode(e)=>Error::Pool(PoolError::Decode(e))}
}
#[derive(Debug,Default,Clone,Copy)]
pub struct Stats {
    pub source_reads:u64,
    pub source_bytes:u64,
    pub memory_hits:u64,
    pub disk_hits:u64,
    pub corrupt_cache_reads:u64,
    pub cache_io_errors:u64,
    pub completed_batches:u64,
    pub packed_ram_hits:u64,
    pub decoded_ram_hits:u64,
    pub source_digest_checks:u64,
    pub forge_source_reads:u64,
    pub forge_ssd_hits:u64,
    pub forge_local_reads:u64,
    pub forge_lan_reads:u64,
    pub forge_requests:u64,
    pub forge_dual_requests:u64,
    pub forge_multi_source_requests:u64,
    pub forge_three_source_requests:u64,
    pub forge_joint_batches:u64,
    pub forge_network_lanes_peak:usize,
    pub forge_parallel_network_batches:u64,
}
/// Result of one cooperative maintenance step.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum MaintenanceStep{
    /// No persistent cache is attached.
    Unavailable,
    /// Foreground work, resource pressure or an explicit pause; nothing was read.
    Deferred,
    PassComplete,
    Healthy,
    /// Larger than the configured read limit; kept, not judged.
    Skipped,
    Corrupt,
    Removed,
}
#[derive(Debug,Clone,Copy,Default,PartialEq,Eq)]
pub struct MaintenanceReport{
    pub healthy:u64,
    pub skipped:u64,
    pub corrupt:u64,
    pub removed:u64,
    pub deferred:u64,
    pub passes:u64,
}
/// Read-only status of the ordinary host controller. Cache and Learning
/// are optional, and absent values are not interpreted as zero usage.
#[derive(Debug,Clone)]
pub struct Status{
    pub stats:Stats,
    pub diagnostics:GuardReport,
    pub bottleneck:Bottleneck,
    pub active_workers:usize,
    pub source_occupancy:(usize,usize),
    pub ram_used:(usize,usize),
    pub ram_capacity:(usize,usize),
    pub cache:Option<crate::layered_cache::CacheSnapshot>,
    pub remaining_write_budget:Option<u64>,
    pub learning:Option<crate::learning::LearningReport>,
    pub learning_occupancy:Option<(usize,usize)>,
    pub maintenance_paused:bool,
    pub foreground_busy:bool,
    pub resource_pressure:bool,
}
struct AdvisedBlock{key:Key,bytes:SharedBytes,location:Option<crate::sparse_mirror::Location>,title:Option<crate::title_cache::Block>}
pub struct Controller<'a>{
    settings:Settings,
    sources:SourceCatalog<'a>,
    pool:AdaptivePool,
    persistent:Option<(LayeredCache,BudgetLedger)>,
    maintenance_cursor:Option<Key>,
    maintenance:MaintenanceReport,
    stats:Stats,
    guard:Guard,
    ram:Option<DualRam>,
    ram_forge_title:Option<crate::title_cache::Title>,
    forge_joint_reads:bool,
    forge_network_lanes:usize,
    ram_target:(usize,usize),
    session_disk_limit:Option<u64>,
    direct_reader:bool,
    promotion_target:usize,
    quiet_batches:u8,
    learning:Option<Learning>,
    server_assistance:bool,
    server_learning:bool,
    advised:std::collections::VecDeque<AdvisedBlock>,
    mirror:Option<crate::sparse_mirror::MirrorPool>,
    mirror_base:u64,
    title_cache:Option<crate::title_cache::TitleCache>,
    title_base:u64,
    shared_capacity:bool,
    observer:Option<Box<dyn RuntimeObserver>>,
    observation_generation:u64,
}
/// Snapshot of only the session policy, never cache contents or write budget.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct SessionPolicy{
    ram:Option<(usize,usize)>,memory_bytes:usize,disk_limit:Option<u64>,lanes:usize,direct_reader:bool,server_learning:bool,
}
impl<'a> Controller<'a>{
    /// Admit source/cache data in the system and pass immutable bytes to the decoder.
    pub fn new(settings:Settings,sources:SourceCatalog<'a>,persistent:Option<(LayeredCache,BudgetLedger)>)->Result<Self,Error>{
        let s=settings.validate()?;
        if let Some((cache,ledger))=&persistent{
            if cache.memory_capacity()>s.memory_bytes || cache.disk_capacity()>s.disk_bytes{
                return Err(Error::Budget);
            }
            // A settings change cannot reset or silently increase the ledger.
            if ledger.limit()!=s.write_budget{return Err(Error::Budget);}
        }
        let promotion_target=persistent.as_ref().map_or(0,|(cache,_)|cache.memory_capacity());
        let pool=AdaptivePool::new(PoolConfig{max_workers:s.max_workers,max_jobs:s.max_jobs,
            max_input_bytes:s.max_batch_bytes,max_output_bytes:s.max_batch_bytes,
            decoder:Limits{max_input:s.max_block_bytes,max_output:s.max_block_bytes}},1,s.initial_workers)?;
        Ok(Self{settings:s,sources,pool,persistent,maintenance_cursor:None,maintenance:MaintenanceReport::default(),stats:Stats::default(),guard:Guard::default(),ram:None,ram_forge_title:None,forge_joint_reads:false,forge_network_lanes:1,ram_target:(0,0),session_disk_limit:None,direct_reader:false,promotion_target,quiet_batches:0,learning:None,server_assistance:false,server_learning:false,advised:std::collections::VecDeque::new(),mirror:None,mirror_base:0,title_cache:None,title_base:0,shared_capacity:false,observer:None,observation_generation:0})
    }
    /// Opt-in host RAM tiers. Their combined capacity, plus the existing
    /// disk-cache promotion tier, must fit the configured cache payload budget.
    pub fn enable_ram_tiers(&mut self,packed:usize,decoded:usize)->Result<(),Error>{
        let existing=self.promotion_target;
        if packed.checked_add(decoded).and_then(|n|n.checked_add(existing))
            .filter(|n|*n<=self.settings.memory_bytes).is_none(){return Err(Error::Budget);}
        self.ram=Some(DualRam::new(packed,decoded,self.settings.memory_entries));
        self.ram_target=(packed,decoded);
        if self.guard.pressure(){self.adjust_ram(true);}
        Ok(())
    }
    /// Explicit session RAM budget, preserving persistent cache and Learning.
    /// A caller must supply its own authorized memory limit, not a server hint.
    pub fn configure_session_ram(&mut self,packed:usize,decoded:usize)->Result<(),Error>{
        let total=packed.checked_add(decoded).ok_or(Error::Budget)?;
        if total>512*1024*1024{return Err(Error::Budget);}
        let limit=total.checked_add(self.promotion_target).ok_or(Error::Budget)?;
        if self.ram.is_some()&&self.ram_target==(packed,decoded)&&self.settings.memory_bytes==limit{return Ok(());}
        self.settings.memory_bytes=limit;
        self.enable_ram_tiers(packed,decoded)
    }
    /// Available session RAM payload after reserving the existing promotion
    /// tier. A preference must not expand the owner's authorized budget.
    pub fn bounded_session_ram(&self,requested:usize,authorized:usize)->usize{
        requested.min(authorized.min(self.settings.memory_bytes).saturating_sub(self.promotion_target))
    }
    /// Current effective Controller limits, including session-scoped memory policy.
    pub fn current_settings(&self)->Settings{self.settings}
    /// Bypass persistent helpers for this reader only. The shared title map,
    /// RAM tiers and existing disk contents remain intact.
    pub fn set_direct_reader(&mut self,enabled:bool){
        self.direct_reader=enabled;
    }
    pub fn session_policy(&self)->SessionPolicy{
        SessionPolicy{ram:self.ram.as_ref().map(|_|self.ram_target),memory_bytes:self.settings.memory_bytes,
            disk_limit:self.session_disk_limit,lanes:self.forge_network_lanes,direct_reader:self.direct_reader,server_learning:self.server_learning}
    }
    pub fn restore_session_policy(&mut self,policy:SessionPolicy)->Result<(),Error>{
        if let Some((packed,decoded))=policy.ram{
            self.configure_session_ram(packed,decoded)?;
        }else{
            self.ram=None;self.ram_target=(0,0);self.ram_forge_title=None;
        }
        self.settings.memory_bytes=policy.memory_bytes;
        self.direct_reader=policy.direct_reader;
        self.server_learning=policy.server_learning;
        self.session_disk_limit=policy.disk_limit;self.forge_network_lanes=policy.lanes;
        Ok(())
    }
    /// Optional additional cap on new private cache allocations. No eviction,
    /// expansion of the operator-owned capacity or write-budget refund.
    pub fn set_session_disk_limit(&mut self,limit:Option<u64>){self.session_disk_limit=limit;}
    /// Warm verified RAM without treating speculative work as foreground
    /// Learning evidence, delivery observations or new SSD assistance offers.
    pub fn warm_verified_ram<T>(&mut self,read:impl FnOnce(&mut Self)->Result<T,Error>)->Result<T,Error>{
        let learning=self.learning.take();
        let observer=self.observer.take();
        let assistance=self.server_assistance;
        self.server_assistance=false;
        let result=read(self);
        self.learning=learning;self.observer=observer;self.server_assistance=assistance;
        result
    }
    pub fn ram_capacities(&self)->(usize,usize){self.ram.as_ref().map_or((0,0),DualRam::capacities)}
    /// Host supplies pressure signal. Shrink immediately to one quarter,
    /// restore after eight successful quiet batches. No OS polling.
    fn adjust_ram(&mut self,pressure:bool){
        if pressure{
            self.quiet_batches=0;
            if let Some(ram)=&mut self.ram{
                ram.resize(self.ram_target.0/4,self.ram_target.1/4);
            }
            if let Some((cache,_))=&mut self.persistent{cache.resize_memory(self.promotion_target/4);}
        }else{
            self.quiet_batches=self.quiet_batches.saturating_add(1);
            if self.quiet_batches==8{
                if let Some(ram)=&mut self.ram{ram.resize(self.ram_target.0,self.ram_target.1);}
                if let Some((cache,_))=&mut self.persistent{cache.resize_memory(self.promotion_target);}
            }
        }
    }
    pub fn ram_usage(&self)->(usize,usize){self.ram.as_ref().map_or((0,0),DualRam::used)}
    /// Explicit RAM-only maintenance. Preserve budgets, counters, Learning
    /// observations and every persistent cache entry.
    pub fn clear_ram(&mut self){
        if let Some(ram)=&mut self.ram{ram.clear();}
        if let Some((cache,_))=&mut self.persistent{cache.clear_memory();}
    }
    /// Move the existing advisory state between application sessions without
    /// mixing title observations or discarding the previous local session.
    pub fn swap_session_learning(&mut self,next:Option<Learning>)->Option<Learning>{
        std::mem::replace(&mut self.learning,next)
    }
    /// Only LAN observations are delegated. Local Dual reads still teach the console.
    pub fn set_server_learning(&mut self,active:bool){self.server_learning=active;}
    pub fn server_learning_enabled(&self)->bool{self.server_learning}
    pub fn server_assistance_enabled(&self)->bool{self.server_assistance}
    /// Learning is opt-in and bounded; no periodic scan or background work.
    pub fn enable_learning(&mut self,max_entries:usize,slow_us:u64)->Result<(),Error>{
        if !(1..=65_536).contains(&max_entries)||slow_us==0{return Err(Error::Budget);}
        self.learning=Some(Learning::new(max_entries,slow_us));Ok(())
    }

    pub fn save_learning_report(
        &self,
        path: &std::path::Path,
    ) -> std::io::Result<()> {
        let learning = self.learning.as_ref().ok_or_else(|| {
            std::io::Error::other("Learning is disabled")
        })?;
        learning.report().save_snapshot(path)
    }

    /// Save private learning observations for the caller's ordinary-data profile.
    /// The caller must own the destination directory and keep it separate from source data.
    pub fn save_learning_state(&self,path:&std::path::Path)->std::io::Result<()>{
        self.learning.as_ref().ok_or_else(||std::io::Error::other("Learning is disabled"))?.save_state(path)
    }
    /// Restore observations into an already enabled profile with matching settings.
    /// Does not enable persistent writes or any other maintenance action.
    pub fn restore_learning_state(&mut self,path:&std::path::Path)->std::io::Result<()>{
        self.learning.as_mut().ok_or_else(||std::io::Error::other("Learning is disabled"))?.restore_state(path)
    }
    pub fn open_learning_profile(&mut self,path:&std::path::Path,max_entries:usize,slow_us:u64)->std::io::Result<()>{
        let next=Learning::open_profile(path,max_entries,slow_us)?;
        self.learning=Some(next);Ok(())
    }
    pub fn disable_learning(&mut self){self.learning=None;}
    pub fn learning_evidence(&self,k:&Key)->Option<Evidence>{self.learning.as_ref().and_then(|l|l.evidence(k))}
    pub fn learning_block_changes(&self)->u64{self.learning.as_ref().map_or(0,Learning::block_changes)}
    pub fn learning_frequent_blocks(&self,revision:Key)->Vec<(u32,u64,Option<u32>)>{
        self.learning.as_ref().map_or_else(Vec::new,|l|l.frequent_blocks(revision))
    }
    pub fn learning_problem_blocks(&self,revision:Key)->Vec<(u32,crate::learning::BlockEvidence)>{
        self.learning.as_ref().map_or_else(Vec::new,|l|l.problem_blocks(revision,16))
    }
    /// Cached diagnostic aggregates, without filesystem or source scans.
    pub fn learning_report(&self)->Option<crate::learning::LearningReport>{
        self.learning.as_ref().map(Learning::report)
    }
    pub fn learning_occupancy(&self)->Option<(usize,usize)>{
        self.learning.as_ref().map(|l|(l.tracked_entries(),l.entry_limit()))
    }
    pub fn cache_snapshot(&self)->Option<crate::layered_cache::CacheSnapshot>{
        self.persistent.as_ref().map(|(cache,ledger)|{
            let mut s=cache.snapshot();
            if let Some(m)=&self.mirror{
                s.disk_bytes=s.disk_bytes.saturating_add(m.used());
                s.remaining_capacity=s.remaining_capacity.saturating_sub(m.used().saturating_sub(self.mirror_base));
                s.remaining_write_budget=s.remaining_write_budget.min(ledger.remaining());
            }
            if let Some(t)=&self.title_cache{
                s.disk_bytes=s.disk_bytes.saturating_add(t.charged());
                s.remaining_capacity=s.remaining_capacity.saturating_sub(t.charged().saturating_sub(self.title_base));
                s.remaining_write_budget=s.remaining_write_budget.min(ledger.remaining());
            }
            if self.shared_capacity{s.remaining_capacity=self.settings.disk_bytes.saturating_sub(s.disk_bytes);}
            if let Some(limit)=self.session_disk_limit{s.remaining_capacity=s.remaining_capacity.min(limit.saturating_sub(s.disk_bytes));}
            s
        })
    }
    pub fn source_occupancy(&self)->(usize,usize){(self.sources.len(),self.sources.capacity())}
    /// Aggregate one consistent snapshot for a host status view. No payload
    /// reads, verification scans, reconnection, or persistent writes.
    pub fn status(&self)->Status{
        Status{stats:self.stats(),diagnostics:self.guard_report(),
            bottleneck:self.bottleneck(),active_workers:self.active_workers(),
            source_occupancy:self.source_occupancy(),ram_used:self.ram_usage(),
            ram_capacity:self.ram_capacities(),cache:self.cache_snapshot(),
            remaining_write_budget:self.remaining_write_budget(),
            learning:self.learning_report(),learning_occupancy:self.learning_occupancy(),
            maintenance_paused:self.guard.maintenance_paused(),
            foreground_busy:self.guard.foreground_busy(),resource_pressure:self.guard.pressure(),
            }
    }
    /// Explicit source catalogue status separate from the constant-size
    /// controller snapshot. No source reads or recovery attempts.
    pub fn source_status(&self,id:&str)->Option<crate::source_catalog::SourceStatus>{
        self.sources.status(id)
    }
    /// Explicit catalogue snapshot for host diagnostics, not a health probe.
    pub fn source_statuses(&self)->Vec<crate::source_catalog::SourceStatus>{
        self.sources.statuses()
    }
    pub fn source_generation(&self)->u64{self.sources.generation()}
    pub fn source_status_page(&self,generation:u64,offset:usize,limit:usize)
        ->io::Result<Vec<crate::source_catalog::SourceStatus>>{
        self.sources.status_page(generation,offset,limit)
    }
    pub fn reopen_source(&mut self,id:&str)->Result<(),Error>{Ok(self.sources.reopen(id)?)}
    /// Explicit store requested by a host caller, with automatic evidence
    /// derived from measured successful physical reads. No implicit writes.
    pub fn store_observed(&mut self,k:Key,bytes:SharedBytes,policy:Policy,mut proposal:Proposal)->Result<Store,Error>{
        proposal.repeated_io_wait=self.learning.as_ref().is_some_and(|l|l.repeated_wait(&k));
        self.store(k,bytes,policy,proposal)
    }
    pub fn sources_mut(&mut self)->&mut SourceCatalog<'a>{&mut self.sources}
    pub fn stats(&self)->Stats{self.stats}
    /// Optional per-request concurrent SSD/source dispatch. The caller chooses
    /// the policy; the codec workers remain unaware of sources and modes.
    pub fn set_forge_joint_reads(&mut self,enabled:bool){self.forge_joint_reads=enabled;}
    pub fn forge_joint_reads(&self)->bool{self.forge_joint_reads}
    /// Independent of codec workers. One to eight persistent TCP lanes per admitted network source.
    pub fn set_forge_network_lanes(&mut self,lanes:usize){self.forge_network_lanes=lanes.clamp(1,8);}
    fn observe_forge_network_lanes(&mut self,lanes:usize){
        self.stats.forge_network_lanes_peak=self.stats.forge_network_lanes_peak.max(lanes);
        if lanes>1{self.stats.forge_parallel_network_batches=self.stats.forge_parallel_network_batches.saturating_add(1);}
    }
    /// Count a completed logical request, not each physical volume group.
    pub(crate) fn record_forge_request(&mut self,before:Stats){
        let local=self.stats.forge_local_reads>before.forge_local_reads;
        let lan=self.stats.forge_lan_reads>before.forge_lan_reads;
        let ssd=self.stats.forge_ssd_hits>before.forge_ssd_hits;
        self.stats.forge_requests=self.stats.forge_requests.saturating_add(1);
        if local&&lan{self.stats.forge_dual_requests=self.stats.forge_dual_requests.saturating_add(1);}
        if u8::from(local)+u8::from(lan)+u8::from(ssd)>=2{
            self.stats.forge_multi_source_requests=self.stats.forge_multi_source_requests.saturating_add(1);
        }
        if local&&lan&&ssd{self.stats.forge_three_source_requests=self.stats.forge_three_source_requests.saturating_add(1);}
    }
    pub fn set_runtime_observer(&mut self,observer:Option<Box<dyn RuntimeObserver>>){self.observer=observer;}
    pub fn take_runtime_observer(&mut self)->Option<Box<dyn RuntimeObserver>>{self.observer.take()}
    pub fn runtime_observer(&self)->Option<&dyn RuntimeObserver>{self.observer.as_deref()}
    pub fn reset_runtime_observer(&mut self){if let Some(o)=self.observer.as_mut(){o.reset();}}
    pub fn set_observation_generation(&mut self,generation:u64){self.observation_generation=generation;}
    pub fn record_runtime_observation(&mut self,title:crate::title_cache::Title,ordinal:u32,stage:Stage,bytes:u64,elapsed_us:u64){
        if let Some(o)=self.observer.as_mut(){o.record(Observation::new(title,self.observation_generation,ordinal,stage,bytes,elapsed_us));}
    }
    fn observation_elapsed(start:Option<Instant>)->u64{start.map_or(0,|t|t.elapsed().as_micros().min(u64::MAX as u128)as u64)}
    fn observe_title_block(&mut self,title:Option<(crate::title_cache::Title,&[u32])>,index:usize,stage:Stage,bytes:usize,elapsed_us:u64){
        if self.observer.is_some(){if let Some((title,numbers))=title{
            self.record_runtime_observation(title,numbers[index],stage,bytes as u64,elapsed_us);
        }}
    }
    pub fn guard_report(&self)->GuardReport{self.guard.report()}
    pub fn bottleneck(&self)->Bottleneck{self.guard.bottleneck()}
    pub fn set_workload(&mut self,foreground_busy:bool,resource_pressure:bool){
        self.guard.set_workload(foreground_busy,resource_pressure);
        if resource_pressure{self.adjust_ram(true);}
    }
    pub fn set_maintenance_paused(&mut self,paused:bool){self.guard.set_paused(paused);}
    pub fn maintenance_blocked(&self)->bool{self.guard.maintenance_blocked()}
    pub fn manually_paused(&self)->bool{self.guard.manually_paused()}
    pub fn set_native_activity(&mut self,activity:crate::guard::NativeActivity){self.guard.set_native_activity(activity);}
    pub fn native_activity(&self)->crate::guard::NativeActivity{self.guard.native_activity()}
    pub fn set_installation_busy(&mut self,busy:bool){self.guard.set_installation_busy(busy);}
    pub fn installation_busy(&self)->bool{self.guard.installation_busy()}
    pub fn set_launch_pending(&mut self,pending:bool){self.guard.set_launch_pending(pending);}
    pub fn sync_home_lifecycle<S:crate::home_lifecycle::HomeService>(&mut self,home:&crate::home_lifecycle::HomeLifecycle<S>){
        self.guard.set_home_busy(home.maintenance_blocked());
    }
    pub fn maintenance_report(&self)->MaintenanceReport{self.maintenance}
    /// Check at most one persistent entry, on the caller's thread, when the
    /// engine is idle. Runs under the engine's own cache ownership, so no
    /// second process or lock is needed. Never reads a source. Removal requires
    /// explicit caller approval and the local write permission.
    pub fn maintenance_step(&mut self,remove_corrupt:bool)->Result<MaintenanceStep,Error>{
        let Some((cache,_))=&mut self.persistent else{return Ok(MaintenanceStep::Unavailable);};
        if self.guard.maintenance_blocked(){
            self.maintenance.deferred=self.maintenance.deferred.saturating_add(1);
            return Ok(MaintenanceStep::Deferred);
        }
        let Some(k)=cache.next_location(self.maintenance_cursor.as_ref())else{
            self.maintenance_cursor=None;
            self.maintenance.passes=self.maintenance.passes.saturating_add(1);
            return Ok(MaintenanceStep::PassComplete);
        };
        // Advance first so that one unreadable entry cannot stall the pass.
        self.maintenance_cursor=Some(k);
        let healthy=match cache.verify_disk(&k){
            Ok(found)=>found.is_some(),
            Err(e) if e.kind()==std::io::ErrorKind::InvalidData=>false,
            Err(e) if e.kind()==std::io::ErrorKind::InvalidInput=>{
                self.maintenance.skipped=self.maintenance.skipped.saturating_add(1);
                return Ok(MaintenanceStep::Skipped);
            }
            Err(e)=>return Err(e.into()),
        };
        if healthy{self.maintenance.healthy=self.maintenance.healthy.saturating_add(1);return Ok(MaintenanceStep::Healthy);}
        self.maintenance.corrupt=self.maintenance.corrupt.saturating_add(1);
        if remove_corrupt&&self.settings.local_writes_allowed&&cache.remove_corrupt(&k,true)?{
            self.maintenance.removed=self.maintenance.removed.saturating_add(1);
            return Ok(MaintenanceStep::Removed);
        }
        Ok(MaintenanceStep::Corrupt)
    }
    /// The cache lock has already charged persisted sparse bytes against the
    /// digest store capacity. Keep it held until this controller is dropped.
    pub fn attach_sparse_mirror(&mut self,mirror:crate::sparse_mirror::MirrorPool)->Result<(),Error>{
        if self.persistent.is_none()||self.mirror.is_some(){return Err(Error::Integrity);}
        self.mirror_base=mirror.used();self.mirror=Some(mirror);Ok(())
    }
    pub fn sparse_mirror_usage(&self)->Option<(u64,usize)>{
        self.mirror.as_ref().map(|m|(m.used(),m.records()))
    }
    pub fn attach_title_cache(&mut self,cache:crate::title_cache::TitleCache)->Result<(),Error>{
        if self.persistent.is_none()||self.title_cache.is_some(){return Err(Error::Integrity);}
        self.title_base=cache.charged();self.title_cache=Some(cache);Ok(())
    }
    /// Open private title bitmap/cache storage, using the existing shared write budget.
    pub fn attach_title_cache_directory(&mut self,root:&std::path::Path)->Result<(),Error>{
        self.attach_title_cache(crate::title_cache::TitleCache::open(root)?)
    }
    pub fn title_cache_usage(&self)->Option<(u64,usize)>{
        self.title_cache.as_ref().map(|t|(t.charged(),t.present()))
    }
    pub(crate) fn maintenance_cache(&mut self)->Option<&mut crate::title_cache::TitleCache>{self.title_cache.as_mut()}
    pub fn title_cached_blocks(&self,title:crate::title_cache::Title)->Option<usize>{
        self.title_cache.as_ref().map(|t|t.title_present(title))
    }
    pub fn release_title_cache(&mut self){
        if let Some(cache)=&mut self.title_cache{cache.release_active();}
    }
    pub fn title_bitmap_bytes(&self)->usize{
        self.title_cache.as_ref().map_or(0,|t|t.resident_bitmap_bytes())
    }
    pub fn compact_title_cache(&mut self,title:crate::title_cache::Title)->Result<bool,Error>{
        if self.guard.maintenance_blocked(){return Err(Error::Budget);}
        Ok(self.title_cache.as_mut().ok_or(Error::Integrity)?.compact_title(title)?)
    }
    pub fn invalidate_title_cache(&mut self,title:crate::title_cache::Title)->Result<(),Error>{
        if self.guard.maintenance_blocked(){return Err(Error::Budget);}
        let cache=self.title_cache.as_mut().ok_or(Error::Integrity)?;
        cache.invalidate_title(title)?;
        self.advised.retain(|b|b.title.is_none_or(|b|b.title!=title));
        self.clear_ram();Ok(())
    }
    /// Explicit reset of every private title availability state.
    /// No source reads, payload removal or write-budget refund.
    pub fn invalidate_all_title_caches(&mut self)->Result<usize,Error>{
        if self.guard.maintenance_blocked(){return Err(Error::Budget);}
        if self.title_cache.is_none(){return Err(Error::Integrity);}
        self.advised.retain(|b|b.title.is_none());
        self.clear_ram();
        Ok(self.title_cache.as_mut().expect("title cache").invalidate_all()?)
    }
    /// Enable live shared-capacity accounting after both private stores have
    /// been attached under the exclusive lock. Settings must carry the total
    /// configured capacity, not the digest store's reduced startup allowance.
    pub fn configure_shared_capacity(&mut self)->Result<(),Error>{
        if self.mirror.is_none()||self.title_cache.is_none(){return Err(Error::Integrity);}
        let (cache,_)=self.persistent.as_mut().ok_or(Error::Integrity)?;
        cache.set_disk_capacity(self.settings.disk_bytes);
        self.shared_capacity=true;Ok(())
    }
    /// Explicit cache-only purge. Ordinary rebuild remains non-destructive.
    pub fn reclaim_title_cache(&mut self,title:crate::title_cache::Title)->Result<u64,Error>{
        if self.guard.maintenance_blocked()||!self.settings.local_writes_allowed||!self.shared_capacity{return Err(Error::Budget);}
        self.advised.retain(|b|b.title.is_none_or(|b|b.title!=title));
        self.clear_ram();
        Ok(self.title_cache.as_mut().ok_or(Error::Integrity)?.reclaim_title(title)?)
    }
    /// Explicit opt-in for a confirmed BNP2 mirror-capable server.
    pub fn set_server_assistance(&mut self,enabled:bool){
        if self.server_assistance!=enabled||!enabled{self.advised.clear();}
        self.server_assistance=enabled;
    }
    /// Drop source-specific queued advice after an explicit primary change.
    /// Keep the operator's assistance setting and all verified title state.
    pub fn clear_source_advice(&mut self){self.advised.clear();}
    pub fn advised_pending(&self)->usize{self.advised.len()}
    /// One idle write, no new source read. Normal cache and ledger own all
    /// writes. Server hints cannot bypass local policy or digest verification.
    pub fn advised_step(&mut self)->Result<Option<Store>,Error>{
        use crate::cache_policy::{Mode,FillSource};
        if !self.server_assistance||self.guard.maintenance_blocked(){
            return Ok(None);
        }
        // Server-selected ranges keep their arrival order. Never score a
        // network hint a second time using unrelated USB delay evidence.
        let Some(AdvisedBlock{key,bytes,location,title})=self.advised.pop_front()else{return Ok(None);};
        let policy=Policy{mode:Mode::Automatic,local_writes_allowed:true,paused:false,
            foreground_active:false,foreground_pressure:false,allow_local_background:false,
            allow_network_idle:true,source_available:true,remaining_write_budget:u64::MAX,remaining_capacity:u64::MAX};
        let proposal=Proposal{source:FillSource::Network,bytes:0,already_ready:false,
            repeated_io_wait:true,manually_approved:false};
        if let Some(block)=title{
            if self.title_cache.is_some(){return self.store_title_block(block,key,bytes,policy,proposal).map(Some);}
        }
        if self.mirror.is_some(){
            let Some(location)=location else{return Ok(Some(Store::Denied));};
            self.store_mirror(location,key,bytes,policy,proposal).map(Some)
        }else{self.store(key,bytes,policy,proposal).map(Some)}
    }
    fn store_mirror(&mut self,location:crate::sparse_mirror::Location,k:Key,bytes:SharedBytes,
        mut policy:Policy,mut proposal:Proposal)->Result<Store,Error>{
        if bytes.is_empty()||bytes.len()>self.settings.max_block_bytes||key(bytes.as_slice())!=k{return Err(Error::Integrity);}
        policy=self.guard.restrict(policy);
        let remaining=self.cache_snapshot().map_or(0,|s|s.remaining_capacity);
        let Some((cache,ledger))=&mut self.persistent else{return Ok(Store::Denied);};
        let Some(mirror)=&mut self.mirror else{return Ok(Store::Denied);};
        policy.local_writes_allowed&=self.settings.local_writes_allowed;
        proposal.bytes=bytes.len()as u64;
        if !policy.allows_offer(proposal){return Ok(Store::Denied);}
        if cache.verify_disk_entry(&k)?||mirror.read(location,k,bytes.len())?.is_some(){return Ok(Store::Existing);}
        if !mirror.can_store(location,bytes.len()){return Ok(Store::Denied);}
        policy.remaining_write_budget=policy.remaining_write_budget.min(ledger.remaining()).min(cache.remaining_write_budget());
        policy.remaining_capacity=policy.remaining_capacity.min(remaining);
        match policy.evaluate(proposal){
            Decision::Deny=>return Ok(Store::Denied),Decision::Review=>return Ok(Store::Review),Decision::Permit=>{}
        }
        ledger.reserve(proposal.bytes)?;
        mirror.store(location,k,&bytes)?;
        Ok(Store::Written)
    }
    /// System-layer persistent write. The decoder and worker pool receive
    /// only verified bytes and codec/length/digest descriptors.
    pub(crate) fn store_title_block(&mut self,block:crate::title_cache::Block,k:Key,bytes:SharedBytes,
        mut policy:Policy,mut proposal:Proposal)->Result<Store,Error>{
        if self.title_cache.is_none(){return self.store(k,bytes,policy,proposal);}
        if bytes.is_empty()||bytes.len()>self.settings.max_block_bytes||key(bytes.as_slice())!=k{return Err(Error::Integrity);}
        policy=self.guard.restrict(policy);
        let remaining=self.cache_snapshot().map_or(0,|s|s.remaining_capacity);
        let Some((cache,ledger))=&mut self.persistent else{return Ok(Store::Denied);};
        let Some(title)=&mut self.title_cache else{return Ok(Store::Denied);};
        policy.local_writes_allowed&=self.settings.local_writes_allowed;
        proposal.bytes=bytes.len()as u64;
        if !policy.allows_offer(proposal){return Ok(Store::Denied);}
        // A bad old hit was invalidated by TitleCache; verified source bytes
        // may repair it under the same conservative write accounting.
        if matches!(title.read(block,k,bytes.len()),Ok(Some(_)))||cache.verify_disk_entry(&k)?{return Ok(Store::Existing);}
        if !title.can_store(block,bytes.len()){return Ok(Store::Denied);}
        policy.remaining_write_budget=policy.remaining_write_budget.min(ledger.remaining()).min(cache.remaining_write_budget());
        policy.remaining_capacity=policy.remaining_capacity.min(remaining);
        match policy.evaluate(proposal){
            Decision::Deny=>return Ok(Store::Denied),Decision::Review=>return Ok(Store::Review),Decision::Permit=>{}
        }
        ledger.reserve(proposal.bytes)?;
        title.store(block,k,&bytes)?;
        Ok(Store::Written)
    }
    pub fn active_workers(&self)->usize{self.pool.workers()}
    pub fn remaining_write_budget(&self)->Option<u64>{
        self.persistent.as_ref().map(|(cache,ledger)|cache.remaining_write_budget().min(ledger.remaining()))
    }
    /// Ordered, bounded batches for ordinary blocks verified via explicit format
    /// checks (such as CRC32 or checked ZSTD frames) without inventing SHA-256
    /// cache identities. No cache writes or Learning entries are recorded.
    pub fn read_checked_batch(&mut self,source:&str,requests:&[CheckedRequest],pressure:bool)->Result<Vec<SharedBytes>,Error>{
        let pressure=pressure||self.guard.pressure();
        if pressure{self.guard.record_pressure();self.adjust_ram(true);}
        let result=self.read_checked_batch_inner(source,requests,pressure);
        if let Err(e)=&result{
            self.guard.record_failure(matches!(e,Error::Integrity|Error::Pool(PoolError::Decode(_))));
        }
        if result.is_ok()&&!pressure&&!requests.is_empty(){self.adjust_ram(false);}
        else if result.is_err(){self.quiet_batches=0;}
        result
    }
    fn read_checked_batch_inner(&mut self,source:&str,requests:&[CheckedRequest],pressure:bool)->Result<Vec<SharedBytes>,Error>{
        let s=self.settings;
        if requests.len()>s.max_jobs{return Err(Error::Budget);}
        let mut packed_total=0usize;
        let mut decoded_total=0usize;
        for r in requests{
            packed_total=packed_total.checked_add(r.packed_len).ok_or(Error::Budget)?;
            decoded_total=decoded_total.checked_add(r.decoded_len).ok_or(Error::Budget)?;
            if r.packed_len==0 || r.decoded_len==0 ||
                r.packed_len>s.max_block_bytes || r.decoded_len>s.max_block_bytes ||
                packed_total>s.max_batch_bytes || decoded_total>s.max_batch_bytes ||
                r.offset.checked_add(u64::try_from(r.packed_len).map_err(|_|Error::Budget)?).is_none(){
                return Err(Error::Budget);
            }
        }
        let mut jobs=Vec::with_capacity(requests.len());
        let start=Instant::now();
        for r in requests{
            let b=self.sources.read(source,r.offset,r.packed_len,s.max_block_bytes)?;
            if b.len()!=r.packed_len{return Err(Error::Integrity);}
            self.stats.source_reads=self.stats.source_reads.saturating_add(1);
            self.stats.source_bytes=self.stats.source_bytes.saturating_add(b.len() as u64);
            if matches!(r.integrity.packed,PackedCheck::Sha256(_)|PackedCheck::Sha256AndCheckedZstdFrame(_)){
                self.stats.source_digest_checks=self.stats.source_digest_checks.saturating_add(1);
            }
            integrity::verify_packed(r.codec,&b,r.integrity).map_err(system_integrity_error)?;
            jobs.push(Job{codec:r.codec,packed:Arc::new(b),decoded_len:r.decoded_len});
        }
        let io_us=start.elapsed().as_micros().min(u64::MAX as u128) as u64;
        let processing=Instant::now();
        let out=self.pool.execute(jobs,io_us,pressure)?;
        if out.len()!=requests.len(){return Err(Error::Pool(PoolError::Worker));}
        for (bytes,r) in out.iter().zip(requests){
            if bytes.len()!=r.decoded_len{return Err(Error::Pool(PoolError::Worker));}
            integrity::verify_decoded(bytes,r.integrity).map_err(system_integrity_error)?;
        }
        let processing_us=processing.elapsed().as_micros().min(u64::MAX as u128) as u64;
        self.guard.record_success(BatchTiming{input_us:io_us,processing_us,bytes:decoded_total as u64});
        self.stats.completed_batches=self.stats.completed_batches.saturating_add(1);
        Ok(out)
    }
    /// Ordered, bounded batches. Source and cache reads are synchronous;
    /// persistent workers decode after input collection. No automatic writes.
    /// Expected digests are provided by a trusted caller.
    pub fn read_batch(&mut self,source:&str,requests:&[Request],pressure:bool)->Result<Vec<SharedBytes>,Error>{
        self.read_batch_from(source,None,requests,None,pressure,false)
    }
    /// Process independently digest-verified ordinary compressed file copies
    /// using the same ordered decode and cache pipeline as a single source.
    /// All input descriptors must come from a trusted independent reference.
    /// This API does not parse archives or establish replica identity.
    /// FileCopySet supplies measured successful per-range timings for Learning.
    pub fn read_file_copies(
        &mut self,copies:&mut crate::storage::FileCopySet,requests:&[Request],pressure:bool,
    )->Result<Vec<SharedBytes>,Error>{
        self.read_batch_from("",Some(copies),requests,None,pressure,false)
    }
    pub(crate) fn read_title_copies(&mut self,copies:&mut crate::storage::FileCopySet,requests:&[Request],
        title:crate::title_cache::Title,numbers:&[u32],pressure:bool)->Result<Vec<SharedBytes>,Error>{
        if numbers.len()!=requests.len()||numbers.iter().any(|&n|n>=title.blocks){return Err(Error::Integrity);}
        self.read_batch_from("",Some(copies),requests,Some((title,numbers)),pressure,false)
    }
    pub(crate) fn read_forge_title_copies(&mut self,copies:&mut crate::storage::FileCopySet,requests:&[Request],
        title:crate::title_cache::Title,numbers:&[u32],pressure:bool)->Result<Vec<SharedBytes>,Error>{
        if numbers.len()!=requests.len()||numbers.iter().any(|&n|n>=title.blocks){return Err(Error::Integrity);}
        self.read_batch_from("",Some(copies),requests,Some((title,numbers)),pressure,true)
    }
    fn read_batch_from(
        &mut self,source:&str,copies:Option<&mut crate::storage::FileCopySet>,
        requests:&[Request],title:Option<(crate::title_cache::Title,&[u32])>,pressure:bool,forge:bool,
    )->Result<Vec<SharedBytes>,Error>{
        let pressure=pressure||self.guard.pressure();
        if pressure{self.guard.record_pressure();self.adjust_ram(true);}
        let domain=if forge{Some(title.ok_or(Error::Integrity)?.0)}else{None};
        if self.ram_forge_title!=domain{self.clear_ram();self.ram_forge_title=domain;}
        let result=self.read_batch_inner(source,copies,requests,title,pressure,forge);
        if let Err(e)=&result{
            self.guard.record_failure(matches!(e,Error::Integrity));
            if let Some((title,_))=title{self.record_runtime_observation(title,NO_BLOCK,Stage::FailedBatch,0,0);}
        }
        if result.is_ok()&&!self.server_learning{
            if let (Some((title,numbers)),Some(learning))=(title,self.learning.as_mut()){
                for &n in numbers.iter().take(requests.len()){learning.demand_read(title.index,n);}
            }
        }
        if result.is_ok()&&!pressure&&!requests.is_empty(){self.adjust_ram(false);}
        else if result.is_err(){self.quiet_batches=0;}
        result
    }
    fn read_batch_inner(
        &mut self,source:&str,copies:Option<&mut crate::storage::FileCopySet>,
        requests:&[Request],title:Option<(crate::title_cache::Title,&[u32])>,pressure:bool,forge:bool,
    )->Result<Vec<SharedBytes>,Error>{
        let s=self.settings;
        if requests.len()>s.max_jobs{return Err(Error::Budget);}
        let mut packed=0usize;let mut decoded=0usize;
        for r in requests{
            packed=packed.checked_add(r.packed_len).ok_or(Error::Budget)?;
            decoded=decoded.checked_add(r.decoded_len).ok_or(Error::Budget)?;
            if r.packed_len>s.max_block_bytes || r.decoded_len>s.max_block_bytes ||
                packed>s.max_batch_bytes || decoded>s.max_batch_bytes ||
                r.offset.checked_add(u64::try_from(r.packed_len).map_err(|_|Error::Budget)?).is_none(){
                return Err(Error::Budget);
            }
        }
        // Keep the existing copy reader's stricter batch contract.
        if copies.as_ref().is_some_and(|set|packed>64*1024*1024 ||
            requests.iter().any(|r|r.packed_len==0 ||
                r.offset.checked_add(r.packed_len as u64).is_none_or(|end|end>set.len()))){
            return Err(Error::Budget);
        }
        let mut copies=copies;
        if let Some(set)=copies.as_deref_mut(){set.set_forge_network_lanes(self.forge_network_lanes);}
        let mut copy_misses=Vec::new();
        let mut ssd_misses=Vec::new();
        let mut jobs=Vec::with_capacity(requests.len());
        let mut pending=Vec::with_capacity(requests.len());
        let mut ordered=vec![None;requests.len()];
        let measured=self.observer.is_some()&&title.is_some();
        let start=Instant::now();
        for (index,r) in requests.iter().enumerate(){
            let identity=DecodedIdentity{codec:r.codec,packed_len:r.packed_len,decoded_len:r.decoded_len,
                packed:r.packed_sha256,decoded:r.decoded_sha256};
            let decoded_start=measured.then(Instant::now);
            if let Some(bytes)=self.ram.as_mut().and_then(|ram|ram.get_decoded(identity)){
                let elapsed=Self::observation_elapsed(decoded_start);
                self.stats.decoded_ram_hits=self.stats.decoded_ram_hits.saturating_add(1);
                self.observe_title_block(title,index,Stage::DecodedRam,bytes.len(),elapsed);
                ordered[index]=Some(bytes);continue;
            }
            let packed_start=measured.then(Instant::now);
            let packed_hit=self.ram.as_mut().and_then(|ram|ram.get(Tier::Packed,&r.packed_sha256));
            let packed_elapsed=Self::observation_elapsed(packed_start);
            let packed_hit_was_absent=packed_hit.is_none();
            let mut cached_start=measured.then(Instant::now);
            let mut cached=if self.direct_reader||packed_hit.is_some()||forge{None}else{match &mut self.persistent{
                Some((cache,_))=>match cache.get_exact_len(&r.packed_sha256,r.packed_len){
                    Ok(hit)=>hit,
                    Err(e) if e.kind()==io::ErrorKind::InvalidData=>{
                        self.stats.corrupt_cache_reads=self.stats.corrupt_cache_reads.saturating_add(1);None
                    }
                    Err(_)=>{
                        self.stats.cache_io_errors=self.stats.cache_io_errors.saturating_add(1);None
                    }
                },
                None=>None,
            }};
            if !self.direct_reader&&packed_hit.is_none()&&cached.is_none(){
                if let (Some(cache),Some((title,numbers)),Some(location))=(&mut self.title_cache,title,copies.as_ref().and_then(|set|set.mirror_location(r.offset))){
                    cached_start=measured.then(Instant::now);
                    let block=crate::title_cache::Block{title,ordinal:numbers[index],location};
                    if forge&&self.forge_joint_reads{
                        match cache.forge_available(block,r.packed_len){
                            Ok(true)=>{ssd_misses.push((index,identity,block));continue;}
                            Ok(false)=>{},
                            Err(e) if e.kind()==io::ErrorKind::InvalidData=>self.stats.corrupt_cache_reads=self.stats.corrupt_cache_reads.saturating_add(1),
                            Err(_)=>self.stats.cache_io_errors=self.stats.cache_io_errors.saturating_add(1),
                        }
                    }else{
                    let hit=if forge{cache.read_forge(block,r.packed_sha256,r.packed_len)}else{cache.read(block,r.packed_sha256,r.packed_len)};
                    match hit{
                        Ok(Some(bytes))=>{
                            if forge{self.stats.forge_ssd_hits=self.stats.forge_ssd_hits.saturating_add(1);}
                            cached=Some((Hit::Disk,Arc::new(bytes)));
                        },
                        Ok(None)=>{},
                        Err(e) if e.kind()==io::ErrorKind::InvalidData=>self.stats.corrupt_cache_reads=self.stats.corrupt_cache_reads.saturating_add(1),
                        Err(_)=>self.stats.cache_io_errors=self.stats.cache_io_errors.saturating_add(1),
                    }
                    }
                }
            }
            if !self.direct_reader&&packed_hit.is_none()&&cached.is_none()&&self.server_assistance&&title.is_none(){
                if let (Some(mirror),Some(location))=(&mut self.mirror,copies.as_ref().and_then(|set|set.mirror_location(r.offset))){
                    match mirror.read(location,r.packed_sha256,r.packed_len){
                        Ok(Some(bytes))=>cached=Some((Hit::Disk,Arc::new(bytes))),
                        Ok(None)=>{},
                        Err(e) if e.kind()==io::ErrorKind::InvalidData=>self.stats.corrupt_cache_reads=self.stats.corrupt_cache_reads.saturating_add(1),
                        Err(_)=>self.stats.cache_io_errors=self.stats.cache_io_errors.saturating_add(1),
                    }
                }
            }
            let cached_elapsed=Self::observation_elapsed(cached_start);
            let mut observed=None;
            let mut fresh=false;
            let bytes=if let Some(bytes)=packed_hit{
                self.stats.packed_ram_hits=self.stats.packed_ram_hits.saturating_add(1);
                self.observe_title_block(title,index,Stage::PackedRam,bytes.len(),packed_elapsed);bytes
            }else if let Some((hit,bytes))=cached{
                let stage=match hit{
                    Hit::Memory=>{self.stats.memory_hits=self.stats.memory_hits.saturating_add(1);Stage::PromotedRam}
                    Hit::Disk=>{self.stats.disk_hits=self.stats.disk_hits.saturating_add(1);Stage::DiskCache}
                };
                self.observe_title_block(title,index,stage,bytes.len(),cached_elapsed);
                bytes
            }else{
                if copies.is_some(){
                    copy_misses.push((index,identity));
                    continue;
                }
                fresh=true;
                let begin=self.learning.as_ref().map(|_|Instant::now());
                let b=self.sources.read(source,r.offset,r.packed_len,s.max_block_bytes)?;
                observed=begin.map(|t|t.elapsed().as_micros().min(u64::MAX as u128) as u64);
                self.stats.source_reads=self.stats.source_reads.saturating_add(1);
                self.stats.source_bytes=self.stats.source_bytes.saturating_add(b.len() as u64);
                Arc::new(b)
            };
            if bytes.len()!=r.packed_len{return Err(Error::Integrity);}
            if fresh {
                self.stats.source_digest_checks=self.stats.source_digest_checks.saturating_add(1);
                if key(bytes.as_slice())!=r.packed_sha256{return Err(Error::Integrity);}
            }
            if let (Some(us),Some(learning))=(observed,&mut self.learning){learning.observe(r.packed_sha256,us);}
            if let Some(ram)=&mut self.ram{
                if packed_hit_was_absent {ram.store_packed_verified(r.packed_sha256,Arc::clone(&bytes));}
            }
            pending.push((index,identity));
            jobs.push(Job{codec:r.codec,packed:bytes,decoded_len:r.decoded_len});
        }
        // Both lanes service only this request. A published SSD bit owns its
        // range; original sources receive only the remaining ranges. Join the
        // lanes before dispatching decode or retrying failed SSD reads.
        let mut prefetched=Vec::new();
        if !ssd_misses.is_empty(){
            use crate::storage::VerifiedFileRange;
            let ranges:Vec<_>=copy_misses.iter().map(|(index,_)|{
                let r=&requests[*index];
                VerifiedFileRange{offset:r.offset,length:r.packed_len,expected:r.packed_sha256}
            }).collect();
            let advice=!self.direct_reader&&self.server_assistance&&self.persistent.is_some()&&!pressure&&self.guard.bottleneck()==Bottleneck::Input;
            let cache=self.title_cache.as_mut().ok_or(Error::Integrity)?;
            let read_ssd=move||{
                ssd_misses.into_iter().map(|(index,identity,block)|{
                    let r=&requests[index];
                    let begin=Instant::now();
                    let read=cache.read_forge(block,r.packed_sha256,r.packed_len);
                    let elapsed=begin.elapsed().as_micros().min(u128::from(u64::MAX))as u64;
                    (index,identity,read,elapsed)
                }).collect::<Vec<_>>()
            };
            let hits=if ranges.is_empty(){read_ssd()}else{
                let set=copies.as_deref_mut().ok_or(Error::Integrity)?;
                let (reads,hits)=std::thread::scope(|scope|->Result<_,Error>{
                    let task=std::thread::Builder::new().name("forge-ssd-request".into()).spawn_scoped(scope,read_ssd)?;
                    let reads=set.read_forge_batch(&ranges,s.max_batch_bytes.min(64*1024*1024),advice);
                    let hits=task.join().map_err(|_|Error::Io(io::Error::other("SSD request worker panicked")))?;
                    Ok((reads?,hits))
                })?;
                if reads.len()!=ranges.len(){return Err(Error::Integrity);}
                prefetched=reads;
                self.observe_forge_network_lanes(set.last_network_lanes());
                self.stats.forge_joint_batches=self.stats.forge_joint_batches.saturating_add(1);
                hits
            };
            for (index,identity,hit,elapsed) in hits{
                let r=&requests[index];
                match hit{
                    Ok(Some(bytes))=>{
                        if bytes.len()!=r.packed_len{return Err(Error::Integrity);}
                        self.stats.forge_ssd_hits=self.stats.forge_ssd_hits.saturating_add(1);
                        self.stats.disk_hits=self.stats.disk_hits.saturating_add(1);
                        self.observe_title_block(title,index,Stage::DiskCache,bytes.len(),elapsed);
                        let bytes=Arc::new(bytes);
                        if let Some(ram)=&mut self.ram{ram.store_packed_verified(r.packed_sha256,Arc::clone(&bytes));}
                        pending.push((index,identity));
                        jobs.push(Job{codec:r.codec,packed:bytes,decoded_len:r.decoded_len});
                    }
                    miss=>{
                        match miss{
                            Err(e) if e.kind()==io::ErrorKind::InvalidData=>self.stats.corrupt_cache_reads=self.stats.corrupt_cache_reads.saturating_add(1),
                            Err(_)=>self.stats.cache_io_errors=self.stats.cache_io_errors.saturating_add(1),
                            _=>{},
                        }
                        copy_misses.push((index,identity));
                    }
                }
            }
        }
        if !copy_misses.is_empty(){
            use crate::storage::VerifiedFileRange;
            let ranges:Vec<_>=copy_misses.iter().map(|(index,_)|{
                let r=&requests[*index];
                VerifiedFileRange{offset:r.offset,length:r.packed_len,expected:r.packed_sha256}
            }).collect();
            let advice=!self.direct_reader&&self.server_assistance&&self.persistent.is_some()&&!pressure&&self.guard.bottleneck()==Bottleneck::Input;
            let copies=copies.ok_or(Error::Integrity)?;
            let max=s.max_batch_bytes.min(64*1024*1024);
            let verified=if forge{
                let mut reads=prefetched;
                let start=reads.len();
                if start>ranges.len(){return Err(Error::Integrity);}
                if start<ranges.len(){
                    reads.extend(copies.read_forge_batch(&ranges[start..],max,advice)?);
                    self.observe_forge_network_lanes(copies.last_network_lanes());
                }
                reads
            }else{copies.read_batch_advised(&ranges,max,advice)?};
            if verified.len()!=copy_misses.len(){return Err(Error::Integrity);}
            for ((index,identity),read) in copy_misses.into_iter().zip(verified){
                let crate::storage::ObservedRead{bytes,wait_us,advice:hint,network}=read;
                let r=&requests[index];
                if bytes.len()!=r.packed_len{return Err(Error::Integrity);}
                // Ordinary copies checked the digest; Forge copies rely on admission.
                if !self.direct_reader&&!(network&&self.server_learning){
                    if let Some(learning)=&mut self.learning{
                        learning.observe(r.packed_sha256,wait_us);
                        if let Some((title,numbers))=title{
                            learning.observe_title_block(title.index,numbers[index],network,wait_us);
                            if self.server_learning&&!network{learning.demand_read(title.index,numbers[index]);}
                        }
                    }
                }
                if self.observer.is_some(){
                    self.observe_title_block(title,index,if network{Stage::LanRead}else{Stage::LocalRead},bytes.len(),wait_us);
                }
                self.stats.source_reads=self.stats.source_reads.saturating_add(1);
                self.stats.source_bytes=self.stats.source_bytes.saturating_add(bytes.len() as u64);
                if forge{
                    self.stats.forge_source_reads=self.stats.forge_source_reads.saturating_add(1);
                    if network{self.stats.forge_lan_reads=self.stats.forge_lan_reads.saturating_add(1);}
                    else{self.stats.forge_local_reads=self.stats.forge_local_reads.saturating_add(1);}
                }
                else{self.stats.source_digest_checks=self.stats.source_digest_checks.saturating_add(1);}
                let bytes=Arc::new(bytes);
                let location=copies.mirror_location(r.offset);
                let block=title.zip(location).map(|((title,numbers),location)|crate::title_cache::Block{title,ordinal:numbers[index],location});
                if hint&&self.advised.len()<16&&!self.advised.iter().any(|b|b.key==r.packed_sha256&&b.location==location&&b.title==block){
                    let used=self.advised.iter().map(|b|b.bytes.len()).sum::<usize>();
                    if used.saturating_add(bytes.len())<=(s.memory_bytes/16).min(4*1024*1024){
                        self.advised.push_back(AdvisedBlock{key:r.packed_sha256,bytes:Arc::clone(&bytes),location,title:block});
                    }
                }
                if let Some(ram)=&mut self.ram{
                    ram.store_packed_verified(r.packed_sha256,Arc::clone(&bytes));
                }
                pending.push((index,identity));
                jobs.push(Job{codec:r.codec,packed:bytes,decoded_len:r.decoded_len});
            }
        }
        let io_us=start.elapsed().as_micros().min(u64::MAX as u128) as u64;
        let processing_bytes=if measured{jobs.iter().map(|job|job.decoded_len as u64).sum::<u64>()}else{0};
        let processing=Instant::now();
        let result=self.pool.execute(jobs,io_us,pressure)?;
        if result.len()!=pending.len(){return Err(Error::Pool(PoolError::Worker));}
        for ((index,identity),bytes) in pending.into_iter().zip(result){
            if let Some(ram)=&mut self.ram{ram.store_decoded(identity,Arc::clone(&bytes));}
            ordered[index]=Some(bytes);
        }
        let result=ordered.into_iter().map(|b|b.ok_or(Error::Pool(PoolError::Worker))).collect::<Result<Vec<_>,_>>()?;
        let processing_us=processing.elapsed().as_micros().min(u64::MAX as u128) as u64;
        self.guard.record_success(BatchTiming{input_us:io_us,processing_us,bytes:decoded as u64});
        if processing_bytes>0{if let Some((title,_))=title{self.record_runtime_observation(title,NO_BLOCK,Stage::BatchProcessing,processing_bytes,processing_us);}}
        self.stats.completed_batches=self.stats.completed_batches.saturating_add(1);
        Ok(result)
    }
    /// Ordered cache-aware host streaming for caller-supplied independently
    /// verified ordinary-data descriptors. Shares the batch implementation,
    /// budgets, persistent workers, RAM tiers and Learning. Each window is
    /// completed before delivery; earlier windows may have been delivered
    /// when a later error occurs. This path does not prefetch.
    pub fn read_cached_stream(
        &mut self,source:&str,requests:&[Request],window_items:usize,pressure:bool,
        mut deliver:impl FnMut(SharedBytes)->io::Result<()>,
    )->Result<(),Error>{
        let s=self.settings;
        let config=PoolConfig{max_workers:s.max_workers,max_jobs:s.max_jobs,
            max_input_bytes:s.max_batch_bytes,max_output_bytes:s.max_batch_bytes,
            decoder:Limits{max_input:s.max_block_bytes,max_output:s.max_block_bytes}};
        if window_items==0||window_items>s.max_jobs{
            self.guard.record_failure(false);self.quiet_batches=0;
            return Err(Error::Budget);
        }
        let mut remaining=requests;
        while !remaining.is_empty(){
            let n=match crate::host_stream::window_prefix(remaining,config,window_items){
                Ok(n)=>n,
                Err(e)=>{self.guard.record_failure(false);self.quiet_batches=0;return Err(e);}
            };
            let (window,rest)=remaining.split_at(n);
            for bytes in self.read_batch(source,window,pressure)?{
                if let Err(e)=deliver(bytes){
                    self.guard.record_failure(false);self.quiet_batches=0;
                    return Err(Error::Io(e));
                }
            }
            remaining=rest;
        }
        Ok(())
    }
    /// Explicit ordinary host stream; uses the same adaptive worker pool
    /// and verified packed RAM/disk cache tiers. Producer prefetch is bounded
    /// by three windows. The consumer may reuse decoded associations after
    /// the packed input has been verified; no persistent writes.
    pub fn read_host_stream<S:crate::storage::ReadSource+Send>(
        &mut self,source:&mut S,requests:&[Request],window_items:usize,pressure:bool,
        deliver:impl FnMut(SharedBytes)->io::Result<()>,
    )->Result<(),Error>{
        if self.ram_forge_title.is_some(){self.clear_ram();self.ram_forge_title=None;}
        let s=self.settings;
        let config=PoolConfig{max_workers:s.max_workers,max_jobs:s.max_jobs,
            max_input_bytes:s.max_batch_bytes,max_output_bytes:s.max_batch_bytes,
            decoder:Limits{max_input:s.max_block_bytes,max_output:s.max_block_bytes}};
        let pressure=pressure||self.guard.pressure();
        if pressure{self.adjust_ram(true);}
        let pool=&mut self.pool;let guard=&mut self.guard;let stats=&mut self.stats;
        use crate::host_stream::{ReadOrigin,ReadObservation,read_verified,stream_with_reader};
        let learning=&mut self.learning;
        let (mut packed_ram,mut decoded_ram)=match self.ram.as_mut(){
            Some(ram)=>{let (p,d)=ram.split();(Some(p),Some(d))}
            None=>(None,None),
        };
        let persistent=&mut self.persistent;
        let length=source.len();
        let result=stream_with_reader(length,requests,config,window_items,|r|{
            // No lock or caller-owned source catalogue is shared with the
            // decoder. The producer owns the encoded cache lookup context.
            if let Some(bytes)=packed_ram.as_mut().and_then(|ram|ram.get_shared(&r.packed_sha256)){
                if bytes.len()!=r.packed_len{return Err(Error::Integrity);}
                return Ok((bytes,ReadObservation{key:r.packed_sha256,decoded:r.decoded_sha256,wait_us:0,bytes:r.packed_len,
                    origin:ReadOrigin::PackedRam,cache_error:None}));
            }
            let mut cache_error=None;
            if let Some((cache,_))=persistent.as_mut(){
                match cache.get_exact_len(&r.packed_sha256,r.packed_len){
                    Ok(Some((hit,bytes)))=>{
                        if let Some(ram)=packed_ram.as_mut(){ram.insert_shared(r.packed_sha256,Arc::clone(&bytes));}
                        let origin=match hit{Hit::Memory=>ReadOrigin::Memory,Hit::Disk=>ReadOrigin::Disk};
                        return Ok((bytes,ReadObservation{key:r.packed_sha256,decoded:r.decoded_sha256,wait_us:0,bytes:r.packed_len,
                            origin,cache_error:None}));
                    }
                    Ok(None)=>{}
                    Err(e)=>cache_error=Some(e.kind()),
                }
            }
            let (bytes,mut observed)=read_verified(source,r,s.max_block_bytes)?;
            observed.cache_error=cache_error;
            if let Some(ram)=packed_ram.as_mut(){ram.insert_shared(r.packed_sha256,Arc::clone(&bytes));}
            Ok((bytes,observed))
        },|jobs,io_us,observations|{
            if pressure{guard.record_pressure();}
            let decoded=jobs.iter().map(|j|j.decoded_len as u64).sum();
            // Count consumed windows, not discarded producer prefetch.
            // Cache hits never become source-read Learning observations.
            for observed in observations{
                if let Some(kind)=observed.cache_error{
                    if kind==io::ErrorKind::InvalidData{
                        stats.corrupt_cache_reads=stats.corrupt_cache_reads.saturating_add(1);
                    }else{stats.cache_io_errors=stats.cache_io_errors.saturating_add(1);}
                }
                match observed.origin{
                    ReadOrigin::Source=>{
                        stats.source_reads=stats.source_reads.saturating_add(1);
                        stats.source_bytes=stats.source_bytes.saturating_add(observed.bytes as u64);
                        stats.source_digest_checks=stats.source_digest_checks.saturating_add(1);
                        if let Some(l)=learning.as_mut(){l.observe(observed.key,observed.wait_us);}
                    }
                    ReadOrigin::PackedRam=>stats.packed_ram_hits=stats.packed_ram_hits.saturating_add(1),
                    ReadOrigin::Memory=>stats.memory_hits=stats.memory_hits.saturating_add(1),
                    ReadOrigin::Disk=>stats.disk_hits=stats.disk_hits.saturating_add(1),
                }
            }
            let start=Instant::now();
            let out=if let Some(cache)=decoded_ram.as_mut(){
                if jobs.len()!=observations.len(){return Err(Error::Pool(PoolError::Worker));}
                let mut ordered=vec![None;jobs.len()];
                let mut pending=Vec::new();
                let mut missing=Vec::new();
                for (i,(job,observed)) in jobs.into_iter().zip(observations).enumerate(){
                    let identity=DecodedIdentity{codec:job.codec,packed_len:job.packed.len(),
                        decoded_len:job.decoded_len,packed:observed.key,
                        decoded:observed.decoded};
                    if let Some(bytes)=cache.get(identity){
                        if bytes.len()!=identity.decoded_len{return Err(Error::Integrity);}
                        stats.decoded_ram_hits=stats.decoded_ram_hits.saturating_add(1);
                        ordered[i]=Some(bytes);
                    }else{
                        pending.push((i,identity));missing.push(job);
                    }
                }
                let results=pool.execute(missing,io_us,pressure)?;
                if results.len()!=pending.len(){return Err(Error::Pool(PoolError::Worker));}
                for ((i,identity),bytes) in pending.into_iter().zip(results){
                    if bytes.len()!=identity.decoded_len{return Err(Error::Pool(PoolError::Worker));}
                    cache.store(identity,Arc::clone(&bytes));ordered[i]=Some(bytes);
                }
                ordered.into_iter().collect::<Option<Vec<_>>>().ok_or(Error::Pool(PoolError::Worker))?
            }else{pool.execute(jobs,io_us,pressure)?};
            let processing_us=start.elapsed().as_micros().min(u64::MAX as u128) as u64;
            guard.record_success(BatchTiming{input_us:io_us,processing_us,bytes:decoded});
            stats.completed_batches=stats.completed_batches.saturating_add(1);
            Ok(out)
        },deliver);
        if let Err(e)=&result{self.guard.record_failure(matches!(e,Error::Integrity));}
        if result.is_ok()&&!pressure&&!requests.is_empty(){self.adjust_ram(false);}
        else if result.is_err(){self.quiet_batches=0;}
        result
    }
    /// Explicit store only. Reserve persistent budget before writing; no refund
    /// after a failed write. Local settings take precedence over suggestions.
    pub fn store(&mut self,k:Key,bytes:SharedBytes,mut policy:Policy,mut proposal:Proposal)->Result<Store,Error>{
        if bytes.is_empty() || bytes.len()>self.settings.max_block_bytes || key(bytes.as_slice())!=k{
            return Err(Error::Integrity);
        }
        policy=self.guard.restrict(policy);
        let remaining=self.cache_snapshot().map_or(0,|s|s.remaining_capacity);
        let Some((cache,ledger))=&mut self.persistent else{return Ok(Store::Denied);};
        policy.local_writes_allowed &= self.settings.local_writes_allowed;
        policy.remaining_write_budget=policy.remaining_write_budget.min(ledger.remaining()).min(cache.remaining_write_budget());
        policy.remaining_capacity=policy.remaining_capacity.min(remaining);
        proposal.bytes=u64::try_from(bytes.len()).map_err(|_|Error::Budget)?;
        if !policy.allows_offer(proposal){return Ok(Store::Denied);}
        if cache.verify_disk_entry(&k)?{return Ok(Store::Existing);}
        match policy.evaluate(proposal){
            Decision::Deny=>return Ok(Store::Denied),
            Decision::Review=>return Ok(Store::Review),
            Decision::Permit=>{}
        }
        cache.check_new_entry(&k,bytes.len())?;
        ledger.reserve(proposal.bytes)?;
        Ok(cache.store_verified(k,bytes,policy,proposal)?)
    }
    /// Explicit private-cache maintenance, subject to all local vetoes.
    /// Does not refund past writes, remove valid entries or access originals.
    pub fn repair_cache_entry(&mut self,k:&Key,policy:Policy)->Result<bool,Error>{
        let policy=self.guard.restrict(policy);
        if !self.settings.local_writes_allowed||!policy.local_writes_allowed
            ||policy.paused||policy.foreground_active||policy.foreground_pressure
            ||matches!(policy.mode,crate::cache_policy::Mode::Disabled|crate::cache_policy::Mode::LearnOnly){
            return Ok(false);
        }
        let Some((cache,_))=&mut self.persistent else{return Ok(false);};
        Ok(cache.remove_corrupt(k,true)?)
    }
    pub fn inventory(&self,max_entries:usize)->Result<Option<crate::inventory::Inventory>,Error>{
        self.persistent.as_ref().map(|(cache,_)|cache.inventory(max_entries)).transpose().map_err(Error::Io)
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use crate::{cache_policy::{Mode,FillSource},disk_cache::DiskCache,source_catalog::SourceKind,
        storage::MemorySource,source_view::CallbackSource};
    use std::{fs,path::PathBuf,sync::atomic::{AtomicU64,Ordering}};
    static NEXT:AtomicU64=AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp{fn new()->Self{let p=std::env::temp_dir().join(format!("monkey-controller-{}-{}",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
        fs::create_dir(&p).unwrap();Self(p)}}
    impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
    fn settings()->Settings{Settings{max_workers:2,initial_workers:1,max_jobs:8,max_block_bytes:1024,
        max_batch_bytes:8192,memory_bytes:64,memory_entries:4,disk_bytes:128,write_budget:16,local_writes_allowed:true}}
    fn raw(b:&[u8])->Request{Request{offset:0,packed_len:b.len(),decoded_len:b.len(),codec:Codec::Raw,
        packed_sha256:key(b),decoded_sha256:key(b)}}
    fn policy()->Policy{Policy{mode:Mode::Automatic,local_writes_allowed:true,paused:false,
        foreground_active:false,foreground_pressure:false,allow_local_background:true,allow_network_idle:true,
        source_available:true,remaining_write_budget:128,remaining_capacity:128}}
    fn proposal()->Proposal{Proposal{source:FillSource::LocalRemovable,bytes:0,already_ready:false,
        repeated_io_wait:true,manually_approved:false}}
    fn persistent(t:&Temp,s:Settings,create:bool)->(LayeredCache,BudgetLedger){
        let disk=DiskCache::open(&t.0.join("cache"),s.disk_bytes,s.max_block_bytes,s.write_budget).unwrap();
        let ledger=if create{BudgetLedger::create(&t.0.join("ledger"),s.write_budget)}else{BudgetLedger::open(&t.0.join("ledger"))}.unwrap();
        (LayeredCache::new(disk,s.memory_bytes,s.memory_entries),ledger)
    }
    #[test] fn server_advice_obeys_idle_policy_and_persistent_budget(){
        let t=Temp::new();let s=settings();
        let mut c=Controller::new(s,SourceCatalog::new(1),Some(persistent(&t,s,true))).unwrap();
        let bytes=Arc::new(b"abcd".to_vec());
        c.set_server_assistance(true);
        c.advised.push_back(AdvisedBlock{key:key(&bytes),bytes:Arc::clone(&bytes),location:None,title:None});
        c.set_server_assistance(true);
        assert_eq!(c.advised_pending(),1);
        c.set_workload(true,false);
        assert!(c.advised_step().unwrap().is_none());
        assert_eq!(c.advised_pending(),1);
        c.set_workload(false,true);
        assert!(c.advised_step().unwrap().is_none());
        c.set_workload(false,false);
        assert_eq!(c.advised_step().unwrap(),Some(Store::Written));
        assert_eq!(c.remaining_write_budget(),Some(12));
        c.advised.push_back(AdvisedBlock{key:key(&bytes),bytes:Arc::clone(&bytes),location:None,title:None});
        assert_eq!(c.advised_step().unwrap(),Some(Store::Existing));
        assert_eq!(c.remaining_write_budget(),Some(12));
        let other=Arc::new(vec![8;13]);
        c.advised.push_back(AdvisedBlock{key:key(&other),bytes:other,location:None,title:None});
        assert_eq!(c.advised_step().unwrap(),Some(Store::Denied));
        c.advised.push_back(AdvisedBlock{key:key(&bytes),bytes,location:None,title:None});
        c.set_server_assistance(false);
        assert_eq!(c.advised_pending(),0);
    }
    #[test] fn reclaim_restores_shared_capacity_without_refunding_writes(){
        use crate::{sparse_mirror::{MirrorPool,Location},title_cache::{Title,Block,TitleCache}};
        let t=Temp::new();let s=Settings{disk_bytes:6,..settings()};
        let title=Title{index:[13;32],blocks:1};
        let block=Block{title,ordinal:0,location:Location{volume:[14;32],volume_len:8,offset:0}};
        let mut c=Controller::new(s,SourceCatalog::new(1),Some(persistent(&t,s,true))).unwrap();
        c.attach_sparse_mirror(MirrorPool::open(&t.0.join("mirror")).unwrap()).unwrap();
        c.attach_title_cache(TitleCache::open(&t.0.join("title-state")).unwrap()).unwrap();
        c.configure_shared_capacity().unwrap();
        let bytes=Arc::new(b"abcd".to_vec());let k=key(&bytes);
        assert_eq!(c.store_title_block(block,k,Arc::clone(&bytes),policy(),proposal()).unwrap(),Store::Written);
        assert_eq!(c.cache_snapshot().unwrap().remaining_capacity,2);
        drop(c);
        let disk=DiskCache::open(&t.0.join("cache"),2,s.max_block_bytes,s.write_budget).unwrap();
        let ledger=BudgetLedger::open(&t.0.join("ledger")).unwrap();
        let mut c=Controller::new(s,SourceCatalog::new(1),Some((LayeredCache::new(disk,s.memory_bytes,s.memory_entries),ledger))).unwrap();
        c.attach_sparse_mirror(MirrorPool::open(&t.0.join("mirror")).unwrap()).unwrap();
        c.attach_title_cache(TitleCache::open(&t.0.join("title-state")).unwrap()).unwrap();
        c.configure_shared_capacity().unwrap();
        assert_eq!(c.cache_snapshot().unwrap().remaining_capacity,2);
        c.set_workload(true,false);assert!(c.reclaim_title_cache(title).is_err());
        c.set_workload(false,true);assert!(c.reclaim_title_cache(title).is_err());
        c.set_workload(false,false);c.set_maintenance_paused(true);
        assert!(c.reclaim_title_cache(title).is_err());
        c.set_maintenance_paused(false);
        c.invalidate_title_cache(title).unwrap();
        assert_eq!(c.cache_snapshot().unwrap().remaining_capacity,2);
        assert_eq!(c.reclaim_title_cache(title).unwrap(),4);
        assert_eq!(c.cache_snapshot().unwrap().remaining_capacity,6);
        assert_eq!(c.remaining_write_budget(),Some(12));
        assert_eq!(c.store_title_block(block,k,bytes,policy(),proposal()).unwrap(),Store::Written);
        assert_eq!(c.remaining_write_budget(),Some(8));
    }
    #[test] fn bnp2_advice_to_sparse_mirror_and_next_read(){
        use crate::{bananapipe::Bnp2Location,sparse_mirror::MirrorPool,storage::{CopyEndpoint,FileCopySet}};
        use std::{io::{Read,Write},net::{Ipv4Addr,SocketAddr,TcpListener}};
        let t=Temp::new();let s=Settings{memory_bytes:128,..settings()};
        let mut c=Controller::new(s,SourceCatalog::new(1),Some(persistent(&t,s,true))).unwrap();
        c.attach_sparse_mirror(MirrorPool::open(&t.0.join("mirror")).unwrap()).unwrap();
        let listener=TcpListener::bind((Ipv4Addr::LOCALHOST,0)).unwrap();
        let SocketAddr::V4(address)=listener.local_addr().unwrap()else{panic!("IPv4 required")};
        let peer=std::thread::spawn(move||{
            let(mut socket,_)=listener.accept().unwrap();
            socket.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
            for expected in [2u32,3,5]{
                let mut h=[0;28];socket.read_exact(&mut h).unwrap();
                assert_eq!(&h[..4],b"BNP2");
                assert_eq!(u32::from_be_bytes(h[4..8].try_into().unwrap()),expected);
                let mut path=vec![0;u32::from_be_bytes(h[20..24].try_into().unwrap())as usize];
                socket.read_exact(&mut path).unwrap();assert_eq!(path,b"data");
                let payload:&[u8]=if expected==2{b""}else{b"abcd"};
                let mut r=[0;24];r[..4].copy_from_slice(b"BNP2");r[8..12].copy_from_slice(&h[8..12]);
                let length=4u64|if expected==5{1u64<<63}else{0};
                r[12..20].copy_from_slice(&length.to_be_bytes());
                r[20..24].copy_from_slice(&(payload.len()as u32).to_be_bytes());
                socket.write_all(&r).unwrap();socket.write_all(payload).unwrap();
            }
        });
        let (mut copies,_)=FileCopySet::prepare_mixed_verified(&[CopyEndpoint::BananaPipe(
            Bnp2Location::new(address,"data".into()).unwrap())],4,key(b"abcd")).unwrap();
        c.set_server_assistance(true);
        // Establish a deterministic input bottleneck without timing the test host.
        for _ in 0..4{c.guard.record_success(BatchTiming{input_us:100000,processing_us:1,bytes:4});}
        assert_eq!(c.bottleneck(),Bottleneck::Input);
        assert_eq!(c.read_file_copies(&mut copies,&[raw(b"abcd")],false).unwrap()[0].as_slice(),b"abcd");
        assert_eq!(c.advised_pending(),1);
        assert_eq!(c.advised_step().unwrap(),Some(Store::Written));
        assert_eq!(c.sparse_mirror_usage(),Some((4,1)));
        assert_eq!(c.read_file_copies(&mut copies,&[raw(b"abcd")],false).unwrap()[0].as_slice(),b"abcd");
        assert_eq!(c.stats().source_reads,1);
        assert_eq!(c.stats().disk_hits,1);
        peer.join().unwrap();
    }
    #[test] fn bnp2_advice_to_title_bitmap_and_next_read(){
        use crate::{bananapipe::Bnp2Location,title_cache::{Title,TitleCache},storage::{CopyEndpoint,FileCopySet}};
        use std::{io::{Read,Write},net::{Ipv4Addr,SocketAddr,TcpListener}};
        let t=Temp::new();let s=Settings{memory_bytes:128,..settings()};
        let mut c=Controller::new(s,SourceCatalog::new(1),Some(persistent(&t,s,true))).unwrap();
        c.attach_title_cache(TitleCache::open(&t.0.join("title-state")).unwrap()).unwrap();
        let title=Title{index:[11;32],blocks:9};
        let listener=TcpListener::bind((Ipv4Addr::LOCALHOST,0)).unwrap();
        let SocketAddr::V4(address)=listener.local_addr().unwrap()else{panic!("IPv4 required")};
        let peer=std::thread::spawn(move||{
            let(mut socket,_)=listener.accept().unwrap();
            socket.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
            for expected in [2u32,3,5]{
                let mut h=[0;28];socket.read_exact(&mut h).unwrap();
                assert_eq!(&h[..4],b"BNP2");
                assert_eq!(u32::from_be_bytes(h[4..8].try_into().unwrap()),expected);
                let mut path=vec![0;u32::from_be_bytes(h[20..24].try_into().unwrap())as usize];
                socket.read_exact(&mut path).unwrap();assert_eq!(path,b"data");
                let payload:&[u8]=if expected==2{b""}else{b"abcd"};
                let mut r=[0;24];r[..4].copy_from_slice(b"BNP2");r[8..12].copy_from_slice(&h[8..12]);
                let length=4u64|if expected==5{1u64<<63}else{0};
                r[12..20].copy_from_slice(&length.to_be_bytes());
                r[20..24].copy_from_slice(&(payload.len()as u32).to_be_bytes());
                socket.write_all(&r).unwrap();socket.write_all(payload).unwrap();
            }
        });
        let (mut copies,_)=FileCopySet::prepare_mixed_verified(&[CopyEndpoint::BananaPipe(
            Bnp2Location::new(address,"data".into()).unwrap())],4,key(b"abcd")).unwrap();
        c.set_server_assistance(true);
        // Establish a deterministic input bottleneck without timing the test host.
        for _ in 0..4{c.guard.record_success(BatchTiming{input_us:100000,processing_us:1,bytes:4});}
        assert_eq!(c.bottleneck(),Bottleneck::Input);
        assert_eq!(c.read_title_copies(&mut copies,&[raw(b"abcd")],title,&[8],false).unwrap()[0].as_slice(),b"abcd");
        assert_eq!(c.advised_pending(),1);
        assert_eq!(c.advised_step().unwrap(),Some(Store::Written));
        assert_eq!(c.title_cache_usage(),Some((4,1)));
        assert_eq!(c.read_title_copies(&mut copies,&[raw(b"abcd")],title,&[8],false).unwrap()[0].as_slice(),b"abcd");
        assert_eq!(c.stats().source_reads,1);
        assert_eq!(c.stats().disk_hits,1);
        assert_eq!(c.title_cached_blocks(title),Some(1));
        c.invalidate_title_cache(title).unwrap();
        assert_eq!(c.title_cached_blocks(title),Some(0));
        assert_eq!(c.title_cache_usage(),Some((4,0)));
        peer.join().unwrap();
    }
    #[test] fn forge_bnp2_advice_to_title_bitmap_and_next_read(){
        use crate::{bananapipe::Bnp2Location,title_cache::{Title,TitleCache},storage::{CopyEndpoint,FileCopySet}};
        use std::{io::{Read,Write},net::{Ipv4Addr,SocketAddr,TcpListener}};
        let t=Temp::new();let s=Settings{memory_bytes:128,..settings()};
        let mut c=Controller::new(s,SourceCatalog::new(1),Some(persistent(&t,s,true))).unwrap();
        c.attach_title_cache(TitleCache::open(&t.0.join("title-state")).unwrap()).unwrap();
        let title=Title{index:[11;32],blocks:9};
        let listener=TcpListener::bind((Ipv4Addr::LOCALHOST,0)).unwrap();
        let SocketAddr::V4(address)=listener.local_addr().unwrap()else{panic!("IPv4 required")};
        let peer=std::thread::spawn(move||{
            let(mut socket,_)=listener.accept().unwrap();
            socket.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
            for expected in [2u32,3,5]{
                let mut h=[0;28];socket.read_exact(&mut h).unwrap();
                assert_eq!(&h[..4],b"BNP2");
                assert_eq!(u32::from_be_bytes(h[4..8].try_into().unwrap()),expected);
                let mut path=vec![0;u32::from_be_bytes(h[20..24].try_into().unwrap())as usize];
                socket.read_exact(&mut path).unwrap();assert_eq!(path,b"data");
                let payload:&[u8]=if expected==2{b""}else{b"abcd"};
                let mut r=[0;24];r[..4].copy_from_slice(b"BNP2");r[8..12].copy_from_slice(&h[8..12]);
                let length=4u64|if expected==5{1u64<<63}else{0};
                r[12..20].copy_from_slice(&length.to_be_bytes());
                r[20..24].copy_from_slice(&(payload.len()as u32).to_be_bytes());
                socket.write_all(&r).unwrap();socket.write_all(payload).unwrap();
            }
        });
        let (mut copies,_)=FileCopySet::prepare_mixed_verified(&[CopyEndpoint::BananaPipe(
            Bnp2Location::new(address,"data".into()).unwrap())],4,key(b"abcd")).unwrap();
        c.set_server_assistance(true);
        c.enable_learning(16,1).unwrap();
        c.set_server_learning(true);
        // Establish a deterministic input bottleneck without timing the test host.
        for _ in 0..4{c.guard.record_success(BatchTiming{input_us:100000,processing_us:1,bytes:4});}
        assert_eq!(c.bottleneck(),Bottleneck::Input);
        assert_eq!(c.read_forge_title_copies(&mut copies,&[raw(b"abcd")],title,&[8],false).unwrap()[0].as_slice(),b"abcd");
        assert_eq!(c.advised_pending(),1);
        assert_eq!(c.advised_step().unwrap(),Some(Store::Written));
        assert_eq!(c.title_cache_usage(),Some((4,1)));
        assert_eq!(c.read_forge_title_copies(&mut copies,&[raw(b"abcd")],title,&[8],false).unwrap()[0].as_slice(),b"abcd");
        assert_eq!(c.stats().source_reads,1);
        assert_eq!(c.stats().disk_hits,1);
        assert_eq!(c.stats().source_digest_checks,0);
        assert_eq!(c.stats().forge_source_reads,1);
        assert_eq!(c.stats().forge_ssd_hits,1);
        assert_eq!(c.learning_report().unwrap().reads,0);
        assert_eq!(c.learning_block_changes(),0);
        assert_eq!(c.title_cached_blocks(title),Some(1));
        c.invalidate_title_cache(title).unwrap();
        assert_eq!(c.title_cached_blocks(title),Some(0));
        assert_eq!(c.title_cache_usage(),Some((4,0)));
        peer.join().unwrap();
    }
    #[test] fn sparse_advice_shares_capacity_and_reads_by_verified_volume(){
        use crate::{sparse_mirror::{MirrorPool,Location},storage::FileCopySet};
        let t=Temp::new();let s=Settings{disk_bytes:6,..settings()};
        let mut c=Controller::new(s,SourceCatalog::new(1),Some(persistent(&t,s,true))).unwrap();
        c.attach_sparse_mirror(MirrorPool::open(&t.0.join("mirror")).unwrap()).unwrap();
        let data=b"abcdefgh";
        let path=t.0.join("volume");fs::write(&path,data).unwrap();
        let (mut copies,_)=FileCopySet::prepare_verified(&[path],8,key(data)).unwrap();
        c.set_server_assistance(true);
        let location=Location{volume:key(data),volume_len:8,offset:0};
        c.advised.push_back(AdvisedBlock{key:key(b"abcd"),bytes:Arc::new(b"abcd".to_vec()),location:Some(location),title:None});
        assert_eq!(c.advised_step().unwrap(),Some(Store::Written));
        assert_eq!(c.sparse_mirror_usage(),Some((4,1)));
        assert_eq!(c.remaining_write_budget(),Some(12));
        assert_eq!(c.cache_snapshot().unwrap().remaining_capacity,2);
        let r=raw(b"abcd");
        assert_eq!(c.read_file_copies(&mut copies,&[r],false).unwrap()[0].as_slice(),b"abcd");
        assert_eq!(c.stats().disk_hits,1);
        assert_eq!(c.stats().source_reads,0);
        let bytes=Arc::new(b"xyz".to_vec());
        assert_eq!(c.store(key(&bytes),bytes,policy(),proposal()).unwrap(),Store::Denied);
        drop(c);
        let s=Settings{disk_bytes:2,..s};
        let mut c=Controller::new(s,SourceCatalog::new(1),Some(persistent(&t,s,false))).unwrap();
        c.attach_sparse_mirror(MirrorPool::open(&t.0.join("mirror")).unwrap()).unwrap();
        c.set_server_assistance(true);
        assert_eq!(c.read_file_copies(&mut copies,&[raw(b"abcd")],false).unwrap()[0].as_slice(),b"abcd");
        assert_eq!(c.cache_snapshot().unwrap().remaining_capacity,2);
        assert_eq!(c.remaining_write_budget(),Some(12));
    }
    #[test] fn integrity_constructor_requires_independent_digests(){
        let data=b"ordinary sample";
        let packed=zstd::bulk::compress(data,3).unwrap();
        let spec=IntegritySpec{packed:PackedCheck::Sha256(key(&packed)),decoded_sha256:Some(key(data))};
        let r=Request::from_integrity(0,packed.len(),data.len(),Codec::Zstd,spec).unwrap();
        assert_eq!(r.packed_sha256,key(&packed));assert_eq!(r.decoded_sha256,key(data));
        let mut sources=SourceCatalog::new(1);
        sources.register("ordinary".into(),SourceKind::Local,MemorySource(&packed)).unwrap();
        let mut c=Controller::new(settings(),sources,None).unwrap();
        assert_eq!(c.read_batch("ordinary",&[r],false).unwrap()[0].as_slice(),data);
        for check in [PackedCheck::Crc32(0),PackedCheck::CheckedZstdFrame,
            PackedCheck::Sha256AndCheckedZstdFrame(key(&packed))]{
            assert!(matches!(Request::from_integrity(0,packed.len(),data.len(),Codec::Zstd,
                IntegritySpec{packed:check,..spec}),Err(Error::Integrity)));
        }
        assert!(matches!(Request::from_integrity(0,packed.len(),data.len(),Codec::Zstd,
            IntegritySpec{decoded_sha256:None,..spec}),Err(Error::Integrity)));
        assert!(matches!(Request::from_integrity(u64::MAX,1,1,Codec::Raw,spec),Err(Error::Budget)));
    }
    #[test] fn error_chain_preserves_original_cause(){
        use std::error::Error as _;
        let e=Error::Pool(PoolError::Decode(crate::decoder::DecodeError::SizeMismatch));
        let pool=e.source().unwrap();
        assert!(pool.downcast_ref::<PoolError>().is_some());
        assert_eq!(pool.source().unwrap().downcast_ref::<crate::decoder::DecodeError>(),
            Some(&crate::decoder::DecodeError::SizeMismatch));
        assert!(Error::Integrity.source().is_none());
    }
    #[test] fn status_snapshot_does_not_read_or_write(){
        let t=Temp::new();let s=settings();
        let reads=std::cell::Cell::new(0);
        let mut sources=SourceCatalog::new(2);
        sources.register("ordinary".into(),SourceKind::Local,CallbackSource::new(3,|_:u64,b:&mut[u8]|{
            reads.set(reads.get()+1);b.copy_from_slice(b"abc");Ok(())
        })).unwrap();
        let disk=DiskCache::open(&t.0.join("cache"),s.disk_bytes,s.max_block_bytes,s.write_budget).unwrap();
        let ledger=BudgetLedger::create(&t.0.join("ledger"),s.write_budget).unwrap();
        let cache=LayeredCache::new(disk,16,s.memory_entries);
        let mut c=Controller::new(s,sources,Some((cache,ledger))).unwrap();
        c.enable_ram_tiers(16,16).unwrap();c.enable_learning(8,100).unwrap();
        c.set_maintenance_paused(true);c.set_workload(true,true);
        for _ in 0..5{
            let status=c.status();
            assert!(status.maintenance_paused&&status.foreground_busy&&status.resource_pressure);
            assert_eq!(status.source_occupancy,(1,2));
            assert_eq!(status.ram_capacity,(4,4));
            assert_eq!(status.remaining_write_budget,Some(16));
            assert_eq!(status.learning_occupancy,Some((0,8)));
            assert_eq!(status.cache.unwrap().disk_bytes,0);
            assert_eq!(c.source_status("ordinary").unwrap().reads.successful_reads,0);
            assert!(c.source_status("missing").is_none());
            assert_eq!(c.source_statuses(),vec![c.source_status("ordinary").unwrap()]);
        }
        assert_eq!(reads.get(),0);
        c.read_batch("ordinary",&[raw(b"abc")],false).unwrap();
        let status=c.status();
        assert_eq!(status.stats.source_reads,1);
        assert_eq!(status.learning.unwrap().reads,1);
        assert_eq!(status.remaining_write_budget,Some(16));
        assert_eq!(reads.get(),1);
    }
    #[test] fn local_and_callback_sources(){
        let mut sources=SourceCatalog::new(2);
        sources.register("local".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        sources.register("external".into(),SourceKind::External,CallbackSource::new(3,|_:u64,b:&mut[u8]|{
            b.copy_from_slice(b"xyz");Ok(())})).unwrap();
        let mut c=Controller::new(settings(),sources,None).unwrap();
        assert_eq!(c.read_batch("local",&[raw(b"abc")],false).unwrap()[0].as_slice(),b"abc");
        assert_eq!(c.read_batch("external",&[raw(b"xyz")],false).unwrap()[0].as_slice(),b"xyz");
        assert_eq!(c.stats().source_reads,2);
    }
    #[test] fn ordinary_compressed_file_copies_share_controller_cache_and_order(){
        use crate::storage::{CopyMode,FileCopySet};
        let t=Temp::new();
        let raw_bytes=b"abc";
        let decoded=b"ordinary compressed content";
        let packed=zstd::bulk::compress(decoded,1).unwrap();
        let mut input=raw_bytes.to_vec();input.extend_from_slice(&packed);
        let paths:Vec<_>=(0..3).map(|i|t.0.join(format!("copy-{i}"))).collect();
        for p in &paths{fs::write(p,&input).unwrap();}
        let compressed=Request{offset:3,packed_len:packed.len(),decoded_len:decoded.len(),
            codec:Codec::Zstd,packed_sha256:key(&packed),decoded_sha256:key(decoded)};
        let requests=[compressed,raw(raw_bytes)];
        for (n,mode) in [(1,CopyMode::Single),(2,CopyMode::Dual),(3,CopyMode::MultiSource)]{
            let mut copies=FileCopySet::open(&paths[..n]).unwrap();
            assert_eq!(copies.mode(),mode);
            let mut c=Controller::new(settings(),SourceCatalog::new(1),None).unwrap();
            c.enable_ram_tiers(0,64).unwrap();
            let first=c.read_file_copies(&mut copies,&requests,false).unwrap();
            assert_eq!(first[0].as_slice(),decoded);
            assert_eq!(first[1].as_slice(),raw_bytes);
            let second=c.read_file_copies(&mut copies,&requests,false).unwrap();
            assert_eq!(second,first);
            assert_eq!(c.stats().source_reads,2);
            assert_eq!(c.stats().decoded_ram_hits,2);
        }
        for p in &paths{fs::write(p,vec![0;input.len()]).unwrap();}
        let mut copies=FileCopySet::open(&paths).unwrap();
        let mut c=Controller::new(settings(),SourceCatalog::new(1),None).unwrap();
        assert!(c.read_file_copies(&mut copies,&requests,false).is_err());
        assert_eq!(c.stats().completed_batches,0);
    }
    #[test] fn direct_learning_counts_successful_title_requests_only(){
        let t=Temp::new();
        let path=t.0.join("direct");
        fs::write(&path,b"abc").unwrap();
        let mut copies=crate::storage::FileCopySet::open(&[path]).unwrap();
        let mut c=Controller::new(settings(),SourceCatalog::new(1),None).unwrap();
        c.set_direct_reader(true);
        c.enable_learning(16,1).unwrap();
        let title=crate::title_cache::Title{index:[7;32],blocks:5};
        for _ in 0..2{
            c.read_title_copies(&mut copies,&[raw(b"abc")],title,&[4],false).unwrap();
        }
        assert!(c.read_title_copies(&mut copies,&[raw(b"abcd")],title,&[4],false).is_err());
        assert_eq!(c.learning_frequent_blocks(title.index),vec![(4,2,None)]);
        assert_eq!(c.learning_report().unwrap().reads,0);
    }
    #[test] fn direct_reader_bypasses_existing_disk_blocks_and_restores_policy(){
        use crate::storage::FileCopySet;
        let t=Temp::new();let s=settings();
        let mut c=Controller::new(s,SourceCatalog::new(1),Some(persistent(&t,s,true))).unwrap();
        let path=t.0.join("original");
        fs::write(&path,b"abc").unwrap();
        let mut copies=FileCopySet::open(&[path]).unwrap();
        assert_eq!(c.store(key(b"abc"),Arc::new(b"abc".to_vec()),policy(),proposal()).unwrap(),Store::Written);
        let budget=c.remaining_write_budget();
        let old=c.session_policy();
        c.set_direct_reader(true);
        assert_eq!(c.read_file_copies(&mut copies,&[raw(b"abc")],false).unwrap()[0].as_slice(),b"abc");
        assert_eq!(c.stats().source_reads,1);
        assert_eq!(c.stats().disk_hits,0);
        c.restore_session_policy(old).unwrap();
        assert_eq!(c.read_batch("unused",&[raw(b"abc")],false).unwrap()[0].as_slice(),b"abc");
        assert_eq!(c.remaining_write_budget(),budget);
    }
    #[test] fn persistent_budget_and_verified_cache(){
        let t=Temp::new();let s=settings();let b=Arc::new(b"abc".to_vec());let k=key(b.as_slice());
        let mut c=Controller::new(s,SourceCatalog::new(1),Some(persistent(&t,s,true))).unwrap();
        assert_eq!(c.store(k,Arc::clone(&b),policy(),proposal()).unwrap(),Store::Written);
        assert_eq!(c.store(k,b,policy(),proposal()).unwrap(),Store::Existing);
        assert_eq!(c.remaining_write_budget(),Some(13));drop(c);
        let mut c=Controller::new(s,SourceCatalog::new(1),Some(persistent(&t,s,false))).unwrap();
        assert_eq!(c.remaining_write_budget(),Some(13));
        assert_eq!(c.read_batch("unused",&[raw(b"abc")],false).unwrap()[0].as_slice(),b"abc");
        assert_eq!(c.stats().disk_hits,1);
        c.read_batch("unused",&[raw(b"abc")],false).unwrap();
        assert_eq!(c.stats().memory_hits,1);
        assert_eq!(c.inventory(8).unwrap().unwrap().location(&k),Some(3));
    }
    #[test] fn local_veto_prevents_reservation(){
        let t=Temp::new();let s=Settings{local_writes_allowed:false,..settings()};
        let mut c=Controller::new(s,SourceCatalog::new(1),Some(persistent(&t,s,true))).unwrap();
        assert_eq!(c.store(key(b"abc"),Arc::new(b"abc".to_vec()),policy(),proposal()).unwrap(),Store::Denied);
        assert_eq!(c.remaining_write_budget(),Some(16));
    }
    #[test] fn corrupt_cache_falls_back_to_selected_source_without_writing(){
        let t=Temp::new();let s=settings();let k=key(b"abc");
        let mut c=Controller::new(s,SourceCatalog::new(1),Some(persistent(&t,s,true))).unwrap();
        c.store(k,Arc::new(b"abc".to_vec()),policy(),proposal()).unwrap();drop(c);
        let entry=fs::read_dir(t.0.join("cache")).unwrap().next().unwrap().unwrap().path();
        fs::write(&entry,b"bad").unwrap();
        let mut sources=SourceCatalog::new(1);
        sources.register("local".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        let mut c=Controller::new(s,sources,Some(persistent(&t,s,false))).unwrap();
        assert_eq!(c.read_batch("local",&[raw(b"abc")],false).unwrap()[0].as_slice(),b"abc");
        assert_eq!(c.stats().corrupt_cache_reads,1);
        assert_eq!(c.stats().source_reads,1);
        assert_eq!(c.remaining_write_budget(),Some(13));
        assert_eq!(fs::read(entry).unwrap(),b"bad");
    }
    #[test] fn oversized_disk_capacity_rejected_without_deletion(){
        let t=Temp::new();let s=settings();
        let mut disk=DiskCache::open(&t.0.join("cache"),s.disk_bytes+1,s.max_block_bytes,s.write_budget).unwrap();
        disk.store(&key(b"abc"),b"abc").unwrap();
        let ledger=BudgetLedger::create(&t.0.join("ledger"),s.write_budget).unwrap();
        let cache=LayeredCache::new(disk,s.memory_bytes,s.memory_entries);
        assert!(matches!(Controller::new(s,SourceCatalog::new(1),Some((cache,ledger))),Err(Error::Budget)));
        let disk=DiskCache::open(&t.0.join("cache"),s.disk_bytes,s.max_block_bytes,s.write_budget).unwrap();
        assert_eq!(disk.read(&key(b"abc")).unwrap().unwrap(),b"abc");
    }
    #[test] fn ledger_limit_change_rejected(){
        let t=Temp::new();let s=settings();let storage=persistent(&t,s,true);
        let s=Settings{write_budget:32,..s};
        assert!(matches!(Controller::new(s,SourceCatalog::new(1),Some(storage)),Err(Error::Budget)));
    }
    #[test] fn workload_guard_denies_maintenance(){
        let t=Temp::new();let s=settings();
        let mut c=Controller::new(s,SourceCatalog::new(1),Some(persistent(&t,s,true))).unwrap();
        let b=Arc::new(b"abc".to_vec());let k=key(b.as_slice());
        c.set_workload(false,true);
        assert_eq!(c.store(k,Arc::clone(&b),policy(),proposal()).unwrap(),Store::Denied);
        c.set_workload(false,false);c.set_maintenance_paused(true);
        assert_eq!(c.store(k,Arc::clone(&b),policy(),proposal()).unwrap(),Store::Denied);
        assert_eq!(c.remaining_write_budget(),Some(16));
        c.set_maintenance_paused(false);
        assert_eq!(c.store(k,b,policy(),proposal()).unwrap(),Store::Written);
    }
    #[test] fn health_counters_include_rejected_batches(){
        let mut sources=SourceCatalog::new(1);
        sources.register("local".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        let mut c=Controller::new(settings(),sources,None).unwrap();
        c.set_workload(false,true);
        assert!(c.read_batch("local",&[raw(b"xyz")],false).is_err());
        assert!(c.read_batch("local",&[raw(b"abc")],false).is_ok());
        let r=c.guard_report();
        assert_eq!((r.successful,r.failed,r.integrity_failures,r.pressure_events),(1,1,1,2));
        assert_eq!(r.last.unwrap().bytes,3);
    }
    #[test] fn opt_in_ram_tiers_reuse_verified_descriptor(){
        let mut sources=SourceCatalog::new(1);
        sources.register("local".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        let mut c=Controller::new(settings(),sources,None).unwrap();
        assert!(c.enable_ram_tiers(64,1).is_err());
        c.enable_ram_tiers(32,32).unwrap();
        c.enable_learning(16,25_000).unwrap();
        let a=c.read_batch("local",&[raw(b"abc")],false).unwrap();
        let b=c.read_batch("local",&[raw(b"abc")],false).unwrap();
        assert!(Arc::ptr_eq(&a[0],&b[0]));
        assert_eq!(c.stats().source_reads,1);
        assert_eq!(c.stats().decoded_ram_hits,1);
        assert_eq!(c.stats().source_digest_checks,1);
        assert_eq!(c.learning_evidence(&key(b"abc")).unwrap().reads,1);
        let mut wrong=raw(b"abc");wrong.codec=Codec::Zstd;
        assert!(c.read_batch("local",&[wrong],false).is_err());
        assert_eq!(c.stats().packed_ram_hits,1);
    }
    #[test] fn shared_pool_host_stream(){
        let mut c=Controller::new(settings(),SourceCatalog::new(1),None).unwrap();
        c.enable_learning(16,100).unwrap();
        let requests=vec![raw(b"abc");5];let mut out=Vec::new();
        c.read_host_stream(&mut MemorySource(b"abc"),&requests,2,false,|b|{
            out.extend_from_slice(b.as_slice());Ok(())
        }).unwrap();
        assert_eq!(out,b"abcabcabcabcabc");
        assert_eq!(c.stats().completed_batches,3);
        assert_eq!(c.stats().source_reads,5);
        assert_eq!(c.stats().source_digest_checks,5);
        assert_eq!(c.learning_evidence(&key(b"abc")).unwrap().reads,5);
        assert_eq!(c.learning_occupancy(),Some((1,16)));
        assert_eq!(c.learning_report().unwrap().reads,5);
        assert_eq!(c.source_occupancy(),(0,1));
        assert!(c.cache_snapshot().is_none());
    }
    #[test] fn prefetched_stream_reuses_verified_packed_ram(){
        let mut c=Controller::new(settings(),SourceCatalog::new(1),None).unwrap();
        c.enable_ram_tiers(32,0).unwrap();c.enable_learning(8,100).unwrap();
        let requests=vec![raw(b"abc");5];let mut out=Vec::new();
        c.read_host_stream(&mut MemorySource(b"abc"),&requests,2,false,|b|{
            out.extend_from_slice(b.as_slice());Ok(())
        }).unwrap();
        assert_eq!(out,b"abcabcabcabcabc");
        assert_eq!(c.stats().source_reads,1);
        assert_eq!(c.stats().packed_ram_hits,4);
        assert_eq!(c.learning_report().unwrap().reads,1);
    }
    #[test] fn prefetched_stream_reuses_decoded_associations_in_order(){
        let mut c=Controller::new(settings(),SourceCatalog::new(1),None).unwrap();
        c.enable_ram_tiers(16,32).unwrap();
        let requests=[raw(b"abc"),raw(b"abc"),raw(b"abc")];
        let mut out=Vec::new();
        c.read_host_stream(&mut MemorySource(b"abc"),&requests,1,false,|b|{
            out.push(b);Ok(())
        }).unwrap();
        assert_eq!(out.len(),3);
        assert!(out.iter().all(|b|b.as_slice()==b"abc"));
        assert!(Arc::ptr_eq(&out[0],&out[1]));
        assert!(Arc::ptr_eq(&out[0],&out[2]));
        assert_eq!(c.stats().decoded_ram_hits,2);
        assert_eq!(c.stats().source_reads,1);
        assert_eq!(c.stats().packed_ram_hits,2);
        // A descriptor with the wrong output digest must not hit a
        // previously verified decoded association.
        let mut wrong=raw(b"abc");wrong.decoded_sha256=[0;32];
        c.read_host_stream(&mut MemorySource(b"abc"),&[wrong],1,false,|bytes|{
            assert_eq!(bytes.as_slice(),b"abc");Ok(())
        }).unwrap();
        assert_eq!(c.stats().decoded_ram_hits,2);
    }
    #[test] fn prefetched_stream_uses_verified_disk_then_memory(){
        let t=Temp::new();let s=settings();
        let mut c=Controller::new(s,SourceCatalog::new(1),Some(persistent(&t,s,true))).unwrap();
        c.store(key(b"abc"),Arc::new(b"abc".to_vec()),policy(),proposal()).unwrap();
        drop(c);
        let mut c=Controller::new(s,SourceCatalog::new(1),Some(persistent(&t,s,false))).unwrap();
        c.enable_learning(8,100).unwrap();
        let mut out=Vec::new();
        c.read_host_stream(&mut MemorySource(b"xxx"),&[raw(b"abc"),raw(b"abc")],1,false,|b|{
            out.extend_from_slice(b.as_slice());Ok(())
        }).unwrap();
        assert_eq!(out,b"abcabc");
        assert_eq!(c.stats().disk_hits,1);
        assert_eq!(c.stats().memory_hits,1);
        assert_eq!(c.stats().source_reads,0);
        assert_eq!(c.learning_report().unwrap().reads,0);
        assert_eq!(c.remaining_write_budget(),Some(13));
    }
    #[test] fn cached_stream_reuses_batch_cache_and_learning(){
        let mut sources=SourceCatalog::new(1);
        sources.register("ordinary".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        let s=Settings{max_block_bytes:3,max_batch_bytes:5,..settings()};
        let mut c=Controller::new(s,sources,None).unwrap();
        c.enable_ram_tiers(16,16).unwrap();c.enable_learning(8,100).unwrap();
        let requests=vec![raw(b"abc");5];
        let mut out=Vec::new();
        c.read_cached_stream("ordinary",&requests,4,false,|b|{
            out.extend_from_slice(b.as_slice());Ok(())
        }).unwrap();
        assert_eq!(out,b"abcabcabcabcabc");
        assert_eq!(c.stats().completed_batches,5);
        assert_eq!(c.stats().source_reads,1);
        assert_eq!(c.stats().decoded_ram_hits,4);
        assert_eq!(c.learning_report().unwrap().reads,1);
        assert!(c.cache_snapshot().is_none());
    }
    #[test] fn cached_stream_stops_on_failed_delivery_or_window(){
        let mut sources=SourceCatalog::new(1);
        sources.register("ordinary".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        let mut c=Controller::new(settings(),sources,None).unwrap();
        let requests=[raw(b"abc"),raw(b"bad")];
        let mut delivered=0;
        assert!(c.read_cached_stream("ordinary",&requests,2,false,|_|{
            delivered+=1;Ok(())
        }).is_err());
        assert_eq!(delivered,0);
        let valid=[raw(b"abc"),raw(b"abc")];
        assert!(c.read_cached_stream("ordinary",&valid,1,false,|_|{
            delivered+=1;Err(io::Error::other("stop"))
        }).is_err());
        assert_eq!(delivered,1);
        assert_eq!(c.stats().source_reads,3);
    }
    #[test] fn stream_rejected_window_has_no_learning_evidence(){
        let mut c=Controller::new(settings(),SourceCatalog::new(1),None).unwrap();
        c.enable_learning(16,100).unwrap();
        let requests=[raw(b"abc"),raw(b"bad")];
        let mut delivered=0;
        assert!(c.read_host_stream(&mut MemorySource(b"abc"),&requests,2,false,|_|{
            delivered+=1;Ok(())
        }).is_err());
        assert_eq!(delivered,0);
        assert_eq!(c.learning_report().unwrap().reads,0);
        assert_eq!(c.stats().source_reads,0);
    }
    #[test] fn explicit_reopen_through_catalog(){
        let t=Temp::new();let path=t.0.join("source");
        fs::write(&path,b"abc").unwrap();
        let mut sources=SourceCatalog::new(1);
        sources.register("host".into(),SourceKind::External,crate::mounted_file::MountedFile::open(&path).unwrap()).unwrap();
        let mut c=Controller::new(settings(),sources,None).unwrap();
        fs::write(&path,b"a").unwrap();
        assert!(c.read_batch("host",&[raw(b"abc")],false).is_err());
        assert!(c.reopen_source("host").is_err());
        fs::write(&path,b"abc").unwrap();c.reopen_source("host").unwrap();
        assert_eq!(c.read_batch("host",&[raw(b"abc")],false).unwrap()[0].as_slice(),b"abc");
    }
    #[test] fn observed_store_requires_explicit_request(){
        let t=Temp::new();let s=settings();
        let mut sources=SourceCatalog::new(1);
        sources.register("slow".into(),SourceKind::Local,CallbackSource::new(3,|_:u64,b:&mut[u8]|{
            std::thread::sleep(std::time::Duration::from_millis(2));
            b.copy_from_slice(b"abc");Ok(())
        })).unwrap();
        let mut c=Controller::new(s,sources,Some(persistent(&t,s,true))).unwrap();
        c.enable_learning(16,100).unwrap();
        let k=key(b"abc");
        for _ in 0..3{c.read_batch("slow",&[raw(b"abc")],false).unwrap();}
        assert_eq!(c.learning_evidence(&k).unwrap().slow_reads,3);
        assert_eq!(c.remaining_write_budget(),Some(16));
        assert_eq!(c.store_observed(k,Arc::new(b"abc".to_vec()),policy(),proposal()).unwrap(),Store::Written);
        assert_eq!(c.remaining_write_budget(),Some(13));
    }
    #[test] fn pressure_reduces_ram_then_recovers(){
        let mut sources=SourceCatalog::new(1);
        sources.register("local".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        let mut c=Controller::new(settings(),sources,None).unwrap();
        c.enable_ram_tiers(32,32).unwrap();
        c.read_batch("local",&[raw(b"abc")],false).unwrap();
        c.set_workload(false,true);
        assert_eq!(c.ram_capacities(),(8,8));
        c.read_batch("local",&[raw(b"abc")],false).unwrap();
        c.set_workload(false,false);
        for _ in 0..7{c.read_batch("local",&[raw(b"abc")],false).unwrap();}
        assert_eq!(c.ram_capacities(),(8,8));
        c.read_batch("local",&[raw(b"abc")],false).unwrap();
        assert_eq!(c.ram_capacities(),(32,32));
    }
    #[test] fn observed_store_without_evidence_denied(){
        let t=Temp::new();let s=settings();
        let mut c=Controller::new(s,SourceCatalog::new(1),Some(persistent(&t,s,true))).unwrap();
        assert_eq!(c.store_observed(key(b"abc"),Arc::new(b"abc".to_vec()),policy(),proposal()).unwrap(),Store::Denied);
        assert_eq!(c.remaining_write_budget(),Some(16));
    }
    #[test] fn ram_clear_preserves_learning_and_configuration(){
        let mut sources=SourceCatalog::new(1);
        sources.register("ordinary".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        let mut c=Controller::new(settings(),sources,None).unwrap();
        c.enable_ram_tiers(16,16).unwrap();c.enable_learning(8,100).unwrap();
        c.read_batch("ordinary",&[raw(b"abc")],false).unwrap();
        assert_eq!(c.ram_usage(),(3,3));
        c.clear_ram();
        assert_eq!(c.ram_usage(),(0,0));
        assert_eq!(c.ram_capacities(),(16,16));
        assert_eq!(c.learning_report().unwrap().reads,1);
        assert_eq!(c.stats().source_reads,1);
        c.read_batch("ordinary",&[raw(b"abc")],false).unwrap();
        assert_eq!(c.stats().source_reads,2);
        assert_eq!(c.learning_report().unwrap().reads,2);
    }
    #[test] fn speculative_ram_warm_preserves_learning_and_session_limits(){
        let mut sources=SourceCatalog::new(1);
        sources.register("ordinary".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        let mut c=Controller::new(settings(),sources,None).unwrap();
        c.configure_session_ram(16,16).unwrap();c.enable_learning(8,100).unwrap();
        c.warm_verified_ram(|c|c.read_batch("ordinary",&[raw(b"abc")],false)).unwrap();
        assert_eq!(c.ram_usage(),(3,3));
        assert_eq!(c.learning_report().unwrap().reads,0);
        c.configure_session_ram(16,16).unwrap();
        assert_eq!(c.ram_usage(),(3,3));
        assert!(c.configure_session_ram(usize::MAX,1).is_err());
        assert_eq!(c.ram_capacities(),(16,16));
        assert_eq!(c.read_batch("ordinary",&[raw(b"abc")],false).unwrap()[0].as_slice(),b"abc");
        assert_eq!(c.stats().source_reads,1);
    }
    #[test] fn packed_cache_does_not_rehash_source(){
        let mut sources=SourceCatalog::new(1);
        sources.register("local".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        let mut c=Controller::new(settings(),sources,None).unwrap();
        c.enable_ram_tiers(32,0).unwrap();
        for _ in 0..3{assert_eq!(c.read_batch("local",&[raw(b"abc")],false).unwrap()[0].as_slice(),b"abc");}
        assert_eq!(c.stats().source_reads,1);
        assert_eq!(c.stats().source_digest_checks,1);
        assert_eq!(c.stats().packed_ram_hits,2);
    }
    #[test] fn explicit_system_audit_rejects_wrong_output_digest(){
        let mut sources=SourceCatalog::new(1);
        sources.register("local".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        let mut c=Controller::new(settings(),sources,None).unwrap();
        let spec=IntegritySpec{packed:PackedCheck::Sha256(key(b"abc")),decoded_sha256:Some([0;32])};
        let r=CheckedRequest::new(0,3,3,Codec::Raw,spec).unwrap();
        assert!(matches!(c.read_checked_batch("local",&[r],false),Err(Error::Integrity)));
        let wrong=CheckedRequest{integrity:IntegritySpec{packed:PackedCheck::Sha256([0;32]),decoded_sha256:None},..r};
        assert!(matches!(c.read_checked_batch("local",&[wrong],false),Err(Error::Integrity)));
        let correct=CheckedRequest{integrity:IntegritySpec{decoded_sha256:Some(key(b"abc")),..spec},..r};
        assert_eq!(c.read_checked_batch("local",&[correct],false).unwrap()[0].as_slice(),b"abc");
    }
    #[test] fn trusted_decode_keeps_system_input_and_size_checks(){
        let mut sources=SourceCatalog::new(1);
        sources.register("local".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        let mut c=Controller::new(settings(),sources,None).unwrap();
        c.enable_ram_tiers(32,32).unwrap();
        let mut r=raw(b"abc");
        r.decoded_sha256=[0;32];
        assert_eq!(c.read_batch("local",&[r.clone()],false).unwrap()[0].as_slice(),b"abc");
        assert_eq!(c.read_batch("local",&[r.clone()],false).unwrap()[0].as_slice(),b"abc");
        assert_eq!(c.stats().decoded_ram_hits,1);
        r.packed_sha256=[0;32];
        assert!(matches!(c.read_batch("local",&[r],false),Err(Error::Integrity)));
        let mut r=raw(b"abc");r.decoded_len=2;
        assert!(matches!(c.read_batch("local",&[r],false),Err(Error::Pool(PoolError::Decode(_)))));
    }
    #[test] fn bad_data_and_limits(){
        let mut sources=SourceCatalog::new(1);
        sources.register("local".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        let mut c=Controller::new(settings(),sources,None).unwrap();
        assert!(matches!(c.read_batch("local",&[raw(b"xyz")],false),Err(Error::Integrity)));
        let mut r=raw(b"abc");r.decoded_len=1025;
        assert!(matches!(c.read_batch("local",&[r],false),Err(Error::Budget)));
        assert_eq!(c.stats().completed_batches,0);
    }
    #[test] fn checked_batch_decodes_format_checked_blocks_without_fake_sha256(){
        let data=b"checked zstd frame payload";
        let mut encoder=zstd::bulk::Compressor::new(3).unwrap();
        encoder.include_checksum(true).unwrap();
        let packed=encoder.compress(data).unwrap();
        let spec=IntegritySpec::from_format_checks(Codec::Zstd,None,true,None).unwrap();
        let req=CheckedRequest::new(0,packed.len(),data.len(),Codec::Zstd,spec).unwrap();
        let mut sources=SourceCatalog::new(1);
        sources.register("archive".into(),SourceKind::Local,MemorySource(&packed)).unwrap();
        let mut c=Controller::new(settings(),sources,None).unwrap();
        c.enable_learning(16,100).unwrap();
        let out=c.read_checked_batch("archive",&[req],false).unwrap();
        assert_eq!(out[0].as_slice(),data);
        assert_eq!(c.stats().source_reads,1);
        assert_eq!(c.stats().source_digest_checks,0);
        assert_eq!(c.stats().completed_batches,1);
        assert_eq!(c.learning_report().unwrap().reads,0);

        let mut corrupt=packed.clone();
        let last=corrupt.len()-1;
        corrupt[last]^=0x5a;
        let mut sources=SourceCatalog::new(1);
        sources.register("archive".into(),SourceKind::Local,MemorySource(&corrupt)).unwrap();
        let mut c=Controller::new(settings(),sources,None).unwrap();
        assert!(c.read_checked_batch("archive",&[req],false).is_err());
        assert_eq!(c.stats().completed_batches,0);
    }
}
