// SPDX-License-Identifier: GPL-3.0-or-later
//! Host-only UI backend for a generated ordinary ZSTD fixture.
//! Optional operator-selected local archive audit; no installation, mounting, or platform integration.
use monkey_engine_core::{controller::{Controller,Request},decoder::Codec,disk_cache::key,
    settings::Settings,source_catalog::{SourceCatalog,SourceKind},
    multipart_source::MultipartSource,library_manager::Library,library_inventory::Limits,
    format_probe::{self,Header},extent_inventory::{Extent,ExtentInventory,Totals},
    banana_maintenance::CacheLock,layered_cache::{LayeredCache,Store},
    cache_policy::{Mode,FillSource,Policy,Proposal},
    storage::{FileCopySet,CopyMode,FileSource,ReadSource,VerifiedFileRange}};
use std::{fs::{self,OpenOptions},io::{self,BufRead,Read,Write},path::{Path,PathBuf},sync::Arc,time::Instant};
#[path="support/diagnostics_module.rs"]
mod diagnostics_module;
use monkey_engine_core::runtime_observation::NO_BLOCK;
const BLOCK:usize=256*1024;
const MIB:usize=1024*1024;
#[derive(Clone,Copy,Default)]
struct DatasetStats{verified:u64,rejected:u64,bytes:u64,last_us:u64}
struct Temp(PathBuf);
impl Temp{
    fn new()->Self{
        let p=std::env::temp_dir().join(format!("monkey-ui-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&p).unwrap();Self(p)
    }
}
impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
fn host_settings(workers:usize,cache:usize)->Settings{
    Settings{max_workers:workers,initial_workers:workers,
        memory_bytes:cache,local_writes_allowed:false,..Settings::default()}
}
fn validate_host_settings(s:Settings)->io::Result<Settings>{
    if !(1..=4).contains(&s.max_workers)
        || ![0,2*MIB,4*MIB,8*MIB,16*MIB,32*MIB,64*MIB].contains(&s.memory_bytes)
        || s!=host_settings(s.max_workers,s.memory_bytes)
    {
        return Err(io::Error::new(io::ErrorKind::InvalidData,"not a supported host settings profile"));
    }
    Ok(s)
}
fn load_host_settings(path:Option<&Path>)->io::Result<(Settings,bool)>{
    if let Some(path)=path{
        match fs::symlink_metadata(path){
            Ok(_)=>return Ok((validate_host_settings(Settings::load(path)?)?,true)),
            Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
            Err(e)=>return Err(e),
        }
    }
    Ok((host_settings(4,8*MIB),false))
}
struct Fixture{names:Vec<String>,frames:Vec<Vec<Request>>,raw:Vec<Vec<u8>>,parts:Vec<PathBuf>}
impl Fixture{
    fn create(root:&Path)->Self{
        let mut names=Vec::new();let mut frames=Vec::new();let mut raw=Vec::new();let mut offset=0u64;let mut parts=Vec::new();
        for id in 0..24{
            let n=BLOCK*4+id*173+19;
            let name=format!("dataset/{:02}/sample-{id:02}.bin",id%4);
            let path=root.join(format!("{name}.zst"));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut f=OpenOptions::new().create_new(true).write(true).open(&path).unwrap();
            let bytes:Vec<u8>=(0..n).map(|j|((j/31+j/65536+id*17)%251)as u8).collect();
            let mut list=Vec::new();
            for chunk in bytes.chunks(BLOCK){
                let mut enc=zstd::stream::Encoder::new(Vec::new(),3).unwrap();
                enc.include_checksum(true).unwrap();enc.write_all(chunk).unwrap();
                let p=enc.finish().unwrap();f.write_all(&p).unwrap();
                list.push(Request{offset,packed_len:p.len(),decoded_len:chunk.len(),
                    codec:Codec::Zstd,packed_sha256:key(&p),decoded_sha256:key(chunk)});
                offset+=p.len()as u64;
            }
            f.sync_all().unwrap();parts.push(path);
            names.push(name);frames.push(list);raw.push(bytes);
        }
        Self{names,frames,raw,parts}
    }
    /// One immutable geometry snapshot of the generated ordinary fixture.
    /// No source selection or dispatch depends on this diagnostic.
    fn extent_inventory(&self)->io::Result<ExtentInventory>{
        let mut lengths=Vec::with_capacity(self.parts.len());
        let mut extents=Vec::new();
        let mut base=0u64;
        for (volume,(path,frames)) in self.parts.iter().zip(&self.frames).enumerate(){
            let length=fs::metadata(path)?.len();
            lengths.push(length);
            for frame in frames{
                let offset=frame.offset.checked_sub(base).ok_or_else(||io::Error::other("fixture extent offset"))?;
                extents.push(Extent{volume,offset,length:frame.packed_len as u64});
            }
            base=base.checked_add(length).ok_or_else(||io::Error::other("fixture size overflow"))?;
        }
        let budget=extents.len();
        ExtentInventory::build_owned(&lengths,extents,budget)
            .map_err(|e|io::Error::other(format!("fixture geometry: {e:?}")))
    }
    fn open(&self,workers:usize,cache:usize,cache_lock:Option<&CacheLock>)->io::Result<Controller<'static>>{
        let mut sources=SourceCatalog::new(1);
        sources.register("generated".into(),SourceKind::Local,MultipartSource::open(&self.parts)?)?;
        let mut settings=validate_host_settings(host_settings(workers,cache))?;
        let persistent=if let Some(lock)=cache_lock{
            let (disk,ledger)=lock.open_parts(16*MIB)?;
            settings.disk_bytes=lock.capacity()?;
            settings.write_budget=ledger.limit();
            // The operator explicitly configured a private cache. Only the
            // separate manual generated-data action can request writes.
            settings.local_writes_allowed=true;
            Some((LayeredCache::new(disk,0,0),ledger))
        }else{None};
        let mut c=Controller::new(settings,sources,persistent)
            .map_err(io::Error::other)?;
        if let Some(lock)=cache_lock{
            c.attach_sparse_mirror(lock.open_mirror()?).map_err(io::Error::other)?;
            c.attach_title_cache(lock.open_title_cache()?).map_err(io::Error::other)?;
            c.configure_shared_capacity().map_err(io::Error::other)?;
        }
        c.enable_ram_tiers(cache/4,cache-cache/4).map_err(io::Error::other)?;
        c.enable_learning(1024,25_000).map_err(io::Error::other)?;
        Ok(c)
    }
    /// Explicitly cache generated packed frames, using the existing trusted
    /// fixture digests and Controller's write-budget and guard policy.
    fn cache_dataset(&self,c:&mut Controller<'_>,id:usize)->io::Result<(usize,usize,usize)>{
        let frames=self.frames.get(id).ok_or_else(||io::Error::new(io::ErrorKind::InvalidInput,"unknown dataset"))?;
        let mut f=fs::File::open(&self.parts[id])?;
        let policy=Policy{mode:Mode::Manual,local_writes_allowed:true,paused:false,
            foreground_active:false,foreground_pressure:false,allow_local_background:false,
            allow_network_idle:false,source_available:true,remaining_write_budget:u64::MAX,
            remaining_capacity:u64::MAX};
        let proposal=Proposal{source:FillSource::LocalRemovable,bytes:0,already_ready:false,
            repeated_io_wait:false,manually_approved:true};
        let (mut written,mut existing,mut denied)=(0,0,0);
        for r in frames{
            let mut bytes=vec![0;r.packed_len];
            f.read_exact(&mut bytes)?;
            match c.store(r.packed_sha256,Arc::new(bytes),policy,proposal).map_err(io::Error::other)?{
                Store::Written=>written+=1,
                Store::Existing=>existing+=1,
                Store::Denied|Store::Review=>denied+=1,
            }
        }
        Ok((written,existing,denied))
    }
    /// Independently compare every requested byte against generated originals.
    /// No user-supplied paths, archive descriptors or platform actions.
    fn verify_range(&self,c:&mut Controller<'_>,id:usize,off:usize,len:usize)->io::Result<()>{
        let invalid=||io::Error::new(io::ErrorKind::InvalidInput,"fixture range");
        let raw=self.raw.get(id).ok_or_else(invalid)?;
        let end=off.checked_add(len).filter(|n|*n<=raw.len()).ok_or_else(invalid)?;
        if len>BLOCK*4{return Err(invalid());}
        if len==0{return Ok(());}
        let first=off/BLOCK;let last=(end-1)/BLOCK;
        let requests=self.frames[id].get(first..=last).ok_or_else(invalid)?;
        let mut matched=0usize;
        let mut delivered=0usize;
        // Reuse the Controller's existing bounded cached-stream scheduler.
        // Consume each verified block in order rather than retaining the full
        // result batch. No bytes are returned to the browser.
        c.read_cached_stream("generated",requests,2,false,|b|{
            if delivered>=requests.len(){return Err(invalid());}
            let base=(first+delivered)*BLOCK;
            let lo=off.saturating_sub(base);
            let hi=(end-base).min(b.len());
            let bytes=b.get(lo..hi).ok_or_else(invalid)?;
            if raw.get(base+lo..base+hi)!=Some(bytes){
                return Err(io::Error::new(io::ErrorKind::InvalidData,"fixture mismatch"));
            }
            matched+=bytes.len();
            delivered+=1;
            Ok(())
        }).map_err(io::Error::other)?;
        if matched!=len||delivered!=requests.len(){return Err(io::Error::other("fixture length mismatch"));}
        Ok(())
    }
}
// The same serialization is used by the legacy commands and the combined
// snapshot, so individual views cannot develop separate accounting paths.
fn geometry_fields(g:Totals)->String{
    format!("{} {} {} {} {} {} {} {} {}",g.volumes,g.extents,g.length,
        g.referenced_bytes,g.covered_bytes,g.overlap_bytes,g.uncovered_bytes,g.gaps,g.duplicate_extents)
}
fn source_fields(s:&monkey_engine_core::source_catalog::SourceStatus)->String{
    format!("{} {} {} {} {} {} {} {} {} {} {} {}",s.length,
        s.reads.successful_reads,s.reads.failed_reads,s.reads.consecutive_failures,
        s.metrics.delivered_bytes,s.metrics.total_read_us,
        u8::from(s.metrics.last_read_us.is_some()),s.metrics.last_read_us.unwrap_or(0),
        s.recovery.attempts,s.recovery.successes,s.recovery.failures,
        u8::from(s.recovery.last_error.is_some()))
}
fn archive_fields(report:&monkey_engine_core::offline_archive::AuditReport)->String{
    use monkey_engine_core::offline_archive::Format;
    let s=report.summary;
    let format=match s.format{Format::Zstd=>"zstd",Format::Lz4=>"lz4"};
    format!("report {} {} {} {} {} {} {} {} {} {} {} {}",format,
        s.files,s.chunks,s.volumes,s.index_bytes,s.logical_bytes,
        report.raw_blocks,report.compressed_blocks,report.referenced_stored_bytes,
        report.referenced_logical_bytes,report.loose_files,u8::from(report.decode_checked))
}
// Explicit local file-set integrity check, separate from archive/runtime I/O.
// The independent reference is read in bounded windows; each verified
// returned range is compared exactly. This does not certify every replica.
fn verify_copy_set(reference:&Path,paths:&[PathBuf])->io::Result<String>{
    let mut original=FileSource::open(reference)?;
    let mut copies=FileCopySet::open(paths)?;
    let length=original.len();
    if copies.len()!=length{return Err(io::Error::other("reference/copy length mismatch"));}
    let mut offset=0u64;
    let mut scratch=vec![0u8;MIB];
    let mut checked=0u64;
    while offset<length{
        original.validate_length()?;
        let mut expected=Vec::new();
        let mut ranges=Vec::new();
        let mut cursor=offset;
        // Up to four 1 MiB blocks per batch, independently derived from
        // the reference rather than from the candidate copies.
        while cursor<length&&ranges.len()<4{
            let n=(length-cursor).min(MIB as u64) as usize;
            original.read_exact_at(cursor,&mut scratch[..n])?;
            ranges.push(VerifiedFileRange{offset:cursor,length:n,expected:key(&scratch[..n])});
            expected.push(scratch[..n].to_vec());
            cursor+=n as u64;
        }
        original.validate_length()?;
        let actual=copies.read_batch(&ranges,4*MIB)?;
        if actual.len()!=expected.len()||actual!=expected{
            return Err(io::Error::new(io::ErrorKind::InvalidData,"copy set differs from reference"));
        }
        checked=checked.checked_add(ranges.len()as u64).ok_or_else(||io::Error::other("range count overflow"))?;
        offset=cursor;
    }
    original.validate_length()?;
    let available=copies.available().into_iter().filter(|v|*v).count();
    let mode=match copies.mode(){CopyMode::Unavailable=>"unavailable",CopyMode::Single=>"single",CopyMode::Dual=>"dual",CopyMode::MultiSource=>"multi"};
    let failures=copies.statistics().iter().fold(0u64,|n,s|n.saturating_add(s.failed_ranges));
    Ok(format!("matched {length} {checked} {available} {mode} {failures}"))
}

fn hex_bytes(bytes:&[u8])->String{
    use std::fmt::Write as _;
    let mut out=String::with_capacity(bytes.len()*2);
    for b in bytes{write!(&mut out,"{b:02x}").expect("write string");}
    out
}
fn root_label(path:&Path,roots:&[(PathBuf,&'static str)])->&'static str{
    roots.iter().filter(|(root,_)|path.starts_with(root))
        .max_by_key(|(root,_)|root.components().count()).map_or("local",|(_,kind)|*kind)
}
fn sidecar_param(root:Option<&Path>)->String{
    root.and_then(|p|monkey_engine_core::title_metadata::param(p).ok())
        .map_or_else(||"-".into(),|bytes|hex_bytes(&bytes))
}
// The index digest is the immutable archive revision, shared by matching
// USB and LAN replicas. Learning remains advisory and separate from map/cache.
struct ActiveLearning{
    path:Option<PathBuf>,
    initial:monkey_engine_core::learning::LearningReport,
    initial_blocks:u64,
}
impl ActiveLearning{
    fn start(c:&mut Controller<'_>,root:Option<&Path>,title:monkey_engine_core::title_cache::Title)->io::Result<Self>{
        let mut path=root.map(|p|p.join(format!("learning-{}.v1",hex_bytes(&title.index))));
        if let Some(saved)=&path{
            if let Err(e)=c.open_learning_profile(saved,1024,25_000){
                eprintln!("Learning profile unavailable; using session-only evidence: {e}");
                path=None;
                c.enable_learning(1024,25_000).map_err(io::Error::other)?;
            }
        }else{c.enable_learning(1024,25_000).map_err(io::Error::other)?;}
        Ok(Self{path,initial:c.learning_report().expect("enabled learning"),initial_blocks:c.learning_block_changes()})
    }
    fn save(&mut self,c:&Controller<'_>)->io::Result<()>{
        if let (Some(path),Some(report))=(&self.path,c.learning_report()){
            let blocks=c.learning_block_changes();
            if report!=self.initial||blocks!=self.initial_blocks{
                c.save_learning_state(path)?;
                self.initial=report;self.initial_blocks=blocks;
            }
        }
        Ok(())
    }
}
fn save_learning(c:&Controller<'_>,active:&mut Option<ActiveLearning>)->io::Result<()>{
    if let Some(active)=active{active.save(c)?;}Ok(())
}
type NetworkRoot=(std::net::SocketAddrV4,String);
fn checked_switch_candidates(session:&monkey_engine_core::offline_archive::ArchiveSession,index:&Path,
    local:&mut Vec<PathBuf>,network:&mut Vec<NetworkRoot>)->io::Result<(usize,usize,usize)>{
    let layout=session.title_layout(index)?;
    let mut rejected=0usize;
    local.retain(|root|{
        let valid=layout.compare_local(root).unwrap_or(false);
        if !valid{rejected+=1;}valid
    });
    network.retain(|(address,root)|{
        let valid=layout.compare_network(*address,root).unwrap_or(false);
        if !valid{rejected+=1;}valid
    });
    Ok((local.len(),network.len(),rejected))
}
fn main()->io::Result<()>{
    use monkey_engine_core::offline_archive::{audit_archive,AuditMode,Reader,ComparisonScratch,compare_members};
    let args:Vec<_>=std::env::args_os().skip(1).collect();
    let (pairs,remainder)=args.as_chunks::<2>();
    let mut inventory_root=None;
    let mut library_roots=Vec::<(PathBuf,&'static str)>::new();
    let mut inventory_dest=None;
    let mut archive=None;
    let mut settings_path=None;
    let mut cache_path=None;
    let mut map_root=None;
    let mut profile_root=None;
    let mut members=Vec::new();
    let mut originals=Vec::new();
    let mut loose=None;
    let mut reference_file=None;
    let mut copy_files=Vec::new();
    let mut volume_digests=std::collections::BTreeMap::new();
    let mut volume_copies=std::collections::BTreeMap::<u32,Vec<monkey_engine_core::storage::CopyEndpoint>>::new();
    let invalid_args=||io::Error::new(io::ErrorKind::InvalidInput,"expected optional --archive <path>, paired --member <name> and --original <file> (up to 4096), --loose <file> (one comparison only), --settings <private file>, --cache <private directory>");
    if !remainder.is_empty(){return Err(invalid_args());}
    for [flag,path] in pairs{
        if flag=="--library-root"||flag=="--ssd-root"||flag=="--usb-root"{
            if library_roots.len()>=64{return Err(invalid_args());}
            let root=PathBuf::from(path).canonicalize()?;
            if !root.is_dir()||library_roots.iter().any(|(p,_)|p==&root){return Err(invalid_args());}
            let kind=if flag=="--ssd-root"{"ssd"}else if flag=="--usb-root"{"usb"}else{"local"};
            library_roots.push((root,kind));
        }
        else if flag=="--inventory-root"&&inventory_root.is_none(){inventory_root=Some(PathBuf::from(path));}
        else if flag=="--inventory-dest"&&inventory_dest.is_none(){inventory_dest=Some(PathBuf::from(path));}
        else if flag=="--archive"&&archive.is_none(){archive=Some(PathBuf::from(path));}
        else if flag=="--settings"&&settings_path.is_none(){settings_path=Some(PathBuf::from(path));}
        else if flag=="--cache"&&cache_path.is_none(){cache_path=Some(PathBuf::from(path));}
        else if flag=="--map-root"&&map_root.is_none(){map_root=Some(PathBuf::from(path));}
        else if flag=="--profile-root"&&profile_root.is_none(){profile_root=Some(PathBuf::from(path));}
        else if flag=="--member"&&members.len()<4096{members.push(path.to_str().filter(|s|!s.is_empty()).ok_or_else(invalid_args)?.to_owned());}
        else if flag=="--original"&&originals.len()<4096{originals.push(PathBuf::from(path));}
        else if flag=="--loose"&&loose.is_none(){loose=Some(PathBuf::from(path));}
        else if flag=="--reference-file"&&reference_file.is_none(){reference_file=Some(PathBuf::from(path));}
        else if flag=="--copy-file"&&copy_files.len()<16{copy_files.push(PathBuf::from(path));}
        else if flag=="--volume-digest"&&volume_digests.len()<4096{
            let (id,hash)=path.to_str().and_then(|s|s.split_once(':')).ok_or_else(invalid_args)?;
            let id=id.parse::<u32>().ok().filter(|n|*n<4096).ok_or_else(invalid_args)?;
            let hash=monkey_engine_core::inventory::parse_key(hash).ok_or_else(invalid_args)?;
            if volume_digests.insert(id,hash).is_some(){return Err(invalid_args());}
        }
        else if flag=="--volume-network-copy"{
            let value=path.to_str().ok_or_else(invalid_args)?;
            let (id,rest)=value.split_once(':').ok_or_else(invalid_args)?;
            let (host,rest)=rest.split_once(':').ok_or_else(invalid_args)?;
            let (port,relative)=rest.split_once(':').ok_or_else(invalid_args)?;
            let id=id.parse::<u32>().ok().filter(|n|*n<4096).ok_or_else(invalid_args)?;
            let address=format!("{host}:{port}").parse::<std::net::SocketAddrV4>().map_err(io::Error::other)?;
            let location=monkey_engine_core::bananapipe::Bnp2Location::new(address,relative.into())?;
            let copies=volume_copies.entry(id).or_default();
            if copies.len()>=15{return Err(invalid_args());}
            copies.push(monkey_engine_core::storage::CopyEndpoint::BananaPipe(location));
        }
        else if flag=="--volume-copy"{
            let (id,file)=path.to_str().and_then(|s|s.split_once(':')).ok_or_else(invalid_args)?;
            let id=id.parse::<u32>().ok().filter(|n|*n<4096).ok_or_else(invalid_args)?;
            if file.is_empty(){return Err(invalid_args());}
            let copies=volume_copies.entry(id).or_default();
            if copies.len()>=15{return Err(invalid_args());}
            copies.push(monkey_engine_core::storage::CopyEndpoint::Local(PathBuf::from(file)));
        }
        else{return Err(invalid_args());}
    }
    if inventory_root.is_some()!=inventory_dest.is_some(){return Err(invalid_args());}
    if let Some(root)=&inventory_root{
        let root=root.canonicalize()?;
        if !root.is_dir(){return Err(invalid_args());}
        if !library_roots.iter().any(|(p,_)|p==&root){library_roots.push((root,"local"));}
    }
    if library_roots.len()>64{return Err(invalid_args());}
    if members.len()!=originals.len()
        || (!members.is_empty()&&archive.is_none())
        || (loose.is_some()&&members.len()!=1){return Err(invalid_args());}
    if ((!volume_digests.is_empty()||!volume_copies.is_empty())&&archive.is_none())||
        volume_copies.keys().any(|id|!volume_digests.contains_key(id)){return Err(invalid_args());}
    // The configured reference's digest and copy options belong only to it.
    // Other catalogued archives must not inherit these volume IDs.
    let primary_index=archive.as_ref().map(|p|{
        let index=if p.is_dir(){p.join("ampr_zstd.index")}else{p.clone()};
        index.canonicalize().unwrap_or(index)
    });
    let mut active_archive=primary_index.clone();
    let mut active_network=None::<(std::net::SocketAddrV4,String,monkey_engine_core::offline_archive::Format,u64)>;
    let mut archive_catalogue=Vec::<(PathBuf,Option<monkey_engine_core::offline_archive::Format>)>::new();
    let mut archive_generation=0u64;
    let mut scan_depth=5usize;
    // Last completed local scan; status queries never scan the source tree.
    let mut scan_report=None::<(usize,usize,usize,usize,u128)>;
    let mut package_catalogue=Vec::<monkey_engine_core::library_manager::PackageCandidate>::new();
    let mut folder_catalogue=Vec::<PathBuf>::new();
    let comparison_input=archive.as_deref().filter(|_|!members.is_empty());
    let pairs:Vec<_>=members.iter().zip(&originals).map(|(name,path)|(name.as_str(),path.as_path())).collect();
    if reference_file.is_some()==copy_files.is_empty(){return Err(invalid_args());}
    let mut last_copy_result=None::<String>;
    let mut last_comparison:Option<String>=None;
    let mut comparison_failed=false;
    let mut scratch=ComparisonScratch::new(MIB)?;
    let (initial,mut settings_exists)=load_host_settings(settings_path.as_deref())?;
    let cache_lock=cache_path.as_deref().map(CacheLock::take).transpose()?;
    let map_root=map_root.map(|p|->io::Result<PathBuf>{
        if !fs::symlink_metadata(&p)?.is_dir(){return Err(invalid_args());}
        let p=p.canonicalize()?;
        if library_roots.iter().any(|(root,_)|p.starts_with(root)||root.starts_with(&p))||
            primary_index.as_ref().and_then(|i|i.parent()).is_some_and(|root|p.starts_with(root)||root.starts_with(&p)){
            return Err(io::Error::other("map directory must be separate from source trees"));
        }
        Ok(p)
    }).transpose()?;
    use monkey_engine_core::title_profiles::{Profile,Profiles};
    let profile_path=profile_root.or_else(||cache_path.clone()).map(|p|->io::Result<PathBuf>{
        if !fs::symlink_metadata(&p)?.is_dir(){return Err(invalid_args());}
        let p=p.canonicalize()?;
        if library_roots.iter().any(|(root,_)|p.starts_with(root)||root.starts_with(&p))||
            primary_index.as_ref().and_then(|i|i.parent()).is_some_and(|root|p.starts_with(root)||root.starts_with(&p)){
            return Err(io::Error::other("profile directory must be separate from source trees"));
        }
        Ok(p.join("title-profiles.v1"))
    }).transpose()?;
    let mut title_profiles=profile_path.as_deref().map(Profiles::load).transpose()?.unwrap_or_default();
    let mut runtime=monkey_engine_core::application_runtime::ApplicationRuntime::<_,monkey_engine_core::offline_archive::ArchiveSession>::new(
        monkey_engine_core::home_lifecycle::UnavailableService);
    let mut automatic_roots=Vec::<PathBuf>::new();
    let mut automatic_network=Vec::<(std::net::SocketAddrV4,String)>::new();
    let (mut auto_replicas,mut auto_reconnect,mut archive_dual_ram,mut archive_learning,mut archive_assistance)=(false,false,true,true,false);
    let mut archive_profile_applied=false;
    let mut active_learning=None::<ActiveLearning>;
    let mut layout_counts=None::<(usize,usize,usize)>;
    let mut archive_local_baseline=false;
    // Independent configured volume digests may follow a confirmed same-
    // revision switch, never an unrelated catalogue selection.
    let mut switched_reference=None::<monkey_engine_core::title_cache::Title>;
    let mut last_audit=None;
    let mut audit_failed=false;
    let network_maps=Temp::new();
    let network_generations=monkey_engine_core::persistent_index::NetworkGenerations::open(map_root.as_deref().unwrap_or(&network_maps.0))?;
    let t=Temp::new();let fixture=Fixture::create(&t.0);
    let geometry=fixture.extent_inventory()?;
    let mut library=Library::open(vec![t.0.clone()],Limits{max_depth:5,max_entries:256})?;
    let mut workers=initial.max_workers;let mut cache=initial.memory_bytes;let mut c=fixture.open(workers,cache,cache_lock.as_ref())?;
    runtime.sync_guard(&mut c);
    let mut pressure=false;
    let mut dataset_stats=vec![DatasetStats::default();fixture.names.len()];
    let (mut verified_reads,mut rejected_reads,mut last_read_us)=(0u64,0u64,0u64);
    let mut network_options=monkey_engine_core::bananapipe::Bnp2Options::default();
    let mut network_workers=1usize;
    let mut network_ram=0usize;
    let mut network_prefetch=false;
    let mut network_cache_limit=None::<u64>;
    let mut last_network_read=None::<(monkey_engine_core::application_data::Selection,u64)>;
    let mut pending_prefetch=None::<(monkey_engine_core::application_data::Selection,u64,usize)>;
    println!("OK ready");io::stdout().flush()?;
    for line in io::stdin().lock().lines(){
        let line=line?;let p:Vec<_>=line.split_whitespace().collect();
        runtime.sync_guard(&mut c);
        let network_session=network_ram!=0&&(active_network.is_some()||!automatic_network.is_empty());
        c.set_session_disk_limit(if network_session{network_cache_limit}else{None});
        match p.as_slice(){
            ["network-policy",seconds,reconnect,lanes,ram,prefetch,cache_limit]=>{
                let result=(||->io::Result<(monkey_engine_core::bananapipe::Bnp2Options,usize,usize,bool,Option<u64>)>{
                    if active_network.is_some()||runtime.has_preview(){return Err(invalid_args());}
                    let reconnect=match *reconnect{"0"=>false,"1"=>true,_=>return Err(invalid_args())};
                    let lanes=lanes.parse::<usize>().map_err(io::Error::other)?;
                    if !(1..=8).contains(&lanes){return Err(invalid_args());}
                    let ram=ram.parse::<usize>().map_err(io::Error::other)?;
                    let cap=cache_limit.parse::<u64>().map_err(io::Error::other)?;
                    let prefetch=match *prefetch{"0"=>false,"1"=>true,_=>return Err(invalid_args())};
                    if !((ram==0&&cap==0&&!prefetch)||((32..=512).contains(&ram)&&(32..=4096).contains(&cap))){return Err(invalid_args());}
                    Ok((monkey_engine_core::bananapipe::Bnp2Options::new(seconds.parse::<u64>().map_err(io::Error::other)?,reconnect)?,lanes,ram*MIB,prefetch,(cap!=0).then_some(cap*1024*1024)))
                })();
                match result{Ok((options,lanes,ram,prefetch,limit))=>{network_options=options;network_workers=lanes;network_ram=ram;network_prefetch=prefetch;network_cache_limit=limit;last_network_read=None;c.set_forge_network_lanes(lanes);println!("OK network-policy");},Err(_)=>println!("ERR network_policy_rejected")}
            }
            ["network-stats",address]=>{
                let result=(||->io::Result<String>{
                    let address=address.parse::<std::net::SocketAddrV4>().map_err(io::Error::other)?;
                    let bytes=monkey_engine_core::bananapipe::server_stats(address,network_options)?;
                    Ok(hex_bytes(&bytes))
                })();
                match result{Ok(s)=>println!("OK {s}"),Err(_)=>println!("ERR network_stats_failed")}
            }
            ["network-manifest",address]=>{
                let result=(||->io::Result<String>{
                    let address=address.parse::<std::net::SocketAddrV4>().map_err(io::Error::other)?;
                    let bytes=monkey_engine_core::bananapipe::catalogue_with_options(address,network_options)?;
                    Ok(hex_bytes(&bytes))
                })();
                match result{Ok(s)=>println!("OK {s}"),Err(e)=>{eprintln!("BNP2 catalogue: {e}");println!("ERR network_manifest_failed");}}
            }
            ["network-file",address,encoded,limit]=>{
                let result=(||->io::Result<String>{
                    let address=address.parse::<std::net::SocketAddrV4>().map_err(io::Error::other)?;
                    let limit=limit.parse::<usize>().map_err(io::Error::other)?;
                    if encoded.len()>8192||!encoded.len().is_multiple_of(2)||!encoded.is_ascii()||
                        ![8,65536,1048576].contains(&limit){return Err(invalid_args());}
                    let bytes=encoded.as_bytes().as_chunks::<2>().0.iter().map(|p|u8::from_str_radix(
                        std::str::from_utf8(p).expect("ASCII"),16).map_err(io::Error::other)).collect::<io::Result<Vec<_>>>()?;
                    let path=String::from_utf8(bytes).map_err(io::Error::other)?;
                    let location=monkey_engine_core::bananapipe::Bnp2Location::new(address,path)?.with_options(network_options);
                    let mut file=monkey_engine_core::bananapipe::Bnp2File::open(&location)?;
                    let n=if limit==8{8}else{usize::try_from(file.len()).map_err(io::Error::other)?};
                    if n==0||n>limit{return Err(invalid_args());}
                    let mut bytes=vec![0;n];file.read_exact_at(0,&mut bytes)?;
                    Ok(hex_bytes(&bytes))
                })();
                match result{Ok(s)=>println!("OK {s}"),Err(e)=>{eprintln!("BNP2 metadata: {e}");println!("ERR network_file_failed");}}
            }
            ["inventory-status"]=>{
                match &inventory_dest{
                    None=>println!("OK unconfigured"),
                    Some(p) if !p.exists()=>println!("OK unsaved"),
                    Some(p)=>match monkey_engine_core::disk_inventory::DiskInventory::open(p){
                        Ok(d)=>println!("OK saved {}",d.len()),
                        Err(_)=>println!("OK unavailable"),
                    }
                }
            }
            ["inventory-save"]=>{
                let result=(||->io::Result<u64>{
                    let root=inventory_root.as_ref().ok_or_else(invalid_args)?;
                    let dest=inventory_dest.as_ref().ok_or_else(invalid_args)?;
                    let l=Library::open(vec![root.clone()],Limits{max_depth:32,max_entries:250_000})?;
                    l.save_disk_inventory(dest)?;
                    Ok(monkey_engine_core::disk_inventory::DiskInventory::open(dest)?.len())
                })();
                match result{Ok(n)=>println!("OK saved {n}"),Err(_)=>println!("ERR inventory_save_failed")}
            }
            ["inventory-page",start,limit]=>{
                let result=(||->io::Result<String>{
                    let n=start.parse::<u64>().map_err(|_|invalid_args())?;
                    let limit=limit.parse::<usize>().map_err(|_|invalid_args())?;
                    if !(1..=16).contains(&limit){return Err(invalid_args());}
                    let p=inventory_dest.as_ref().ok_or_else(invalid_args)?;
                    let mut d=monkey_engine_core::disk_inventory::DiskInventory::open(p)?;
                    let entries=d.page(n,limit)?;
                    let mut response=format!("{} {} {}",n,d.len(),entries.len());
                    for e in entries{
                        let path=e.path.to_str().ok_or_else(invalid_args)?;
                        if path.len()>3800{return Err(invalid_args());}
                        let hex=path.as_bytes().iter().map(|b|format!("{b:02x}")).collect::<Vec<_>>().join("");
                        let size=e.bytes.map(|v|v.to_string()).unwrap_or_else(||"-".into());
                        response.push_str(&format!(" {size}:{hex}"));
                    }
                    Ok(response)
                })();
                match result{Ok(s)=>println!("OK {s}"),Err(_)=>println!("ERR inventory_page_failed")}
            }
            ["inventory-entry",ordinal]=>{
                let result=(||->io::Result<Option<(String,Option<u64>)>>{
                    let n=ordinal.parse::<u64>().map_err(|_|invalid_args())?;
                    let p=inventory_dest.as_ref().ok_or_else(invalid_args)?;
                    let mut d=monkey_engine_core::disk_inventory::DiskInventory::open(p)?;
                    let entry=d.page(n,1)?.pop();
                    entry.map(|e|{
                        let path=e.path.to_str().ok_or_else(invalid_args)?;
                        if path.len()>3800{return Err(invalid_args());}
                        Ok((path.as_bytes().iter().map(|b|format!("{b:02x}")).collect::<Vec<_>>().join(""),e.bytes))
                    }).transpose()
                })();
                match result{
                    Ok(Some((path,bytes)))=>println!("OK {} {}",bytes.map(|n|n.to_string()).unwrap_or_else(||"-".into()),path),
                    Ok(None)=>println!("OK end"),
                    Err(_)=>println!("ERR inventory_entry_failed"),
                }
            }
            ["status"]|["snapshot"]=>{
                let s=c.status();
                let used=s.ram_used.0+s.ram_used.1;
                let cap=s.ram_capacity.0+s.ram_capacity.1;
                let hits=s.stats.packed_ram_hits.saturating_add(s.stats.decoded_ram_hits);
                let delivered=dataset_stats.iter().fold(0u64,|n,d|n.saturating_add(d.bytes));
                let l=s.learning.unwrap_or_default();
                let (tracked,limit)=s.learning_occupancy.unwrap_or_default();
                let status=format!("{} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {}",workers,s.active_workers,used,cap,s.stats.source_reads,hits,delivered,u8::from(pressure),library.generation(),library.snapshot().visited,library.snapshot().errors,u8::from(library.snapshot().truncated),cache,verified_reads,rejected_reads,last_read_us,
                    s.ram_used.0,s.ram_used.1,s.stats.packed_ram_hits,s.stats.decoded_ram_hits,
                    s.stats.source_digest_checks,s.stats.completed_batches,l.reads,l.slow_reads,
                    tracked,limit,l.total_wait_us);
                if p[0]=="snapshot"{
                    match c.source_status("generated"){
                        Some(source)=>println!("OK {status}|{}|{}",
                            source_fields(&source),geometry_fields(geometry.totals())),
                        None=>println!("ERR source_unavailable"),
                    }
                }else{println!("OK {status}");}
            }
            ["diagnostics-status"]=>{
                match c.runtime_observer(){
                    Some(o)=>println!("OK diagnostics loaded {} {}",o.allocated_bytes(),o.reports().len()),
                    None=>println!("OK diagnostics {} 0 0",if diagnostics_module::available(){"off"}else{"unavailable"}),
                }
            }
            ["diagnostics-config",flag @ ("0"|"1")]=>{
                if *flag=="0"{
                    // Always detach and unload first. Accepted Learning
                    // evidence belongs to the controller, not the module.
                    let was_loaded=c.runtime_observer().is_some();
                    c.set_runtime_observer(None);
                    if was_loaded{
                        if let Err(e)=save_learning(&c,&mut active_learning){
                            eprintln!("Diagnostics unloaded; Learning checkpoint failed: {e}");
                            println!("ERR diagnostics_off_learning_checkpoint_failed");
                            io::stdout().flush()?;continue;
                        }
                    }
                    println!("OK diagnostics off");
                }else if c.runtime_observer().is_some(){println!("OK diagnostics on");}
                else{match diagnostics_module::Module::load(){
                    Ok(module)=>{c.set_runtime_observer(Some(Box::new(module)));println!("OK diagnostics on");}
                    Err(e)=>{eprintln!("Diagnostics module: {e}");println!("ERR diagnostics_load_failed");}
                }}
            }
            ["diagnostics-reset"]=>{
                if c.runtime_observer().is_none(){println!("ERR diagnostics_not_loaded");}
                else{c.reset_runtime_observer();println!("OK diagnostics reset");}
            }
            ["diagnostics-report",index]=>{
                let result=(||->io::Result<String>{
                    let index=index.parse::<usize>().map_err(io::Error::other)?;
                    let reports=c.runtime_observer().ok_or_else(invalid_args)?.reports();
                    let r=reports.get(index).ok_or_else(invalid_args)?;
                    let revision=r.revision.iter().map(|b|format!("{b:02x}")).collect::<String>();
                    let mut fields=vec!["diagnostic-report".to_owned(),revision,r.generation.to_string(),r.dropped_slow.to_string()];
                    for t in r.stages{fields.extend([t.samples.to_string(),t.bytes.to_string(),t.elapsed_us.to_string()]);}
                    let slow=r.slow.iter().filter(|b|b.ordinal!=NO_BLOCK).collect::<Vec<_>>();
                    fields.push(slow.len().to_string());
                    for b in slow{
                        fields.push(b.ordinal.to_string());
                        for t in [b.local,b.lan]{fields.extend([t.samples.to_string(),t.bytes.to_string(),t.elapsed_us.to_string()]);}
                    }
                    Ok(fields.join(" "))
                })();
                match result{Ok(s)=>println!("OK {s}"),Err(_)=>println!("ERR diagnostics_report_unavailable")}
            }
            ["learning-blocks"]=>{
                if let Some(title)=runtime.preview().and_then(|s|s.title_identity()){
                    let blocks=c.learning_problem_blocks(title.index);
                    let mut fields=vec!["learning-blocks".to_owned(),blocks.len().to_string()];
                    for (n,e) in blocks{
                        fields.extend([n.to_string(),e.local.slow_count().to_string(),e.lan.slow_count().to_string()]);
                    }
                    println!("OK {}",fields.join(" "));
                }else{println!("OK learning-blocks 0");}
            }
            ["application-status"]=>{
                let status=runtime.status();
                // This host links no platform service. Preview readiness is
                // distinct from a native mounted or launched application.
                if status.home.state==monkey_engine_core::home_lifecycle::State::Unavailable{
                    let preview=if status.preview_open{"prepared"}else if active_archive.is_some()||active_network.is_some(){"selected"}else{"closed"};
                    println!("OK application {preview} {} unavailable",status.preview_generation);
                }else{println!("ERR unexpected_host_application_state");}
            }
            ["home-status"]=>{
                let status=runtime.home_status();
                // Portable host has no native service. Do not synthesize an
                // installed identity or claim that a preview is a mount.
                if status.state==monkey_engine_core::home_lifecycle::State::Unavailable{
                    println!("OK home unavailable none 0");
                }else{println!("ERR unexpected_host_home_state");}
            }
            ["guard-status"]=>{
                let s=c.status();
                println!("OK guard {} {} {} {} unavailable",
                    u8::from(c.manually_paused()),u8::from(s.foreground_busy),
                    u8::from(s.resource_pressure),u8::from(c.maintenance_blocked()));
            }
            ["maintenance",flag @ ("0"|"1")]=>{
                c.set_maintenance_paused(*flag=="1");
                println!("OK maintenance");
            }
            ["copy-info"]=>{
                println!("OK {}",copy_files.len());
            }
            ["copy-status"]=>{
                if copy_files.is_empty(){println!("OK unconfigured");}
                else if let Some(result)=&last_copy_result{println!("OK {result}");}
                else{println!("OK ready");}
            }
            ["copy-verify"]=>{
                if let Some(reference)=&reference_file{
                    if c.maintenance_blocked(){println!("ERR copy_verification_paused");}
                    else{
                        match verify_copy_set(reference,&copy_files){
                            Ok(result)=>{println!("OK {result}");last_copy_result=Some(result);}
                            Err(_)=>{last_copy_result=Some("failed".into());println!("ERR copy_verification_failed");}
                        }
                    }
                }else{println!("ERR copy_unconfigured");}
            }
            ["scan-depth"]=>println!("OK depth {scan_depth}"),
            ["scan-depth",depth]=>{
                match depth.parse::<usize>(){
                    Ok(n) if (1..=5).contains(&n)&&!c.maintenance_blocked()=>{scan_depth=n;println!("OK depth {scan_depth}");}
                    _=>println!("ERR scan_depth_invalid_or_paused"),
                }
            }
            ["scan-report"]=>{
                if let Some((depth,visited,skipped,files,bytes))=scan_report{
                    println!("OK scan {depth} {visited} {skipped} {files} {bytes}");
                }else{println!("OK scan absent");}
            }
            ["cancel-queued"]=>{
                let candidates=runtime.preview_mut().map_or(0,monkey_engine_core::offline_archive::ArchiveSession::cancel_pending_candidates);
                let advice=c.advised_pending();c.clear_source_advice();
                println!("OK cancelled {candidates} {advice}");
            }
            ["archive-library"]=>{
                use monkey_engine_core::offline_archive::identify;
                let result=(||->io::Result<_>{
                    if c.maintenance_blocked(){return Err(io::Error::other("library scan paused"));}
                    let mut entries=std::collections::BTreeMap::new();
                    let mut packages=Vec::new();
                    let mut folders=Vec::new();
                    let mut report=(scan_depth,0,0,0,0u128);
                    // Count directory depth from configured root. Include the
                    // two extra levels needed for a folder's metadata sidecar.
                    let within=|p:&Path|library_roots.iter().any(|(root,_)|
                        p.strip_prefix(root).is_ok_and(|rel|rel.components().count()<=scan_depth));
                    if !library_roots.is_empty(){
                        let roots=library_roots.iter().map(|(p,_)|p.clone()).collect();
                        let library=Library::open(roots,Limits{max_depth:scan_depth+2,max_entries:250_000})?;
                        let stats=library.summary();
                        report=(scan_depth,library.snapshot().visited,library.snapshot().skipped_links,stats.files,stats.file_bytes);
                        packages=library.packages(4096)?;
                        packages.retain(|p|p.path.parent().is_some_and(&within));
                        folders=library.title_folders(4096)?;
                        folders.retain(|p|within(p));
                        for candidate in library.packed_archives(4096)?{
                            if !candidate.index.parent().is_some_and(&within){continue;}
                            let path=candidate.index.canonicalize()?;
                            entries.insert(path,Some(candidate.format));
                        }
                    }
                    if let Some(path)=&primary_index{
                        entries.insert(path.clone(),identify(path).ok());
                    }
                    if entries.len()>4096||entries.keys().any(|p|p.to_str().is_none_or(|s|s.is_empty()||s.len()>3800)){
                        return Err(io::Error::other("archive catalogue limits"));
                    }
                    if packages.iter().any(|p|p.path.to_str().is_none_or(|s|s.is_empty()||s.len()>3800)){
                        return Err(io::Error::other("package catalogue path limits"));
                    }
                    // A directory represented by a packed index is not also a loose-folder card.
                    let packed_roots:std::collections::BTreeSet<_>=entries.keys().filter_map(|p|p.parent().map(Path::to_path_buf)).collect();
                    folders.retain(|p|!packed_roots.contains(p));
                    if folders.iter().any(|p|p.to_str().is_none_or(|s|s.is_empty()||s.len()>3800)){
                        return Err(io::Error::other("folder catalogue path limits"));
                    }
                    Ok((entries.into_iter().collect::<Vec<_>>(),packages,folders,report))
                })();
                match result{
                    Ok((entries,packages,folders,report))=>{
                        if let Err(e)=save_learning(&c,&mut active_learning){
                            eprintln!("Learning save: {e}");println!("ERR learning_save_failed");io::stdout().flush()?;continue;
                        }
                        if archive_profile_applied{c.disable_learning();c.release_title_cache();}
                        active_learning=None;archive_profile_applied=false;layout_counts=None;
                        active_network=None;switched_reference=None;
                        scan_report=Some(report);
                        package_catalogue=packages;
                        folder_catalogue=folders;
                        archive_generation=archive_generation.saturating_add(1);
                        archive_catalogue=entries;
                        if active_archive.as_ref().is_some_and(|p|!archive_catalogue.iter().any(|(q,_)|q==p)){
                            active_archive=None;
                        }
                        c.set_server_assistance(false);
                        runtime.release_preview()?;last_audit=None;audit_failed=false;
                        automatic_roots.clear();automatic_network.clear();auto_replicas=false;auto_reconnect=false;
                        archive_dual_ram=true;archive_learning=true;archive_assistance=false;archive_local_baseline=false;
                        println!("OK catalog {} {} {}",archive_generation,archive_catalogue.len(),
                            u8::from(!library_roots.is_empty()||primary_index.is_some()));
                    }
                    Err(e)=>{eprintln!("Archive catalogue: {e}");println!("ERR archive_catalogue_failed");}
                }
            }
            ["folder-library",generation]=>{
                match generation.parse::<u64>(){
                    Ok(g) if g!=0&&g==archive_generation=>println!("OK folders {g} {}",folder_catalogue.len()),
                    _=>println!("ERR stale_folder_catalogue"),
                }
            }
            ["folder-page",generation,start]=>{
                let result=(||->io::Result<String>{
                    let g=generation.parse::<u64>().map_err(io::Error::other)?;
                    let start=start.parse::<usize>().map_err(io::Error::other)?;
                    if g==0||g!=archive_generation||start>folder_catalogue.len(){return Err(invalid_args());}
                    let mut response=format!("folders-page {g} {start} {}",folder_catalogue.len());
                    for (i,p) in folder_catalogue.iter().enumerate().skip(start).take(16){
                        let name=p.to_str().ok_or_else(invalid_args)?;
                        response.push_str(&format!(" {i}:folder:{}:{}:{}",hex_bytes(name.as_bytes()),
                            root_label(p,&library_roots),sidecar_param(Some(p))));
                    }
                    Ok(response)
                })();
                match result{Ok(s)=>println!("OK {s}"),Err(_)=>println!("ERR folder_page_failed")}
            }
            ["title-icon",kind @ ("archive"|"folder"),generation,ordinal]=>{
                let result=(||->io::Result<String>{
                    let g=generation.parse::<u64>().map_err(io::Error::other)?;
                    let id=ordinal.parse::<usize>().map_err(io::Error::other)?;
                    if g==0||g!=archive_generation{return Err(invalid_args());}
                    let root=if *kind=="archive"{
                        archive_catalogue.get(id).and_then(|(p,_)|p.parent())
                    }else{folder_catalogue.get(id).map(PathBuf::as_path)}.ok_or_else(invalid_args)?;
                    Ok(monkey_engine_core::title_metadata::icon(root).ok()
                        .map_or_else(||"absent".into(),|bytes|hex_bytes(&bytes)))
                })();
                match result{Ok(s)=>println!("OK {s}"),Err(_)=>println!("ERR title_icon_failed")}
            }
            ["folder-status",generation,ordinal]=>{
                let result=(||->io::Result<&str>{
                    let g=generation.parse::<u64>().map_err(io::Error::other)?;
                    let id=ordinal.parse::<usize>().map_err(io::Error::other)?;
                    if g==0||g!=archive_generation{return Err(invalid_args());}
                    let p=folder_catalogue.get(id).ok_or_else(invalid_args)?;
                    let present=monkey_engine_core::title_metadata::param(p).is_ok()&&
                        ["eboot.bin","eboot2.bin"].iter().any(|name|fs::symlink_metadata(p.join(name)).is_ok_and(|m|m.is_file()));
                    Ok(if present{"present"}else{"unavailable"})
                })();
                match result{Ok(s)=>println!("OK {s}"),Err(_)=>println!("ERR folder_status_failed")}
            }
            ["package-library",generation]=>{
                match generation.parse::<u64>(){
                    Ok(g) if g!=0&&g==archive_generation=>println!("OK packages {g} {}",package_catalogue.len()),
                    _=>println!("ERR stale_package_catalogue"),
                }
            }
            ["package-page",generation,start]=>{
                use monkey_engine_core::package_metadata::Container;
                let result=(||->io::Result<String>{
                    let g=generation.parse::<u64>().map_err(io::Error::other)?;
                    let start=start.parse::<usize>().map_err(io::Error::other)?;
                    if g==0||g!=archive_generation||start>package_catalogue.len(){return Err(invalid_args());}
                    let mut response=format!("packages-page {g} {start} {}",package_catalogue.len());
                    for (i,p) in package_catalogue.iter().enumerate().skip(start).take(16){
                        let name=p.path.to_str().ok_or_else(invalid_args)?;
                        let hex:String=name.as_bytes().iter().map(|b|format!("{b:02x}")).collect();
                        let label=if p.path.extension().and_then(|s|s.to_str()).is_some_and(|s|s.eq_ignore_ascii_case("fpkg")){"fpkg"}else{"pkg"};
                        let (container,content,title)=match p.metadata.as_ref(){
                            Some(m)=>(match m.container{Container::Ps5Full=>"ps5",Container::Ps5Patch=>"patch",Container::Ps4=>"ps4"},
                                m.content_id.as_deref().unwrap_or("-"),m.title_id.as_deref().unwrap_or("-")),
                            None=>("unknown","-","-"),
                        };
                        response.push_str(&format!(" {i}:{label}:{container}:{}:{content}:{title}:{hex}:{}",p.bytes,root_label(&p.path,&library_roots)));
                    }
                    Ok(response)
                })();
                match result{Ok(s)=>println!("OK {s}"),Err(_)=>println!("ERR package_page_failed")}
            }
            ["package-status",generation,ordinal]=>{
                let result=(||->io::Result<&str>{
                    let g=generation.parse::<u64>().map_err(io::Error::other)?;
                    let id=ordinal.parse::<usize>().map_err(io::Error::other)?;
                    if g==0||g!=archive_generation{return Err(invalid_args());}
                    let p=package_catalogue.get(id).ok_or_else(invalid_args)?;
                    Ok(p.recheck().label())
                })();
                match result{Ok(s)=>println!("OK {s}"),Err(_)=>println!("ERR package_status_failed")}
            }
            ["archive-library-page",generation,start]=>{
                use monkey_engine_core::offline_archive::Format;
                let result=(||->io::Result<String>{
                    let g=generation.parse::<u64>().map_err(io::Error::other)?;
                    let start=start.parse::<usize>().map_err(io::Error::other)?;
                    if g==0||g!=archive_generation||start>archive_catalogue.len(){return Err(invalid_args());}
                    let mut response=format!("catalog-page {g} {start} {}",archive_catalogue.len());
                    for (i,(path,format)) in archive_catalogue.iter().enumerate().skip(start).take(16){
                        let name=path.to_str().ok_or_else(invalid_args)?;
                        let hex:String=name.as_bytes().iter().map(|b|format!("{b:02x}")).collect();
                        let format=match format{Some(Format::Zstd)=>"zstd",Some(Format::Lz4)=>"lz4",None=>"unavailable"};
                        response.push_str(&format!(" {i}:{format}:{hex}:{}:{}",root_label(path,&library_roots),sidecar_param(path.parent())));
                    }
                    Ok(response)
                })();
                match result{Ok(s)=>println!("OK {s}"),Err(_)=>println!("ERR archive_catalogue_page_failed")}
            }
            [action @ ("archive-open"|"archive-switch-local"),generation,ordinal]=>{
                use monkey_engine_core::offline_archive::{identify,Format};
                let result=(||->io::Result<&str>{
                    let g=generation.parse::<u64>().map_err(io::Error::other)?;
                    let id=ordinal.parse::<usize>().map_err(io::Error::other)?;
                    if g==0||g!=archive_generation{return Err(invalid_args());}
                    let (path,format)=archive_catalogue.get(id).ok_or_else(invalid_args)?;
                    let observed=identify(path).ok();
                    if observed!=*format{return Err(io::Error::other("archive changed; refresh catalogue"));}
                    if *action=="archive-switch-local"{
                        if c.maintenance_blocked()||observed.is_none(){return Err(invalid_args());}
                        let change=runtime.begin_source_change(&c)?;
                        let previous=runtime.preview().ok_or_else(invalid_args)?;
                        if active_network.is_none()&&active_archive.as_ref()==Some(path){return Err(invalid_args());}
                        let mut next=monkey_engine_core::offline_archive::ArchiveSession::open(path)?;
                        if let Some(root)=&map_root{next.prepare_disk_catalogue(root,250_000,4_000_000)?;}
                        else{next.prepare_catalogue(250_000,4_000_000)?;}
                        let next=previous.verified_replacement(next,host_settings(workers,cache),1_000_000,auto_replicas).map_err(io::Error::other)?;
                        let mut local_candidates=automatic_roots.clone();
                        let mut network_candidates=automatic_network.clone();
                        if auto_replicas{
                            if let Some((address,old,_,_))=&active_network{
                                let root=old.rsplit_once('/').map_or("",|(root,_)|root);
                                let entry=(*address,root.to_owned());
                                if !network_candidates.contains(&entry)&&network_candidates.len()<15{network_candidates.push(entry);}
                            }
                            if let Some(root)=active_archive.as_deref().and_then(Path::parent){
                                let root=root.to_path_buf();
                                if !local_candidates.contains(&root)&&local_candidates.len()<15{local_candidates.push(root);}
                            }
                        }
                        local_candidates.retain(|root|Some(root.as_path())!=path.parent());
                        let counts=checked_switch_candidates(&next,path,&mut local_candidates,&mut network_candidates)?;
                        let reference=if active_archive.is_some()&&active_archive==primary_index&&!volume_digests.is_empty(){
                            previous.title_identity()
                        }else{switched_reference};
                        // Publish only after all fallible preparation succeeds.
                        runtime.commit_source_change(&c,change,next)?;
                        switched_reference=reference;
                        automatic_roots=local_candidates;automatic_network=network_candidates;
                        active_network=None;active_archive=Some(path.clone());
                        last_audit=None;audit_failed=false;
                        layout_counts=Some(counts);
                        c.clear_source_advice();
                        return Ok(match observed{Some(Format::Zstd)=>"zstd",Some(Format::Lz4)=>"lz4",None=>unreachable!()});
                    }
                    if active_network.is_some()||active_archive.as_ref()!=Some(path){
                        save_learning(&c,&mut active_learning)?;
                        if archive_profile_applied{c.disable_learning();}
                        active_learning=None;archive_profile_applied=false;layout_counts=None;
                        c.set_server_assistance(false);c.release_title_cache();
                        active_network=None;active_archive=Some(path.clone());switched_reference=None;
                        runtime.release_preview()?;last_audit=None;audit_failed=false;
                        automatic_roots.clear();automatic_network.clear();auto_replicas=false;auto_reconnect=false;
                        archive_dual_ram=true;archive_learning=true;archive_assistance=false;archive_local_baseline=false;
                    }
                    Ok(match observed{Some(Format::Zstd)=>"zstd",Some(Format::Lz4)=>"lz4",None=>"unavailable"})
                })();
                match result{Ok(s)=>println!("OK {s}"),Err(e)=>{eprintln!("Archive open: {e}");println!("ERR archive_open_failed");}}
            }
            [action @ ("archive-network-open"|"archive-switch-network"),address,encoded,format,size]=>{
                use monkey_engine_core::{bananapipe::{Bnp2Location,Bnp2File},offline_archive::Format};
                let result=(||->io::Result<&str>{
                    if c.maintenance_blocked(){return Err(io::Error::other("preparation paused"));}
                    let address=address.parse::<std::net::SocketAddrV4>().map_err(io::Error::other)?;
                    if encoded.len()>8192||!encoded.len().is_multiple_of(2)||!encoded.is_ascii(){return Err(invalid_args());}
                    let bytes=encoded.as_bytes().as_chunks::<2>().0.iter().map(|p|u8::from_str_radix(
                        std::str::from_utf8(p).expect("ASCII"),16).map_err(io::Error::other)).collect::<io::Result<Vec<_>>>()?;
                    let path=String::from_utf8(bytes).map_err(io::Error::other)?;
                    let mut file=Bnp2File::open(&Bnp2Location::new(address,path.clone())?.with_options(network_options))?;
                    let bytes=size.parse::<u64>().map_err(io::Error::other)?;
                    if file.len()!=bytes||!(128..=512*1024*1024).contains(&bytes){return Err(invalid_args());}
                    let mut magic=[0;8];file.read_exact_at(0,&mut magic)?;
                    let observed=match (&magic,*format){
                        (b"AMPRZPK1","zstd")=>Format::Zstd,
                        (b"AMPRPAK4","lz4")=>Format::Lz4,
                        _=>return Err(io::Error::other("network archive changed; rescan")),
                    };
                    let next=(address,path,observed,bytes);
                    if *action=="archive-switch-network"{
                        if active_network.as_ref()==Some(&next){return Err(invalid_args());}
                        let change=runtime.begin_source_change(&c)?;
                        let previous=runtime.preview().ok_or_else(invalid_args)?;
                        let root=network_generations.indexes();
                        let mut candidate=monkey_engine_core::offline_archive::ArchiveSession::open_network_with_options(address,&next.1,root,network_options)?;
                        if candidate.summary().format!=observed||candidate.summary().index_bytes!=bytes{return Err(invalid_args());}
                        candidate.prepare_disk_catalogue(root,250_000,4_000_000)?;
                        let candidate=previous.verified_replacement(candidate,host_settings(workers,cache),1_000_000,auto_replicas).map_err(io::Error::other)?;
                        let mut local_candidates=automatic_roots.clone();
                        let mut network_candidates=automatic_network.clone();
                        if auto_replicas{
                            if let Some((old_address,old,_,_))=&active_network{
                                let root=old.rsplit_once('/').map_or("",|(root,_)|root);
                                let entry=(*old_address,root.to_owned());
                                if !network_candidates.contains(&entry)&&network_candidates.len()<15{network_candidates.push(entry);}
                            }
                            if let Some(root)=active_archive.as_deref().and_then(Path::parent){
                                let root=root.to_path_buf();
                                if !local_candidates.contains(&root)&&local_candidates.len()<15{local_candidates.push(root);}
                            }
                        }
                        let primary_root=next.1.rsplit_once('/').map_or("",|(root,_)|root);
                        network_candidates.retain(|(a,r)|*a!=address||r!=primary_root);
                        let index=candidate.network_index().ok_or_else(invalid_args)?.path.as_path();
                        let counts=checked_switch_candidates(&candidate,index,&mut local_candidates,&mut network_candidates)?;
                        let reference=if active_archive.is_some()&&active_archive==primary_index&&!volume_digests.is_empty(){
                            previous.title_identity()
                        }else{switched_reference};
                        network_generations.record(address,&next.1,candidate.network_index().ok_or_else(invalid_args)?)?;
                        runtime.commit_source_change(&c,change,candidate)?;
                        switched_reference=reference;
                        automatic_roots=local_candidates;automatic_network=network_candidates;
                        active_archive=None;active_network=Some(next);
                        last_audit=None;audit_failed=false;
                        layout_counts=Some(counts);
                        c.clear_source_advice();
                        return Ok(if observed==Format::Zstd{"zstd"}else{"lz4"});
                    }
                    if active_network.as_ref()!=Some(&next){
                        save_learning(&c,&mut active_learning)?;
                        if archive_profile_applied{c.disable_learning();}
                        active_learning=None;archive_profile_applied=false;layout_counts=None;
                        c.set_server_assistance(false);c.release_title_cache();
                        active_archive=None;active_network=Some(next);switched_reference=None;
                        runtime.release_preview()?;last_audit=None;audit_failed=false;
                        automatic_roots.clear();automatic_network.clear();auto_replicas=false;auto_reconnect=false;
                        archive_dual_ram=true;archive_learning=true;archive_assistance=false;archive_local_baseline=false;
                    }
                    Ok(if observed==Format::Zstd{"zstd"}else{"lz4"})
                })();
                match result{Ok(s)=>println!("OK {s}"),Err(e)=>{eprintln!("Network archive open: {e}");println!("ERR archive_network_open_failed");}}
            }
            ["archive-switch-status"]=>{
                let ready=runtime.preview().is_some_and(|s|s.prepared_mode().is_some());
                let ordinal=runtime.preview().and_then(|s|s.selected()).map(|s|s.entry.ordinal);
                let state=if ready{"verified"}else{"unprepared"};
                println!("OK switch-status {state} {} {}",u8::from(c.maintenance_blocked()),ordinal.map_or_else(||"-".into(),|n|n.to_string()));
            }
            ["archive-close"]=>{
                if let Err(e)=monkey_engine_core::platform::release_reader(&mut runtime,||save_learning(&c,&mut active_learning)){
                    eprintln!("Learning save: {e}");println!("ERR learning_save_failed");io::stdout().flush()?;continue;
                }
                active_learning=None;layout_counts=None;
                c.set_server_assistance(false);c.release_title_cache();
                let had_archive=active_archive.is_some()||active_network.is_some();
                active_network=None;active_archive=None;switched_reference=None;last_audit=None;audit_failed=false;
                automatic_roots.clear();automatic_network.clear();auto_replicas=false;auto_reconnect=false;archive_assistance=false;archive_local_baseline=false;
                if had_archive||archive_profile_applied||c.learning_occupancy().is_none(){
                    c.configure_session_ram(cache/4,cache-cache/4).map_err(io::Error::other)?;
                    c.enable_learning(1024,25_000).map_err(io::Error::other)?;
                    archive_profile_applied=false;
                }
                archive_dual_ram=true;archive_learning=true;last_network_read=None;c.set_session_disk_limit(None);
                println!("OK closed");
            }
            ["archive-info"]=>{
                use monkey_engine_core::offline_archive::{identify,Format};
                let format=if let Some((_,_,format,_))=&active_network{
                    if *format==Format::Zstd{"zstd"}else{"lz4"}
                }else{match &active_archive{
                    None=>"absent",
                    Some(path)=>match identify(path){
                        Ok(Format::Zstd)=>"zstd",
                        Ok(Format::Lz4)=>"lz4",
                        Err(_)=>"unavailable",
                    },
                }};
                println!("OK {format}");
            }
            ["archive-prepare"]=>{
                if c.maintenance_blocked(){println!("ERR archive_preparation_paused");}
                else if active_archive.is_some()||active_network.is_some(){
                    let start=Instant::now();
                    let result=if runtime.has_preview(){Ok(())}else{
                        use monkey_engine_core::offline_archive::ArchiveSession;
                        (||->io::Result<ArchiveSession>{
                            if let Some((address,path,format,bytes))=&active_network{
                                let root=network_generations.indexes();
                                let mut session=ArchiveSession::open_network_with_options(*address,path,root,network_options)?;
                                if session.summary().format!=*format||session.summary().index_bytes!=*bytes{return Err(invalid_args());}
                                session.prepare_disk_catalogue(root,250_000,4_000_000)?;
                                Ok(session)
                            }else{
                                let mut session=ArchiveSession::open(active_archive.as_deref().ok_or_else(invalid_args)?)?;
                                if let Some(root)=&map_root{session.prepare_disk_catalogue(root,250_000,4_000_000)?;}
                                else{session.prepare_catalogue(250_000,4_000_000)?;}
                                Ok(session)
                            }
                        })().and_then(|session|{
                                let path=active_archive.as_deref().or_else(||session.network_index().map(|m|m.path.as_path())).ok_or_else(invalid_args)?;
                                let layout=session.title_layout(path)?;
                                let mut local=0usize;let mut network=0usize;let mut rejected=0usize;
                                automatic_roots.retain(|root|{
                                    if layout.compare_local(root).unwrap_or(false){local+=1;true}
                                    else{rejected+=1;false}
                                });
                                automatic_network.retain(|(address,root)|{
                                    if layout.compare_network(*address,root).unwrap_or(false){network+=1;true}
                                    else{rejected+=1;false}
                                });
                                if let Some((address,path,_,_))=&active_network{
                                    network_generations.record(*address,path,session.network_index().ok_or_else(invalid_args)?)?;
                                }
                                layout_counts=Some((local,network,rejected));
                                runtime.publish_preview(session)?;
                                Ok(())
                            })
                    };
                    match result{
                        Ok(())=>{
                            let session=runtime.preview().expect("prepared archive");
                            let s=session.summary();
                            let g=session.catalogue_summary().expect("prepared catalogue");
                            let format=match s.format{
                                monkey_engine_core::offline_archive::Format::Zstd=>"zstd",
                                monkey_engine_core::offline_archive::Format::Lz4=>"lz4",
                            };
                            println!("OK prepared {format} {} {} {} {} {} {} {} {} {} {} {} {} {}",s.files,s.chunks,s.volumes,
                                s.index_bytes,s.logical_bytes,start.elapsed().as_micros().min(u128::from(u64::MAX)),
                                g.mapped_files,g.empty_files,g.loose_files,g.block_references,g.referenced_volumes,
                                g.mapped_logical_bytes,g.referenced_stored_bytes);
                        }
                        Err(e)=>{eprintln!("Archive preparation: {e}");println!("ERR archive_preparation_failed");}
                    }
                }else{println!("ERR archive_unconfigured");}
            }
            ["archive-layout-status"]=>{
                if let (Some(session),Some((local,network,rejected)))=(runtime.preview(),layout_counts){
                    let (storage,reused,bytes)=session.disk_index().map_or(("memory",false,session.summary().index_bytes),
                        |m|("disk",m.reused,m.bytes));
                    println!("OK layout {storage} {} {bytes} {local} {network} {rejected}",u8::from(reused));
                }else{println!("OK layout unprepared 0 0 0 0 0");}
            }
            ["archive-page",start]=>{
                let result=(||->io::Result<String>{
                    let start=start.parse::<u64>().map_err(|_|io::Error::other("invalid page"))?;
                    let session=runtime.preview_mut().ok_or_else(||io::Error::other("archive not prepared"))?;
                    let entries=session.page(start,3)?;
                    Ok(entries.iter().map(|e|{
                        let name:String=e.name.as_bytes().iter().map(|b|format!("{b:02x}")).collect();
                        format!("{}:{}:{}:{name}",e.ordinal,e.length,u8::from(e.packed))
                    }).collect::<Vec<_>>().join(" "))
                })();
                match result{
                    Ok(s)=>println!("OK page {s}"),
                    Err(e)=>{eprintln!("Archive page: {e}");println!("ERR archive_page_failed");}
                }
            }
            ["archive-advice-config",enabled @ ("0"|"1")]=>{
                let enabled=*enabled=="1"&&(active_archive.is_some()||active_network.is_some())&&cache_lock.is_some();
                c.set_server_assistance(enabled);
                println!("OK advice {}",u8::from(enabled));
            }
            ["title-playgo-get",id]=>{
                match title_profiles.playgo(id){
                    Ok(enabled) if profile_path.is_some()=>println!("OK playgo {} stored",u8::from(enabled)),
                    Ok(enabled)=>println!("OK playgo {} unavailable",u8::from(enabled)),
                    Err(_)=>println!("ERR title_playgo_invalid"),
                }
            }
            ["title-playgo-set",id,flag @ ("0"|"1")]=>{
                let result=(||->io::Result<()>{
                    let path=profile_path.as_ref().ok_or_else(invalid_args)?;
                    let mut next=title_profiles.clone();next.set_playgo(id,*flag=="1")?;
                    next.save(path)?;title_profiles=next;Ok(())
                })();
                match result{
                    Ok(())=>println!("OK playgo {} stored",flag),
                    Err(_)=>println!("ERR title_playgo_save_failed"),
                }
            }
            ["title-profile-get",id]=>{
                match title_profiles.get(id){
                    Ok(Some(p))=>println!("OK saved {}",p.encode()),
                    Ok(None) if profile_path.is_some()=>println!("OK missing"),
                    Ok(None)=>println!("OK unavailable"),
                    Err(_)=>println!("ERR title_profile_invalid"),
                }
            }
            ["title-profile-set",id,flags]=>{
                let result=(||->io::Result<()>{
                    let path=profile_path.as_ref().ok_or_else(invalid_args)?;
                    let mut next=title_profiles.clone();next.set(id,Profile::parse(flags)?)?;
                    next.save(path)?;title_profiles=next;Ok(())
                })();
                match result{Ok(())=>println!("OK saved"),Err(_)=>println!("ERR title_profile_save_failed")}
            }
            ["archive-profile",automatic,reconnect,dual,learning,assistance,baseline]=>{
                let flags=[*automatic,*reconnect,*dual,*learning,*assistance,*baseline];
                let current=[auto_replicas,auto_reconnect,archive_dual_ram,archive_learning,archive_assistance,archive_local_baseline];
                if flags.iter().any(|f|!matches!(*f,"0"|"1")){println!("ERR archive_profile_bounds");}
                else if flags.map(|f|f=="1")==current{println!("OK profile");}
                else{
                    if let Err(e)=save_learning(&c,&mut active_learning){
                        eprintln!("Learning save: {e}");println!("ERR learning_save_failed");io::stdout().flush()?;continue;
                    }
                    if archive_profile_applied{c.disable_learning();c.release_title_cache();}
                    active_learning=None;layout_counts=None;
                    (auto_replicas,auto_reconnect,archive_dual_ram,archive_learning,archive_assistance)=
                        (*automatic=="1",*reconnect=="1",*dual=="1",*learning=="1",*assistance=="1");
                    c.set_server_assistance(false);
                    archive_local_baseline=*baseline=="1";
                    automatic_roots.clear();automatic_network.clear();
                    runtime.release_preview()?;archive_profile_applied=false;
                    println!("OK profile");
                }
            }
            ["archive-candidate-local",generation,ordinal]=>{
                let result=(||->io::Result<()>{
                    let generation=generation.parse::<u64>().map_err(io::Error::other)?;
                    let ordinal=ordinal.parse::<usize>().map_err(io::Error::other)?;
                    if generation!=archive_generation||!auto_replicas{return Err(invalid_args());}
                    let (p,fmt)=archive_catalogue.get(ordinal).ok_or_else(invalid_args)?;
                    if let Some((_,path,format,_))=&active_network{
                        if *fmt!=Some(*format)||p.file_name()!=Path::new(path).file_name(){return Err(invalid_args());}
                    }else{
                        let active=active_archive.as_ref().ok_or_else(invalid_args)?;
                        if p==active||*fmt!=monkey_engine_core::offline_archive::identify(active).ok()||p.file_name()!=active.file_name(){return Err(invalid_args());}
                    }
                    let root=p.parent().ok_or_else(invalid_args)?.to_path_buf();
                    if !automatic_roots.contains(&root){
                        if automatic_roots.len()>=15{return Err(invalid_args());}
                        save_learning(&c,&mut active_learning)?;
                        if archive_profile_applied{c.disable_learning();c.release_title_cache();}
                        active_learning=None;archive_profile_applied=false;
                        automatic_roots.push(root);runtime.release_preview()?;layout_counts=None;
                    }
                    Ok(())
                })();
                match result{Ok(())=>println!("OK candidate"),Err(_)=>println!("ERR archive_candidate_failed")}
            }
            ["archive-candidate-network",address,encoded]=>{
                let result=(||->io::Result<()>{
                    if !auto_replicas||encoded.len()>8192||
                        !encoded.len().is_multiple_of(2)||!encoded.is_ascii(){return Err(invalid_args());}
                    let address=address.parse::<std::net::SocketAddrV4>().map_err(io::Error::other)?;
                    let bytes=encoded.as_bytes().as_chunks::<2>().0.iter().map(|p|u8::from_str_radix(
                        std::str::from_utf8(p).expect("ASCII"),16).map_err(io::Error::other)).collect::<io::Result<Vec<_>>>()?;
                    let path=String::from_utf8(bytes).map_err(io::Error::other)?;
                    monkey_engine_core::bananapipe::Bnp2Location::new(address,path.clone())?;
                    let (root,name)=path.rsplit_once('/').unwrap_or(("",path.as_str()));
                    if let Some((primary,primary_path,_,_))=&active_network{
                        if (*primary==address&&*primary_path==path)||Path::new(primary_path).file_name().and_then(|n|n.to_str())!=Some(name){return Err(invalid_args());}
                    }else{
                        let active=active_archive.as_ref().ok_or_else(invalid_args)?;
                        if active.file_name().and_then(|n|n.to_str())!=Some(name){return Err(invalid_args());}
                    }
                    let entry=(address,root.to_owned());
                    if !automatic_network.contains(&entry){
                        if automatic_network.len()>=15{return Err(invalid_args());}
                        save_learning(&c,&mut active_learning)?;
                        if archive_profile_applied{c.disable_learning();c.release_title_cache();}
                        active_learning=None;archive_profile_applied=false;
                        automatic_network.push(entry);runtime.release_preview()?;layout_counts=None;
                    }
                    Ok(())
                })();
                match result{Ok(())=>println!("OK candidate"),Err(_)=>println!("ERR archive_candidate_failed")}
            }
            ["archive-select",ordinal]=>{
                let result=(||->io::Result<String>{
                    if c.maintenance_blocked(){return Err(io::Error::other("preparation paused"));}
                    let ordinal=ordinal.parse::<u64>().map_err(|_|io::Error::other("invalid ordinal"))?;
                    c.set_forge_network_lanes(network_workers);
                    let session=runtime.preview_mut().ok_or_else(||io::Error::other("archive not prepared"))?;
                    let start=Instant::now();
                    let already_prepared=session.selected().is_some_and(|s|s.entry.ordinal==ordinal)&&session.prepared_mode().is_some();
                    let selected=session.select_retaining_sources(ordinal,1_000_000)?;
                    let (blocks,volumes,stored)=if let Some(map)=&selected.layout{
                        let stored=map.blocks.iter().try_fold(0u64,|sum,b|
                            sum.checked_add(b.block.packed_len as u64).ok_or_else(||io::Error::other("packed bytes overflow")))?;
                        (map.blocks.len(),map.volumes.len(),stored)
                    }else{(0,0,0)};
                    let (id,length,packed)=(selected.entry.ordinal,selected.entry.length,selected.entry.packed);
                    let layouts=selected.layout.as_ref().map(|map|map.volumes.clone()).unwrap_or_default();
                    if !archive_profile_applied{
                        // Network preference may reduce, never expand, the owner-configured host RAM budget.
                        let session_cache=if network_session{network_ram.min(cache)}else{cache};
                        let packed_ram=if archive_dual_ram{session_cache/4}else{0};
                        c.configure_session_ram(packed_ram,session_cache-packed_ram).map_err(io::Error::other)?;
                        if archive_learning{
                            let title=session.title_identity().ok_or_else(invalid_args)?;
                            active_learning=Some(ActiveLearning::start(&mut c,profile_path.as_deref().and_then(Path::parent),title)?);
                        }else{c.disable_learning();active_learning=None;}
                        archive_profile_applied=true;
                    }
                    let configured=!volume_digests.is_empty()&&((active_archive.is_some()&&active_archive==primary_index)||
                        switched_reference.is_some_and(|t|session.title_identity()==Some(t)));
                    let mode=if packed&&length>0&&(configured||archive_local_baseline){
                        let settings=host_settings(workers,cache);
                        let mode=if already_prepared{Ok(session.prepared_mode().expect("prepared member"))}else if configured{
                            session.initialize_selected_reusing(&volume_digests,&volume_copies,settings,1_000_000)
                        }else{
                            session.initialize_selected_local_reusing(settings,1_000_000)
                        }.map_err(io::Error::other)?;
                        if auto_replicas{
                            for v in &layouts{
                                let base=active_archive.as_deref().and_then(Path::parent)
                                    .or_else(||session.network_index().and_then(|m|m.path.parent()));
                                let Some(base)=base else{continue;};
                                let Ok(relative)=v.path.strip_prefix(base)else{continue;};
                                let Some(name)=relative.to_str().map(str::to_owned)else{continue;};
                                // Only already catalogued sibling sources are proposed.
                                // Byte identity is checked by the existing incremental verifier.
                                for root in &automatic_roots{
                                    let p=root.join(&name);
                                    if fs::symlink_metadata(&p).is_ok_and(|m|m.is_file()&&m.len()==v.bytes){
                                        let _=session.queue_selected_replica(v.id,monkey_engine_core::storage::CopyEndpoint::Local(p));
                                    }
                                }
                                for (address,root) in &automatic_network{
                                    let path=if root.is_empty(){name.clone()}else{format!("{root}/{name}")};
                                    if let Ok(loc)=monkey_engine_core::bananapipe::Bnp2Location::new(*address,path).map(|p|p.with_options(network_options)){
                                        let _=session.queue_selected_replica(v.id,monkey_engine_core::storage::CopyEndpoint::BananaPipe(loc));
                                    }
                                }
                            }
                        }
                        match mode{
                            CopyMode::Unavailable=>"unavailable",CopyMode::Single=>"single",
                            CopyMode::Dual=>"dual",CopyMode::MultiSource=>"multi",
                        }
                    }else if !packed&&length>0&&archive_local_baseline{
                        session.initialize_selected_loose()?;"loose"
                    }else{"geometry"};
                    let s=c.status();
                    Ok(format!("selected {id} {length} {} {blocks} {volumes} {stored} {} {mode} {} {} {} {} {}",
                        u8::from(packed),start.elapsed().as_micros().min(u128::from(u64::MAX)),
                        s.ram_capacity.0,s.ram_capacity.1,u8::from(s.cache.is_some()),
                        u8::from(s.learning.is_some()),s.active_workers))
                })();
                match result{
                    Ok(s)=>println!("OK {s}"),
                    Err(e)=>{eprintln!("Archive selection: {e}");println!("ERR archive_selection_failed");}
                }
            }
            [action @ ("archive-mode"|"archive-refresh"|"archive-idle-refresh"),ordinal]=>{
                use monkey_engine_core::storage::CopyRefresh;
                let result=(||->io::Result<String>{
                    let id=ordinal.parse::<u64>().map_err(io::Error::other)?;
                    let session=runtime.preview().ok_or_else(||io::Error::other("archive not prepared"))?;
                    if session.selected().is_none_or(|s|s.entry.ordinal!=id){return Err(io::Error::other("selection changed"));}
                    let step=if *action=="archive-refresh"||(*action=="archive-idle-refresh"&&auto_reconnect){
                        monkey_engine_core::platform::background_step(&mut runtime,&mut c,|runtime,_|{
                            let session=runtime.preview_mut().ok_or_else(||io::Error::other("archive not prepared"))?;
                            Ok::<_,io::Error>(match session.refresh_title_sources(){
                                None=>"none",Some(CopyRefresh::Idle)=>"idle",Some(CopyRefresh::Waiting)=>"waiting",
                                Some(CopyRefresh::Checking{..})=>"checking",Some(CopyRefresh::Added)=>"added",
                                Some(CopyRefresh::Reopened)=>"reopened",Some(CopyRefresh::Rejected(_))=>"rejected",
                                Some(CopyRefresh::RetryLater(_))=>"retry",
                            })
                        })?.unwrap_or("paused")
                    }else{"none"};
                    let session=runtime.preview().ok_or_else(||io::Error::other("archive not prepared"))?;
                    let mode=match session.prepared_mode(){
                        None if session.loose_prepared()=>"loose",
                        None=>"geometry",Some(CopyMode::Unavailable)=>"unavailable",
                        Some(CopyMode::Single)=>"single",Some(CopyMode::Dual)=>"dual",Some(CopyMode::MultiSource)=>"multi",
                    };
                    Ok(format!("mode {mode} {step}"))
                })();
                match result{Ok(s)=>println!("OK {s}"),Err(_)=>println!("ERR archive_mode_failed")}
            }
            ["archive-title-sources"]=>{
                let status=runtime.preview().and_then(|s|s.title_source_status());
                if let Some(s)=status{
                    let mode=match s.mode{
                        None=>"partial",Some(CopyMode::Unavailable)=>"unavailable",
                        Some(CopyMode::Single)=>"single",Some(CopyMode::Dual)=>"dual",Some(CopyMode::MultiSource)=>"multi",
                    };
                    println!("OK title-sources {mode} {} {} {} {} {}",s.referenced,s.verified,s.available,s.pending,s.missing_copies);
                }else{println!("OK title-sources unprepared 0 0 0 0 0");}
            }
            ["archive-copies",ordinal]=>{
                let result=(||->io::Result<String>{
                    let id=ordinal.parse::<u64>().map_err(io::Error::other)?;
                    let session=runtime.preview().ok_or_else(invalid_args)?;
                    if session.selected().is_none_or(|s|s.entry.ordinal!=id){return Err(invalid_args());}
                    let mut out=format!("copies {}",session.selected_pending_count());
                    for (volume,side,available,network,stats) in session.selected_copy_statistics().into_iter().take(512){
                        out.push_str(&format!(" {volume}:{side}:{}:{}:{}:{}:{}:{}",u8::from(available),u8::from(network),
                            stats.completed_ranges,stats.verified_bytes,stats.failed_ranges,stats.measured_bytes_per_second.unwrap_or(0)));
                    }
                    Ok(out)
                })();
                match result{Ok(s)=>println!("OK {s}"),Err(_)=>println!("ERR archive_copies_failed")}
            }
            ["archive-mirror-status"]=>{
                let (enabled,used,records)=if let Some((used,records))=c.title_cache_usage(){(true,used,records)}
                    else{c.sparse_mirror_usage().map_or((false,0,0),|(used,records)|(true,used,records))};
                println!("OK mirror {} {used} {records}",u8::from(enabled));
            }
            ["archive-title-cache-status"]=>{
                let title=runtime.preview().and_then(|s|s.title_identity());
                if let Some((title,count))=title.and_then(|t|c.title_cached_blocks(t).map(|n|(t,n))){
                    println!("OK title-cache 1 {} {count}",title.blocks);
                }else{println!("OK title-cache 0 0 0");}
            }
            ["archive-bitmap-status"]=>{
                println!("OK bitmap {}",c.title_bitmap_bytes());
            }
            ["archive-compact-state"]=>{
                let result=runtime.preview().and_then(|s|s.title_identity())
                    .ok_or_else(invalid_args).and_then(|title|c.compact_title_cache(title).map_err(io::Error::other));
                match result{Ok(changed)=>println!("OK compacted {}",u8::from(changed)),Err(_)=>println!("ERR archive_compact_failed")}
            }
            [action @ ("network-preview-old"|"network-clear-old")]=>{
                let result=(||->io::Result<(usize,u64)>{
                    let clear=*action=="network-clear-old";
                    if clear&&(active_network.is_some()||active_archive.is_some()||runtime.has_preview()||c.maintenance_blocked()){return Err(io::Error::other("close reader before maintenance"));}
                    network_generations.maintain_old(clear)
                })();
                match result{Ok((count,bytes))=>println!("OK old {count} {bytes}"),Err(_)=>println!("ERR generation_maintenance_blocked")}
            }
            [action @ ("network-preview-pending"|"network-clear-pending")]=>{
                let result=(||->io::Result<(usize,u64)>{
                    let clear=*action=="network-clear-pending";
                    if clear&&(runtime.has_preview()||c.maintenance_blocked()){return Err(io::Error::other("close reader before maintenance"));}
                    let root=network_generations.indexes();
                    monkey_engine_core::persistent_index::maintain_pending(root,clear)
                })();
                match result{Ok((count,bytes))=>println!("OK pending {count} {bytes}"),Err(_)=>println!("ERR pending_maintenance_blocked")}
            }
            ["archive-rebuild-state"]=>{
                let result=runtime.preview().and_then(|s|s.title_identity())
                    .ok_or_else(invalid_args).and_then(|title|c.invalidate_title_cache(title).map_err(io::Error::other));
                match result{Ok(())=>println!("OK rebuilt"),Err(_)=>println!("ERR archive_rebuild_failed")}
            }
            ["archive-rebuild-all-state"]=>{
                match c.invalidate_all_title_caches(){
                    Ok(count)=>println!("OK rebuilt-all {count}"),
                    Err(e)=>{eprintln!("Rebuild all title states: {e}");println!("ERR archive_rebuild_all_failed");}
                }
            }
            ["archive-reclaim-state"]=>{
                let result=runtime.preview().and_then(|s|s.title_identity())
                    .ok_or_else(invalid_args).and_then(|title|c.reclaim_title_cache(title).map_err(io::Error::other));
                match result{Ok(bytes)=>println!("OK reclaimed {bytes}"),Err(_)=>println!("ERR archive_reclaim_failed")}
            }
            ["archive-advice-step",ordinal]=>{
                let result=(||->io::Result<String>{
                    let id=ordinal.parse::<u64>().map_err(io::Error::other)?;
                    let session=runtime.preview().ok_or_else(invalid_args)?;
                    if session.selected().is_none_or(|s|s.entry.ordinal!=id){return Err(invalid_args());}
                    let outcome=monkey_engine_core::platform::background_step(&mut runtime,&mut c,|_,c|{
                        Ok::<_,io::Error>(match c.advised_step().map_err(io::Error::other)?{
                            None=>"idle",Some(Store::Written)=>"written",Some(Store::Existing)=>"existing",
                            Some(Store::Denied|Store::Review)=>"denied",
                        })
                    })?.unwrap_or("paused");
                    Ok(format!("advice-step {outcome} {}",c.advised_pending()))
                })();
                match result{Ok(s)=>println!("OK {s}"),Err(e)=>{eprintln!("SSD advice: {e}");println!("ERR archive_advice_failed");}}
            }
            ["archive-assist",id,off,len]=>{
                let result=(||->io::Result<String>{
                    if !archive_assistance||c.maintenance_blocked()||cache_lock.is_none(){return Err(invalid_args());}
                    let id=id.parse::<u64>().map_err(io::Error::other)?;
                    let offset=off.parse::<u64>().map_err(io::Error::other)?;
                    let length=len.parse::<usize>().map_err(io::Error::other)?;
                    if !(1..=MIB).contains(&length){return Err(invalid_args());}
                    let session=runtime.preview_mut().ok_or_else(invalid_args)?;
                    if session.selected().is_none_or(|s|s.entry.ordinal!=id){return Err(invalid_args());}
                    let (written,existing,denied)=session.assist_selected(&mut c,offset,length).map_err(io::Error::other)?;
                    Ok(format!("assist {written} {existing} {denied}"))
                })();
                match result{Ok(s)=>println!("OK {s}"),Err(e)=>{eprintln!("Archive assistance: {e}");println!("ERR archive_assist_failed");}}
            }
            ["archive-read",id,off,len]=>{
                let result=(||->io::Result<String>{
                    let id=id.parse::<u64>().map_err(io::Error::other)?;
                    let offset=off.parse::<u64>().map_err(io::Error::other)?;
                    let length=len.parse::<usize>().map_err(io::Error::other)?;
                    if !(1..=MIB).contains(&length){return Err(io::Error::other("read length"));}
                    let expected=monkey_engine_core::application_data::selection(&runtime)?;
                    if expected.ordinal!=id{return Err(io::Error::other("selection changed"));}
                    // Network preference may reduce, never expand, the owner-configured host RAM budget.
                    let session_cache=if network_session{network_ram.min(cache)}else{cache};
                    let packed_ram=if archive_dual_ram{session_cache/4}else{0};
                    c.configure_session_ram(packed_ram,session_cache-packed_ram).map_err(io::Error::other)?;
                    pending_prefetch=None;
                    let delivery=monkey_engine_core::application_data::read(&mut runtime,&mut c,expected,offset,length,pressure)?;
                    let end=offset+length as u64;
                    let sequential=last_network_read==Some((expected,offset));
                    last_network_read=if network_session{Some((expected,end))}else{None};
                    // Queue at most one speculative window, never delay the
                    // foreground response for an extra synchronous network read.
                    if network_session&&network_prefetch&&sequential&&!pressure&&end<expected.length
                        &&runtime.preview().is_some_and(|s|s.prepared_mode().is_some()){
                        pending_prefetch=Some((expected,end,(expected.length-end).min(length as u64)as usize));
                    }
                    Ok(format!("read {} {} {} {} {} {}",delivery.bytes.len(),delivery.elapsed_us,
                        delivery.source_reads,delivery.packed_ram_hits,delivery.decoded_ram_hits,delivery.disk_hits))
                })();
                match result{
                    Ok(s)=>println!("OK {s}"),
                    Err(e)=>{eprintln!("Archive read: {e}");println!("ERR archive_read_failed");}
                }
            }
            ["archive-prefetch-step",ordinal]=>{
                let result=(||->io::Result<&str>{
                    let ordinal=ordinal.parse::<u64>().map_err(io::Error::other)?;
                    let Some((expected,offset,length))=pending_prefetch.take()else{return Ok("idle");};
                    if !network_session||!network_prefetch||pressure||c.maintenance_blocked(){return Ok("paused");}
                    if expected.ordinal!=ordinal||monkey_engine_core::application_data::selection(&runtime).ok()!=Some(expected){
                        return Ok("stale");
                    }
                    let session=runtime.preview_mut().ok_or_else(invalid_args)?;
                    match c.warm_verified_ram(|c|session.read_selected(c,offset,length,false)){
                        Ok(_)=>Ok("warmed"),Err(_)=>{last_network_read=None;Ok("failed")}
                    }
                })();
                match result{Ok(state)=>println!("OK prefetch-step {state}"),Err(_)=>println!("ERR archive_prefetch_failed")}
            }
            ["forge-data-status"]=>{
                let preparation=monkey_engine_core::application_data::preparation_status(&runtime);
                let catalogue=preparation.catalogue;
                let member=preparation.member;
                println!("OK forge-data {} {} {} {}",
                    u8::from(catalogue.is_some()),catalogue.map_or(0,|s|s.files),
                    u8::from(member.is_some()),member.map_or(0,|s|s.length));
            }
            ["archive-status"]=>{
                match (&active_archive,&last_audit,audit_failed){
                    (None,_,_)=>println!("OK unconfigured"),
                    (_,Some(report),_)=>println!("OK {}",archive_fields(report)),
                    (_,_,true)=>println!("OK failed"),
                    _=>println!("OK ready"),
                }
            }
            ["archive-audit",mode @ ("structure"|"decode")]=>{
                if let Some(path)=&active_archive{
                    let mode=if *mode=="decode"{AuditMode::Decode}else{AuditMode::Structure};
                    match audit_archive(path,mode){
                        Ok(report)=>{
                            println!("OK {}",archive_fields(&report));
                            last_audit=Some(report);audit_failed=false;
                        }
                        Err(_)=>{
                            last_audit=None;audit_failed=true;
                            println!("ERR archive_audit_failed");
                        }
                    }
                }else{println!("ERR archive_unconfigured");}
            }
            ["compare-status"]=>{
                match (comparison_input.filter(|_|active_archive.is_some()&&active_archive==primary_index),&last_comparison,comparison_failed){
                    (None,_,_)=>println!("OK unconfigured"),
                    (_,Some(r),_)=>println!("OK {r}"),
                    (_,_,true)=>println!("OK failed"),
                    _=>println!("OK ready"),
                }
            }
            ["compare-member"]=>{
                if let Some(index)=comparison_input.filter(|_|active_archive.is_some()&&active_archive==primary_index){
                    // Explicit, read-only comparison with independent originals.
                    // The common batch API reuses one reader and bounded scratch.
                    let result=if pairs.len()==1{
                        let (name,original)=pairs[0];
                        Reader::open_with_loose(index,name,loose.as_deref())
                            .and_then(|mut reader|scratch.compare(&mut reader,original))
                            .map(|r|format!("matched {} {} {}",r.bytes,r.windows,r.elapsed_us))
                    }else{
                        let started=Instant::now();
                        compare_members(index,&pairs,MIB).map(|reports|{
                            let bytes:u128=reports.iter().map(|r|u128::from(r.bytes)).sum();
                            let windows:u128=reports.iter().map(|r|u128::from(r.windows)).sum();
                            let elapsed=started.elapsed().as_micros().min(u128::from(u64::MAX));
                            format!("matched-batch {} {bytes} {windows} {elapsed}",reports.len())
                        })
                    };
                    match result{
                        Ok(r)=>{
                            println!("OK {r}");
                            last_comparison=Some(r);comparison_failed=false;
                        }
                        Err(_)=>{
                            last_comparison=None;comparison_failed=true;
                            println!("ERR comparison_failed");
                        }
                    }
                }else{println!("ERR comparison_unconfigured");}
            }
            ["geometry-status"]=>{
                println!("OK {}",geometry_fields(geometry.totals()));
            }
            ["source-status"]=>{
                match c.source_status("generated"){
                    Some(s)=>println!("OK {}",source_fields(&s)),
                    None=>println!("ERR source_unavailable"),
                }
            }
            ["dataset-status",id]=>{
                match id.parse::<usize>().ok().and_then(|id|dataset_stats.get(id)){
                    Some(s)=>println!("OK {} {} {} {}",s.verified,s.rejected,s.bytes,s.last_us),
                    None=>println!("ERR unknown_dataset"),
                }
            }
            ["list"]=>{
                match library.refresh(){
                    Ok(_) if !library.snapshot().truncated&&library.snapshot().errors==0=>{
                        let items=fixture.names.iter().enumerate().filter(|(i,_)|{
                            let p=&fixture.parts[*i];
                            library.item(p).is_some()&&matches!(format_probe::inspect(p),Ok(Header::ZstdFrame))
                        }).map(|(i,n)|format!("{i}:{}:{n}",fixture.raw[i].len())).collect::<Vec<_>>().join(" ");
                        println!("OK {items}");
                    }
                    _=>println!("ERR inventory_incomplete"),
                }
            }
            ["read",id,off,len]=>{
                if archive_profile_applied{
                    println!("ERR archive_session_active");io::stdout().flush()?;continue;
                }
                let dataset_id=id.parse::<usize>().ok().filter(|i|*i<dataset_stats.len());
                let r=(||->Option<(usize,f64)>{
                    let id=id.parse::<usize>().ok()?;let off=off.parse::<usize>().ok()?;let len=len.parse::<usize>().ok()?;
                    let t=Instant::now();
                    fixture.verify_range(&mut c,id,off,len).ok()?;
                    Some((len,t.elapsed().as_secs_f64()*1000.))
                })();
                if let Some((n,ms))=r{
                    verified_reads=verified_reads.saturating_add(1);
                    last_read_us=(ms*1000.) as u64;
                    if let Some(i)=dataset_id{
                        let s=&mut dataset_stats[i];s.verified=s.verified.saturating_add(1);
                        s.bytes=s.bytes.saturating_add(n as u64);s.last_us=last_read_us;
                    }
                    println!("OK {n} {ms:.6}");
                }else{
                    rejected_reads=rejected_reads.saturating_add(1);
                    if let Some(i)=dataset_id{let s=&mut dataset_stats[i];s.rejected=s.rejected.saturating_add(1);}
                    println!("ERR invalid_or_mismatch");
                }
            }
            ["cache-status"]=>{
                match (c.cache_snapshot(),c.remaining_write_budget()){
                    (Some(s),Some(budget))=>println!("OK enabled {} {} {} {} {} {}",
                        s.disk_bytes,s.remaining_capacity,budget,s.reads.disk_hits,s.reads.misses,s.reads.errors),
                    _=>println!("OK disabled"),
                }
            }
            ["cache-store",id]=>{
                if cache_lock.is_none()||c.maintenance_blocked(){println!("ERR cache_unavailable_or_pressure");}
                else if let Some(id)=id.parse::<usize>().ok().filter(|id|*id<fixture.names.len()){
                    match fixture.cache_dataset(&mut c,id){
                        Ok((written,existing,denied))=>println!("OK {written} {existing} {denied}"),
                        Err(_)=>println!("ERR cache_store_failed"),
                    }
                }else{println!("ERR unknown_dataset");}
            }
            ["settings-mode"]=>{
                println!("OK {}",if settings_path.is_none(){"session"}else if settings_exists{"saved"}else{"unsaved"});
            }
            ["settings",w,m]=>{
                let parsed=w.parse::<usize>().ok().zip(m.parse::<usize>().ok());
                if let Some((nw,nm))=parsed.filter(|(w,m)|(1..=4).contains(w)&&[0,2,4,8,16,32,64].contains(m)){
                    let changed=nw!=workers||nm*MIB!=cache;
                    if changed{
                        if let Err(e)=save_learning(&c,&mut active_learning){
                            eprintln!("Learning save: {e}");println!("ERR learning_save_failed");io::stdout().flush()?;continue;
                        }
                    }
                    // Construct the replacement before committing settings.
                    // Failed allocation/open/save leaves the active engine intact.
                    let replacement=if changed{
                        match fixture.open(nw,nm*MIB,cache_lock.as_ref()){
                            Ok(new)=>Some(new),
                            Err(_)=>{println!("ERR open_failed");io::stdout().flush()?;continue;}
                        }
                    }else{None};
                    if let Some(path)=&settings_path{
                        let proposed=host_settings(nw,nm*MIB);
                        let saved=if settings_exists{
                            Settings::load(path).and_then(|current|{
                                if current!=host_settings(workers,cache){
                                    return Err(io::Error::other("settings changed outside this session"));
                                }
                                if changed{proposed.save(path)}else{Ok(())}
                            })
                        }else{proposed.create(path)};
                        if saved.is_err(){println!("ERR settings_save_failed");io::stdout().flush()?;continue;}
                        settings_exists=true;
                    }
                    if let Some(mut new)=replacement{
                        active_learning=None;layout_counts=None;
                        let paused=c.manually_paused();
                        new.set_runtime_observer(c.take_runtime_observer());
                        c=new;c.set_forge_network_lanes(network_workers);runtime.sync_guard(&mut c);workers=nw;cache=nm*MIB;c.set_workload(false,pressure);c.set_maintenance_paused(paused);archive_profile_applied=false;runtime.release_preview()?;
                        verified_reads=0;rejected_reads=0;last_read_us=0;
                        dataset_stats.fill(DatasetStats::default());
                    }
                    println!("OK settings");
                }else{println!("ERR settings_bounds");}
            }
            ["pressure","on"]=>{pressure=true;c.set_workload(false,true);println!("OK pressure");}
            ["pressure","off"]=>{pressure=false;c.set_workload(false,false);println!("OK pressure");}
            ["clear"]=>{c.clear_ram();println!("OK cleared");}
            ["quit"]=>break,
            _=>println!("ERR unknown_command"),
        }
        io::stdout().flush()?;
    }
    runtime.release_preview_after(||save_learning(&c,&mut active_learning))?;
    Ok(())
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn generated_fixture_geometry_covers_all_packed_bytes(){
        let t=Temp::new();let f=Fixture::create(&t.0);
        let map=f.extent_inventory().unwrap();
        let g=map.totals();
        assert_eq!(g.volumes,24);
        assert_eq!(g.extents,f.frames.iter().map(Vec::len).sum::<usize>());
        assert_eq!(g.length,g.covered_bytes);
        assert_eq!(g.referenced_bytes,g.covered_bytes);
        assert_eq!(g.uncovered_bytes,0);
        assert_eq!(g.overlap_bytes,0);
        assert_eq!(g.gaps,0);
    }
    #[test]
    fn generated_fixture_uses_shared_controller(){
        let t=Temp::new();let f=Fixture::create(&t.0);
        let mut c=f.open(2,8*MIB,None).unwrap();
        f.verify_range(&mut c,0,BLOCK-8,20).unwrap();
        let first=c.stats();
        assert_eq!(first.source_reads,2);
        f.verify_range(&mut c,0,BLOCK-8,20).unwrap();
        assert_eq!(c.stats().source_reads,first.source_reads);
        assert_eq!(c.stats().decoded_ram_hits,2);
        assert_eq!(c.learning_report().unwrap().reads,2);
        assert!(f.verify_range(&mut c,24,0,1).is_err());
        assert!(f.verify_range(&mut c,0,usize::MAX,1).is_err());
        c.clear_ram();
        assert_eq!(c.ram_usage(),(0,0));
        f.verify_range(&mut c,0,BLOCK-8,20).unwrap();
        assert_eq!(c.stats().source_reads,4);
        assert_eq!(c.learning_report().unwrap().reads,4);
    }
}
