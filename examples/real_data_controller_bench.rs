// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only host benchmark of real archive data through ArchiveSession and Controller.
//! Source roots are explicitly authorized; archive/member selection is automatic.
//! Stdout is a public, identifier-free report. Never print paths, hashes or errors.
use monkey_engine_core::{
    bananapipe::{self,Bnp2File,Bnp2Location},
    controller::Controller, offline_archive::{ArchiveSession,PreparedArchive,ArchiveMember,PhysicalMemberLayout},
    settings::Settings, source_catalog::SourceCatalog,
    storage::{CopyEndpoint,CopyMode,FileSource},
};
use sha2::{Digest,Sha256};
use std::{collections::BTreeMap,env,fs,io,net::SocketAddrV4,path::{Path,PathBuf},time::Instant};

thread_local!{
    static REPORT_FILE:std::cell::RefCell<Option<fs::File>>=const{std::cell::RefCell::new(None)};
    static REPORT_FAILED:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};
}
fn emit(args:std::fmt::Arguments<'_>){
    use std::io::Write;
    REPORT_FILE.with(|f|{
        if let Some(file)=f.borrow_mut().as_mut(){
            if writeln!(file,"{args}").is_err(){REPORT_FAILED.with(|x|x.set(true));}
        }else{println!("{args}");}
    });
}
macro_rules! report{($($arg:tt)*)=>{emit(format_args!($($arg)*))};}
#[path="real_data_controller_bench_support/mod.rs"]
mod support;
type Key=[u8;32];
type Result<T>=std::result::Result<T,Box<dyn std::error::Error>>;
const MIB:u64=1024*1024;
const RECORDS:usize=1_000_000;
const INDEX_LIMIT:usize=256;
fn err()->io::Error{io::Error::other("benchmark operation failed")}
fn discover(root:&Path,depth:usize,visited:&mut usize,out:&mut Vec<PathBuf>){
    if depth==0||*visited>=100_000||out.len()>=INDEX_LIMIT{return;}
    let Ok(entries)=fs::read_dir(root)else{return;};
    for e in entries.flatten(){
        *visited+=1;
        if *visited>=100_000||out.len()>=INDEX_LIMIT{break;}
        let Ok(t)=e.file_type()else{continue;};
        let p=e.path();
        if t.is_dir()&&e.file_name()!="Saves"{
            discover(&p,depth-1,visited,out);
        }else if t.is_file()&&p.extension().and_then(|s|s.to_str()).is_some_and(|s|
            s.eq_ignore_ascii_case("index")||s.eq_ignore_ascii_case("manifest")){
            out.push(p);
        }
    }
}
fn indexes(root:&Path)->Vec<PathBuf>{
    let mut out=Vec::new();let mut visited=0;
    discover(root,8,&mut visited,&mut out);out.sort();out
}
fn hash(p:&Path)->Result<Key>{Ok(FileSource::open(p)?.sha256()?)}
fn rel(root:&Path,p:&Path)->Result<String>{
    Ok(p.strip_prefix(root)?.to_str().ok_or_else(err)?.to_owned())
}
fn select(paths:&[PathBuf],cap:u64)->Result<(PathBuf,ArchiveMember,PhysicalMemberLayout)>{
    for p in paths{
        let Ok(mut a)=PreparedArchive::open(p)else{continue;};
        let mut start=0;
        while start<a.summary().files.min(20_000){
            let Ok(page)=a.member_page(start,64)else{break;};
            if page.is_empty(){break;}
            start+=page.len()as u64;
            for m in page{
                if !m.packed||m.length<16*MIB{continue;}
                let Ok(l)=a.physical_member_layout(&m.name,RECORDS)else{continue;};
                // Bound verification cost before opening any whole volume.
                if !l.volumes.is_empty()&&l.volumes.iter().try_fold(0u64,|n,v|n.checked_add(v.bytes))
                    .is_some_and(|n|n<=cap){
                    return Ok((p.clone(),m,l));
                }
            }
        }
    }
    Err(err().into())
}
fn indexed_roots(root:Option<&std::ffi::OsString>)->BTreeMap<Key,PathBuf>{
    let mut result=BTreeMap::new();
    if let Some(root)=root{
        for p in indexes(Path::new(root)){
            if let Ok(key)=hash(&p){result.entry(key).or_insert(p);}
        }
    }
    result
}
fn local_session(p:&Path,m:&ArchiveMember)->Result<ArchiveSession>{
    let mut s=ArchiveSession::open(p)?;
    let e=s.select(m.ordinal,RECORDS)?;
    if e.entry.length!=m.length||!e.entry.packed{return Err(err().into());}
    Ok(s)
}
fn local_endpoints(p:&Path,m:&ArchiveMember)->Result<BTreeMap<u32,CopyEndpoint>>{
    let mut a=PreparedArchive::open(p)?;
    Ok(a.physical_member_layout(&m.name,RECORDS)?.volumes.into_iter()
        .map(|v|(v.id,CopyEndpoint::Local(v.path))).collect())
}
fn network_endpoints(root:&Path,l:&PhysicalMemberLayout,address:SocketAddrV4)->Result<BTreeMap<u32,CopyEndpoint>>{
    let mut result=BTreeMap::new();
    for v in &l.volumes{
        let path=rel(root,&v.path)?;
        result.insert(v.id,CopyEndpoint::BananaPipe(Bnp2Location::new(address,path)?));
    }
    Ok(result)
}
fn extra(maps:&[&BTreeMap<u32,CopyEndpoint>])->BTreeMap<u32,Vec<CopyEndpoint>>{
    let mut out=BTreeMap::<u32,Vec<CopyEndpoint>>::new();
    for map in maps{for (&id,e) in *map{out.entry(id).or_default().push(e.clone());}}
    out
}
fn workloads(length:u64)->Vec<(&'static str,Vec<(u64,usize)>)>{
    let n=length.min(64*MIB);
    let seq=(0..n).step_by(MIB as usize).map(|p|(p,(n-p).min(MIB)as usize)).collect();
    let hot=(0..length.min(8*MIB)).step_by(MIB as usize)
        .map(|p|(p,(length-p).min(MIB)as usize)).collect::<Vec<_>>();
    let mut seed=123456789u64;
    let rnd=(0..128).map(|_|{
        seed=seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed%(length-65536+1),65536)
    }).collect();
    vec![("SEQ",seq),("RANDOM",rnd),("HOT_FIRST",hot.clone()),("HOT_REPEAT",hot)]
}
fn reference(p:&Path,m:&ArchiveMember,loads:&[(&str,Vec<(u64,usize)>)])->Result<Vec<Key>>{
    let mut r=PreparedArchive::open(p)?.open_member(&m.name,None)?;
    let mut out=Vec::new();
    for (_,requests) in loads{
        let mut h=Sha256::new();
        for &(offset,n) in requests{h.update(r.read(offset,n)?);}
        out.push(h.finalize().into());
    }
    Ok(out)
}
// Keep benchmark configuration explicit and identical across measured modes.
#[allow(clippy::too_many_arguments)]
fn run_mode(label:&str,s:&mut ArchiveSession,expected:CopyMode,
    loads:&[(&str,Vec<(u64,usize)>)],reference:&[Key],
    settings:Settings,ram:bool,learning:bool,disk:Option<&Path>,lanes:usize)->Result<bool>{
    if s.prepared_mode()!=Some(expected){report!("{label} SKIP VERIFIED_MODE_UNAVAILABLE");return Ok(false);}
    let persistent=disk.map(|p|support::private_cache(p,settings)).transpose()?;
    let mut c=Controller::new(settings,SourceCatalog::new(1),persistent)?;
    c.set_forge_network_lanes(lanes);
    report!("{label} NETWORK_LANE_LIMIT {lanes}");
    if let Some(root)=disk{
        if s.forge_runtime_enabled(){c.attach_title_cache_directory(&root.join("title-cache"))?;}
        let length=s.selected().ok_or_else(err)?.entry.length;support::assist(s,&mut c,length)?;
    }
    if ram{c.enable_ram_tiers(16*MIB as usize,48*MIB as usize)?;}
    if learning{c.enable_learning(8192,5000)?;}
    let initial=s.selected_copy_statistics();
    let mut disk_hits=0u64;
    let mut peak_ram=(0usize,0usize);
    for (i,(kind,requests)) in loads.iter().enumerate(){
        let mut elapsed=0.0;let mut times=Vec::new();let mut bytes=0u64;
        let mut h=Sha256::new();let before=c.stats();
        for &(offset,n) in requests{
            let t=Instant::now();
            let b=match s.read_selected(&mut c,offset,n,false){
                Ok(bytes)=>bytes,
                Err(e)=>{
                    use monkey_engine_core::controller::Error;
                    let category=match &e{
                        Error::Io(io)=>format!("IO_{:?}",io.kind()),
                        Error::Pool(_)=>"DECODE_OR_WORKER".to_owned(),
                        Error::Budget=>"BUDGET".to_owned(),
                        Error::Integrity=>"INTEGRITY".to_owned(),
                    };
                    report!("{label} {kind} FAIL READ category={category} completed_requests={}",times.len());
                    let stats=c.stats();
                    report!("{label} FAILURE_COUNTERS source_reads={} source_bytes={} source_digest_checks={} forge_source_reads={}",
                        stats.source_reads,stats.source_bytes,stats.source_digest_checks,stats.forge_source_reads);
                    return Err(e.into());
                }
            };
            let seconds=t.elapsed().as_secs_f64().max(1e-9);
            elapsed+=seconds;times.push(seconds*1000.0);
            if b.len()!=n{report!("{label} {kind} FAIL READ_LENGTH");return Err(err().into());}
            bytes+=n as u64;h.update(&b);
            let usage=c.ram_usage();peak_ram.0=peak_ram.0.max(usage.0);peak_ram.1=peak_ram.1.max(usage.1);
        }
        let digest:Key=h.finalize().into();
        if digest!=reference[i]{report!("{label} {kind} FAIL REFERENCE_MISMATCH");return Err(err().into());}
        times.sort_by(f64::total_cmp);
        let percentile=|p:f64|times[((times.len()as f64*p).ceil()as usize).saturating_sub(1)];
        let after=c.stats();
        let digest_checks=after.source_digest_checks.saturating_sub(before.source_digest_checks);
        let forge_reads=after.forge_source_reads.saturating_sub(before.forge_source_reads);
        let forge_ssd=after.forge_ssd_hits.saturating_sub(before.forge_ssd_hits);
        if s.forge_runtime_enabled()&&digest_checks!=0{report!("{label} {kind} FAIL HASH_POLICY");return Err(err().into());}
        report!("{label} {kind} HASH_POLICY source_sha256_checks={digest_checks} forge_source_reads={forge_reads} forge_ssd_hits={forge_ssd}");
        report!("{label} {kind} REQUEST_PARTICIPATION requests={} dual={} combined={} triple={} network_lanes_peak={} parallel_network_batches={}",
            after.forge_requests-before.forge_requests,after.forge_dual_requests-before.forge_dual_requests,
            after.forge_multi_source_requests-before.forge_multi_source_requests,after.forge_three_source_requests-before.forge_three_source_requests,
            after.forge_network_lanes_peak,after.forge_parallel_network_batches-before.forge_parallel_network_batches);
        disk_hits+=after.disk_hits.saturating_sub(before.disk_hits);
        report!("{label} {kind} PASS decoded_bytes={bytes} seconds={elapsed:.6} MB/s={:.2} IOPS={:.2} p50_ms={:.3} p95_ms={:.3} p99_ms={:.3} source_bytes={} packed_ram_hits={} decoded_ram_hits={} disk_hits={} active_workers={}",
            bytes as f64/1e6/elapsed,requests.len()as f64/elapsed,percentile(0.50),percentile(0.95),percentile(0.99),
            after.source_bytes.saturating_sub(before.source_bytes),
            after.packed_ram_hits.saturating_sub(before.packed_ram_hits),
            after.decoded_ram_hits.saturating_sub(before.decoded_ram_hits),after.disk_hits.saturating_sub(before.disk_hits),c.active_workers());
    }
    report!("{label} RAM_PEAK packed_bytes={} decoded_bytes={}",peak_ram.0,peak_ram.1);
    if let Some(l)=c.learning_report(){report!("{label} LEARNING tracked={} reads={} slow_reads={} wait_us={} dropped={}",l.tracked_entries,l.reads,l.slow_reads,l.total_wait_us,l.dropped_observations);}
    if disk.is_some()&&disk_hits==0{return Err(err().into());}
    let final_stats=s.selected_copy_statistics();
    let mut per_side=BTreeMap::<usize,(u64,u64)>::new();
    for (v,i,_,_,stats) in final_stats{
        let prev=initial.iter().find(|x|x.0==v&&x.1==i).map(|x|x.4.verified_bytes).unwrap_or(0);
        let row=per_side.entry(i).or_default();
        row.0+=stats.verified_bytes.saturating_sub(prev);row.1+=stats.failed_ranges;
    }
    let used=per_side.values().filter(|x|x.0>0).count();
    for (i,(bytes,errors)) in per_side{report!("{label} SOURCE_{} verified_bytes={bytes} failed_ranges_total={errors}",i+1);}
    let min=match expected{CopyMode::Single=>1,CopyMode::Dual=>2,CopyMode::MultiSource=>3,CopyMode::Unavailable=>0};
    if used<min{report!("{label} SKIP INSUFFICIENT_SOURCE_PARTICIPATION");return Ok(false);}
    report!("{label} PASS mode={expected:?} participating_sources={used}");
    Ok(true)
}
/// Direct server catalogue, optionally matched to an explicitly authorized
/// local replica. No SMB discovery or mounted network reference is required.
fn run_direct(args:&[std::ffi::OsString],native:bool,cap_gib:u64)->Result<bool>{
    if !(2..=3).contains(&args.len()){return Err(err().into());}
    let addr:SocketAddrV4=args[0].to_str().ok_or_else(err)?.parse()?;
    let stage=PathBuf::from(&args[1]);
    if !stage.is_dir()||fs::read_dir(&stage)?.next().is_some(){return Err(err().into());}
    let stage=stage.canonicalize()?;
    if let Some(root)=args.get(2){
        let root=fs::canonicalize(root)?;
        if stage.starts_with(&root){return Err(err().into());}
    }
    let local=indexed_roots(args.get(2));
    let cap=cap_gib.clamp(1,128)*1024*MIB;
    let scope=env::var("MONKEY_BNP2_SOURCE").unwrap_or_default();
    let depth=env::var("MONKEY_BNP2_DEPTH").ok().and_then(|v|v.parse().ok()).unwrap_or(5);
    let candidates=bananapipe::forge_catalogue(addr,&scope,depth)?;
    report!("DISCOVERY BNP2_SERVER_CATALOGUE");
    report!("ARCHIVE_CANDIDATES={}",candidates.len());
    report!("VERIFICATION_BUDGET_BYTES={cap}");
    let mut fallback=None;
    let mut matched=None;
    for candidate in candidates.iter().take(INDEX_LIMIT){
        let Ok(mut session)=ArchiveSession::open_network_candidate(addr,candidate,&stage)else{continue;};
        let index_key=hash(&session.network_index().ok_or_else(err)?.path)?;
        if fallback.is_some()&&!local.contains_key(&index_key){continue;}
        let mut member=None;
        let mut start=0;
        while start<session.summary().files.min(20_000){
            let Ok(page)=session.page(start,64)else{break;};
            if page.is_empty(){break;}
            start+=page.len()as u64;
            for m in page{
                if !m.packed||m.length<16*MIB{continue;}
                let Ok(selected)=session.select(m.ordinal,RECORDS)else{continue;};
                if selected.layout.as_ref().is_some_and(|l|!l.volumes.is_empty()&&
                    l.volumes.iter().try_fold(0u64,|n,v|n.checked_add(v.bytes)).is_some_and(|n|n<=cap)){
                    member=Some(m);break;
                }
            }
            if member.is_some(){break;}
        }
        let Some(member)=member else{continue;};
        if let Some(path)=local.get(&index_key){
            matched=Some((session,member,Some(path.clone())));break;
        }
        if fallback.is_none(){fallback=Some((session,member,None));}
    }
    let Some((mut session,member,local_index))=matched.or(fallback)else{
        report!("ALL_MODES SKIP NO_SUPPORTED_MEMBER_WITHIN_BUDGET");return Ok(false);
    };
    let settings=Settings{max_jobs:128,..Settings::default()};
    let loads=workloads(member.length);
    let t=Instant::now();
    session.prepare_disk_catalogue(&stage,250_000,4_000_000)?;
    session.select(member.ordinal,RECORDS)?;
    report!("BNP2 MAP_PREPARATION seconds={:.3}",t.elapsed().as_secs_f64());
    let network=session.selected_source_endpoints()?;
    let t=Instant::now();
    let mut digests=BTreeMap::new();
    let refs=if let Some(index)=local_index.as_ref(){
        let mut archive=PreparedArchive::open(index)?;
        let layout=archive.physical_member_layout(&member.name,RECORDS)?;
        for v in &layout.volumes{digests.insert(v.id,hash(&v.path)?);}
        session.initialize_selected(&digests,&BTreeMap::new(),settings,RECORDS)?;
        report!("REFERENCE_SCOPE INDEPENDENT_LOCAL_COPY");
        reference(index,&member,&loads)?
    }else{
        session.initialize_selected_local_baseline(settings,RECORDS)?;
        let mut c=Controller::new(settings,SourceCatalog::new(1),None)?;
        let mut refs=Vec::new();
        for (_,requests) in &loads{
            let mut h=Sha256::new();
            for &(offset,n) in requests{h.update(session.read_selected(&mut c,offset,n,false)?);}
            refs.push(h.finalize().into());
        }
        report!("REFERENCE_SCOPE SAME_SERVER_CHECKED_BASELINE_NOT_INDEPENDENT");
        refs
    };
    report!("REFERENCE_AND_ADMISSION PASS seconds={:.3}",t.elapsed().as_secs_f64());
    let mut good=run_mode("BNP2_SINGLE",&mut session,CopyMode::Single,&loads,&refs,settings,false,false,None,1)?;
    session.enable_forge_runtime()?;
    for (label,lanes) in [("FORGE_BNP2_SINGLE",1),("FORGE_BNP2_SINGLE_NET2",2),("FORGE_BNP2_SINGLE_NET4",4)]{
        good&=run_mode(label,&mut session,CopyMode::Single,&loads,&refs,settings,false,false,None,lanes)?;
    }
    if let Some(index)=local_index{
        let mut local=local_session(&index,&member)?;
        local.prepare_disk_catalogue(&stage,250_000,4_000_000)?;
        local.select(member.ordinal,RECORDS)?;
        local.initialize_selected(&digests,&BTreeMap::new(),settings,RECORDS)?;
        local.enable_forge_runtime()?;
        good&=run_mode("FORGE_LOCAL_SINGLE",&mut local,CopyMode::Single,&loads,&refs,settings,false,false,None,1)?;
        local.initialize_selected(&digests,&extra(&[&network]),settings,RECORDS)?;
        for (label,lanes) in [("FORGE_LOCAL_LAN_DUAL",1),("FORGE_LOCAL_LAN_DUAL_NET2",2),("FORGE_LOCAL_LAN_DUAL_NET4",4)]{
            good&=run_mode(label,&mut local,CopyMode::Dual,&loads,&refs,settings,false,false,None,lanes)?;
        }
    }else{report!("LOCAL_LAN_DUAL SKIP NO_MATCHING_LOCAL_INDEX");}
    report!("EXECUTION_SCOPE {}",if native{"NATIVE_TARGET"}else{"HOST"});
    Ok(good)
}
fn run(args:Vec<std::ffi::OsString>,native:bool,ssd:Option<PathBuf>,cap_gib:u64)->Result<bool>{
    if args.first().is_some_and(|x|x=="--bnp2"){return run_direct(&args[1..],native,cap_gib);}
    if args.len()<3||args.len()>5{return Err(err().into());}
    let smb=PathBuf::from(&args[0]);
    let addr:SocketAddrV4=args[1].to_str().ok_or_else(err)?.parse()?;
    let stage=PathBuf::from(&args[2]);
    // The operator must supply an empty private scratch directory on host storage.
    if !stage.is_dir()||fs::read_dir(&stage)?.next().is_some(){return Err(err().into());}
    let cap=cap_gib.clamp(1,128)*1024*MIB;
    let reference_root=fs::canonicalize(&smb)?;
    let stage_root=fs::canonicalize(&stage)?;
    if stage_root.starts_with(&reference_root)||args[3..].iter().any(|r|fs::canonicalize(r).is_ok_and(|p|stage_root.starts_with(p))){return Err(err().into());}
    let ssd=ssd.filter(|p|p.is_dir()).and_then(|p|fs::canonicalize(p).ok()).filter(|p|!p.starts_with(&reference_root)&&!args[3..].iter().any(|r|fs::canonicalize(r).is_ok_and(|q|p.starts_with(q))));
    let mut candidates=indexes(&smb);
    let local_a=indexed_roots(args.get(3));
    let local_b=indexed_roots(args.get(4));
    // Prefer a matching index on both authorized independent local roots,
    // then one local root, then an SMB-only workload. Volume identity is
    // separately verified by the engine before any mode can pass.
    let mut scores=BTreeMap::new();
    for p in &candidates{
        let score=hash(p).ok().map_or(0,|h|{
            if local_a.contains_key(&h){1+usize::from(local_b.contains_key(&h))}else{0}
        });
        scores.insert(p.clone(),score);
    }
    candidates.sort_by_key(|p|std::cmp::Reverse(scores[p]));
    report!("ARCHIVE_CANDIDATES={}",candidates.len());
    report!("MATCHING_LOCAL_INDEX_CANDIDATES={}",scores.values().filter(|&&n|n>0).count());
    report!("VERIFICATION_BUDGET_BYTES={cap}");
    let Ok((index,member,layout))=select(&candidates,cap)else{
        report!("ALL_MODES SKIP NO_SUPPORTED_MEMBER_WITHIN_BUDGET");return Ok(false);
    };
    let t=Instant::now();
    let index_key=hash(&index)?;
    let mut digests=BTreeMap::new();
    for v in &layout.volumes{digests.insert(v.id,hash(&v.path)?);}
    let loads=workloads(member.length);
    let refs=reference(&index,&member,&loads)?;
    report!("REFERENCE PASS seconds={:.3}",t.elapsed().as_secs_f64());
    report!("FORMAT {:?}",PreparedArchive::open(&index)?.summary().format);
    let defaults=Settings{max_jobs:128,..Settings::default()};
    let good=std::cell::Cell::new(true);
    let measure=|label:&str,mut s:ArchiveSession,expected:CopyMode,
        extras:BTreeMap<u32,Vec<CopyEndpoint>>,settings:Settings,ram:bool,learning:bool,disk:Option<&Path>|{
        let forge=s.summary().format==monkey_engine_core::offline_archive::Format::Zstd;
        if forge{
            let t=Instant::now();
            let ready=s.prepare_disk_catalogue(&stage,250_000,4_000_000)
                .and_then(|_|s.select(member.ordinal,RECORDS).map(|_|()));
            report!("{label} MAP_PREPARATION seconds={:.3}",t.elapsed().as_secs_f64());
            if ready.is_err(){report!("{label} FAIL MAP_PREPARATION");good.set(false);return;}
        }
        let t=Instant::now();
        let prep=s.initialize_selected(&digests,&extras,settings,RECORDS);
        report!("{label} PREPARATION seconds={:.3}",t.elapsed().as_secs_f64());
        if prep.is_err(){report!("{label} FAIL PREPARATION");good.set(false);return;}
        if !forge||disk.is_none(){
            match run_mode(label,&mut s,expected,&loads,&refs,settings,ram,learning,disk,1){
                Ok(_)=>{},Err(_)=>{report!("{label} FAIL READ_OR_INTEGRITY");good.set(false);}
            }
        }
        if forge{
            let name=format!("FORGE_{label}");
            if s.enable_forge_runtime().is_err(){
                report!("{name} FAIL ADMISSION");good.set(false);return;
            }
            report!("{name} MAP_REUSE SAME_ADMITTED_SESSION");
            match run_mode(&name,&mut s,expected,&loads,&refs,settings,ram,learning,disk,1){
                Ok(_)=>{},Err(_)=>{report!("{name} FAIL READ_OR_INTEGRITY");good.set(false);}
            }
            // Same map, same admitted sources, same codec settings and workload.
            // Compare transport concurrency independently of codec worker count.
            if disk.is_none()&&(label=="BNP2_SINGLE"||label=="LOCAL_LAN_DUAL"){
                for lanes in [2,4]{
                    let pooled=format!("{name}_NET{lanes}");
                    report!("{pooled} MAP_REUSE SAME_ADMITTED_SESSION");
                    match run_mode(&pooled,&mut s,expected,&loads,&refs,settings,ram,learning,None,lanes){
                        Ok(_)=>{},Err(_)=>{report!("{pooled} FAIL READ_OR_INTEGRITY");good.set(false);}
                    }
                }
            }
        }
    };
    if native{report!("SMB_SINGLE SKIP NO_NATIVE_SMB_MOUNT");}
    else{measure("SMB_SINGLE",local_session(&index,&member)?,CopyMode::Single,BTreeMap::new(),defaults,false,false,None);}
    if support::codec_and_prefetch(&layout,defaults).is_err(){report!("CODEC_OR_READ_AHEAD FAIL");good.set(false);}
    if support::recovery(&layout,defaults,&stage.join("recovery")).is_err(){report!("RECOVERY FAIL");good.set(false);}
    let network=(||->Result<_>{
        // Catalogue reachability is checked; the candidate path is obtained from the
        // read-only SMB view of the same server, not from unvalidated JSON strings.
        bananapipe::catalogue(addr)?;
        let p=rel(&smb,&index)?;
        let mut remote=Bnp2File::open(&Bnp2Location::new(addr,p.clone())?)?;
        if remote.sha256()?!=index_key{return Err(err().into());}
        Ok((p,network_endpoints(&smb,&layout,addr)?))
    })();
    let mut net_map=None;
    match network{
        Ok((path,map))=>{
            match ArchiveSession::open_network(addr,&path,&stage){
                Ok(mut s)=>{
                    if s.select(member.ordinal,RECORDS).is_ok(){
                        measure("BNP2_SINGLE",s,CopyMode::Single,BTreeMap::new(),defaults,false,false,None);
                        for (label,workers,ram,learning) in [
                            ("BNP2_W1",1,false,false),("BNP2_W2",2,false,false),
                            ("BNP2_W4",4,false,false),("BNP2_RAM",2,true,false),
                            ("BNP2_RAM_LEARNING",2,true,true)]{
                            let cfg=if ram{defaults}else{Settings{initial_workers:workers,max_workers:workers,..defaults}};
                            match ArchiveSession::open_network(addr,&path,&stage){
                                Ok(mut trial)=>{
                                    if trial.select(member.ordinal,RECORDS).is_ok(){
                                        measure(label,trial,CopyMode::Single,BTreeMap::new(),cfg,ram,learning,None);
                                    }else{report!("{label} FAIL SELECTION");good.set(false);}
                                },
                                _=>{report!("{label} FAIL OPEN_OR_SELECTION");good.set(false);}
                            }
                        }
                        if let Some(ssd)=ssd.as_ref(){
                            let cache=ssd.join("monkey-bench-lan-assist");
                            match ArchiveSession::open_network(addr,&path,&stage){
                                Ok(mut trial)=>{
                                    if trial.select(member.ordinal,RECORDS).is_ok(){
                                        let cfg=Settings{local_writes_allowed:true,..defaults};
                                        measure("BNP2_SSD_ASSIST",trial,CopyMode::Single,BTreeMap::new(),cfg,false,false,Some(&cache));
                                    }else{report!("BNP2_SSD_ASSIST FAIL SELECTION");good.set(false);}
                                },
                                _=>{report!("BNP2_SSD_ASSIST FAIL OPEN_OR_SELECTION");good.set(false);}
                            }
                        }else{report!("BNP2_SSD_ASSIST SKIP NO_AUTHORIZED_SSD_SCRATCH");}
                        if support::network_prefetch(&layout,defaults,&map).is_err(){
                            report!("BNP2_READ_AHEAD FAIL");good.set(false);
                        }
                        net_map=Some(map);
                    }else{report!("BNP2_SINGLE FAIL SELECTION");good.set(false);}
                },
                Err(_)=>{report!("BNP2_SINGLE FAIL OPEN");good.set(false);},
            }
        },
        Err(_)=>{report!("BNP2_SINGLE FAIL CATALOGUE_OR_INDEX");good.set(false);},
    }
    let first=if native{Some(&index)}else{local_a.get(&index_key)};
    let second=if native{local_a.get(&index_key).or_else(||local_b.get(&index_key))}else{local_b.get(&index_key)};
    if let Some(q)=second{
        if fs::canonicalize(q)?!=fs::canonicalize(&index)?&&first.is_none_or(|p|fs::canonicalize(p).ok()!=fs::canonicalize(q).ok()){
            measure("LOCAL_SECOND_SINGLE",local_session(q,&member)?,CopyMode::Single,BTreeMap::new(),defaults,false,false,None);
        }else{report!("LOCAL_SECOND_SINGLE SKIP DUPLICATE_ROOT");}
    }else{report!("LOCAL_SECOND_SINGLE SKIP NO_MATCHING_LOCAL_INDEX");}
    if let Some(p)=first{
        let independent=native||fs::canonicalize(p)?!=fs::canonicalize(&index)?;
        if independent{
            for workers in [1,2,4]{
                let cfg=Settings{initial_workers:workers,max_workers:workers,..defaults};
                measure(match workers{1=>"LOCAL_W1",2=>"LOCAL_W2",_=>"LOCAL_W4"},
                    local_session(p,&member)?,CopyMode::Single,BTreeMap::new(),cfg,false,false,None);
            }
            measure("LOCAL_RAM",local_session(p,&member)?,CopyMode::Single,BTreeMap::new(),defaults,true,false,None);
            measure("LOCAL_RAM_LEARNING",local_session(p,&member)?,CopyMode::Single,BTreeMap::new(),defaults,true,true,None);
            if let Some(net)=net_map.as_ref(){
                measure("LOCAL_LAN_DUAL",local_session(p,&member)?,CopyMode::Dual,extra(&[net]),defaults,false,false,None);
                if let Some(ssd)=ssd.as_ref(){
                    let cache=ssd.join("monkey-bench-assist");
                    let cfg=Settings{local_writes_allowed:true,..defaults};
                    measure("DUAL_SSD_ASSIST",local_session(p,&member)?,CopyMode::Dual,extra(&[net]),cfg,false,false,Some(&cache));
                }else{report!("DUAL_SSD_ASSIST SKIP NO_AUTHORIZED_SSD_SCRATCH");}
                if let Some(q)=second{
                    if fs::canonicalize(q)?!=fs::canonicalize(p)?&&fs::canonicalize(q)?!=fs::canonicalize(&index)?{
                        let other=local_endpoints(q,&member)?;
                        measure("MULTISOURCE",local_session(p,&member)?,CopyMode::MultiSource,extra(&[net,&other]),defaults,false,false,None);
                    }else{report!("MULTISOURCE SKIP DUPLICATE_ROOT");}
                }else{report!("MULTISOURCE SKIP NO_SECOND_MATCHING_LOCAL_COPY");}
            }else{report!("DUAL_MULTISOURCE SKIP NETWORK_UNAVAILABLE");report!("DUAL_SSD_ASSIST SKIP NETWORK_UNAVAILABLE");}
        }else{report!("LOCAL_DUAL_MULTISOURCE SKIP DUPLICATE_ROOT");report!("DUAL_SSD_ASSIST SKIP DUPLICATE_ROOT");}
    }else{report!("LOCAL_DUAL_MULTISOURCE SKIP NO_MATCHING_LOCAL_INDEX");report!("DUAL_SSD_ASSIST SKIP NO_MATCHING_LOCAL_INDEX");}
    report!("EXECUTION_SCOPE {}",if native{"NATIVE_TARGET"}else{"HOST"});
    Ok(good.get())
}
fn main(){
    report!("MONKEY ENGINE V10 REAL DATA CONTROLLER HOST REPORT");
    report!("OS_AND_SERVER_CACHE_STATE UNCONTROLLED");
    report!("REFERENCE_CHECK SAMPLED_DECODED_BYTES_AND_FULL_SELECTED_VOLUME_DIGESTS");
    let args=env::args_os().skip(1).collect();
    let ssd=env::var_os("MONKEY_SSD_SCRATCH").map(PathBuf::from);
    let cap=env::var("MONKEY_VERIFY_GIB").ok().and_then(|s|s.parse().ok()).unwrap_or(8);
    match run(args,false,ssd,cap){
        Ok(true)=>report!("RUN COMPLETE"),
        Ok(false)=>{report!("RUN INCOMPLETE");std::process::exit(2);}
        Err(_)=>{report!("RUN FAIL");std::process::exit(1);}
    }
}


/// Opt-in native diagnostic. The configuration is private, never emitted.
/// Each line: local reference root, trusted BNP2 address, empty scratch root,
/// optional independent local root, optional SSD scratch root, optional GiB budget.
/// Use "-" for absent optional values. No source paths are written.
#[cfg(target_os="freebsd")]
pub fn native_run()->i32{
    use std::os::unix::fs::OpenOptionsExt;
    let config=Path::new("/data/monkey-real-bench.conf");
    let result=(||->Result<bool>{
        let meta=fs::symlink_metadata(config)?;
        if !meta.file_type().is_file()||meta.len()>8192{return Err(err().into());}
        let input=fs::read_to_string(config)?;
        let lines:Vec<_>=input.lines().collect();
        if !(3..=6).contains(&lines.len()){return Err(err().into());}
        let mut args:Vec<std::ffi::OsString>=lines[..3].iter().map(|x|(*x).into()).collect();
        if let Some(p)=lines.get(3).filter(|p|**p!="-"){args.push((*p).into());}
        let ssd=lines.get(4).filter(|p|**p!="-").map(|p|PathBuf::from(*p));
        let cap=lines.get(5).and_then(|x|x.parse().ok()).unwrap_or(8);
        let mut file=None;
        for i in 0..64{
            let path=format!("/data/monkey-real-bench-{}-{i}.log",std::process::id());
            match fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path){
                Ok(f)=>{file=Some(f);break;}
                Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>continue,
                Err(e)=>return Err(e.into()),
            }
        }
        REPORT_FILE.with(|f|*f.borrow_mut()=file);
        if REPORT_FILE.with(|f|f.borrow().is_none()){return Err(err().into());}
        report!("MONKEY ENGINE V10 REAL DATA CONTROLLER NATIVE REPORT");
        report!("OS_AND_SERVER_CACHE_STATE UNCONTROLLED");
        report!("REFERENCE_CHECK SAMPLED_DECODED_BYTES_AND_FULL_SELECTED_VOLUME_DIGESTS");
        let result=run(args,true,ssd,cap);
        report!("{}",match &result{Ok(true)=>"RUN COMPLETE",Ok(false)=>"RUN INCOMPLETE",Err(_)=>"RUN FAIL"});
        result
    })();
    let write_failed=REPORT_FAILED.with(|x|x.get());
    REPORT_FILE.with(|f|{f.borrow_mut().take();});
    match result{Ok(true) if !write_failed=>0,Ok(false) if !write_failed=>2,_=>1}
}
