// SPDX-License-Identifier: GPL-3.0-or-later
//! Supplementary real-data measurements. All scratch files belong to this run.
//! No changes to the archive, server, mounts, or external runtime.
use super::{emit,err,Key,Result,MIB};
use monkey_engine_core::{
    budget_ledger::BudgetLedger,controller::{Controller,Request},
    decoder::{Codec,Decoder,Limits},disk_cache::{self,DiskCache},
    layered_cache::LayeredCache,offline_archive::{ArchiveSession,PhysicalMemberLayout},
    settings::Settings,source_catalog::{SourceCatalog,SourceKind},
    storage::{CopyEndpoint,CopyMode,CopyRefresh,FileCopySet,FileSource,ReadSource},
};
use sha2::{Digest,Sha256};
use std::{fs,io,path::{Path,PathBuf},time::{Duration,Instant}};

pub(super) fn private_cache(root:&Path,settings:Settings)->Result<(LayeredCache,BudgetLedger)>{
    fs::create_dir(root)?;
    let disk=DiskCache::open(&root.join("blocks"),settings.disk_bytes,
        settings.max_block_bytes,settings.write_budget)?;
    let ledger=BudgetLedger::create(&root.join("ledger"),settings.write_budget)?;
    Ok((LayeredCache::new(disk,0,0),ledger))
}
pub(super) fn assist(s:&mut ArchiveSession,c:&mut Controller<'_>,length:u64)->Result<()>{
    let t=Instant::now();
    let mut counts=(0usize,0usize,0usize);
    for offset in (0..length.min(8*MIB)).step_by(MIB as usize){
        let n=(length-offset).min(MIB)as usize;
        let (w,e,d)=s.assist_selected(c,offset,n)?;
        counts.0+=w;counts.1+=e;counts.2+=d;
    }
    report!("ASSIST_FILL seconds={:.3} written={} existing={} denied={}",t.elapsed().as_secs_f64(),counts.0,counts.1,counts.2);
    if counts.0==0||counts.2!=0{return Err(err().into());}
    c.clear_ram();
    Ok(())
}
struct Sample{
    path:PathBuf,
    requests:Vec<Request>,
    packed:Vec<Vec<u8>>,
    digest:Key,
}
fn sample(l:&PhysicalMemberLayout,settings:Settings)->Result<Sample>{
    // One physical volume, in logical block order; up to 16 MiB decoded.
    let id=l.blocks.first().ok_or_else(err)?.volume;
    let v=l.volumes.iter().find(|v|v.id==id).ok_or_else(err)?;
    let mut f=FileSource::open(&v.path)?;
    let mut d=Decoder::new(Limits{max_input:settings.max_block_bytes,max_output:settings.max_block_bytes})?;
    let mut requests=Vec::new();let mut packed=Vec::new();
    let mut h=Sha256::new();let mut bytes=0u64;let mut stored=0usize;
    for b in l.blocks.iter().filter(|b|b.volume==id){
        let b=b.block;
        if b.packed_len==0||b.decoded_len==0||b.packed_len>settings.max_block_bytes||
            b.decoded_len>settings.max_block_bytes{continue;}
        if bytes+b.decoded_len as u64>16*MIB||stored+b.packed_len>16*MIB as usize||requests.len()>=1024{break;}
        let mut p=vec![0;b.packed_len];f.read_exact_at(b.offset,&mut p)?;
        let decoded=d.decode_owned(b.codec,&p,b.decoded_len)?;
        h.update(&decoded);
        requests.push(Request{offset:b.offset,packed_len:b.packed_len,decoded_len:b.decoded_len,
            codec:b.codec,packed_sha256:disk_cache::key(&p),decoded_sha256:disk_cache::key(&decoded)});
        bytes+=decoded.len()as u64;stored+=p.len();packed.push(p);
    }
    if requests.is_empty(){return Err(err().into());}
    Ok(Sample{path:v.path.clone(),requests,packed,digest:h.finalize().into()})
}
pub(super) fn codec_and_prefetch(l:&PhysicalMemberLayout,settings:Settings)->Result<()>{
    let s=sample(l,settings)?;
    let bytes=s.requests.iter().map(|r|r.decoded_len as u64).sum::<u64>();
    let mut d=Decoder::new(Limits{max_input:settings.max_block_bytes,max_output:settings.max_block_bytes})?;
    for codec in [Codec::Raw,Codec::Zstd,Codec::Lz4Block,Codec::Lz4Frame]{
        let selected:Vec<_>=s.requests.iter().zip(&s.packed).filter(|(r,_)|r.codec==codec).collect();
        if selected.is_empty(){report!("CODEC {codec:?} SKIP NO_REAL_BLOCK_IN_SAMPLE");continue;}
        let mut secs=0.0;let mut n=0u64;
        for _ in 0..4{
            for (r,p) in &selected{
                let mut out=vec![0;r.decoded_len];
                let t=Instant::now();d.decode_into(codec,p,&mut out)?;
                secs+=t.elapsed().as_secs_f64().max(1e-9);
                if disk_cache::key(&out)!=r.decoded_sha256{return Err(err().into());}
                n+=r.decoded_len as u64;
            }
        }
        report!("CODEC {codec:?} PASS decoded_bytes={n} MB/s={:.2}",n as f64/1e6/secs);
    }
    for ahead in [false,true]{
        let mut sources=SourceCatalog::new(1);
        sources.register("reference".into(),SourceKind::Local,FileSource::open(&s.path)?)?;
        let mut c=Controller::new(settings,sources,None)?;
        let mut h=Sha256::new();let mut delivered=0u64;
        let mut deliver=|b:std::sync::Arc<Vec<u8>>|->io::Result<()>{
            h.update(b.as_slice());delivered+=b.len()as u64;Ok(())
        };
        let mut source=FileSource::open(&s.path)?;
        let t=Instant::now();
        if ahead{c.read_host_stream(&mut source,&s.requests,16,false,&mut deliver)?;}
        else{c.read_cached_stream("reference",&s.requests,16,false,&mut deliver)?;}
        let seconds=t.elapsed().as_secs_f64().max(1e-9);
        let digest:Key=h.finalize().into();
        if digest!=s.digest||delivered!=bytes{return Err(err().into());}
        report!("READ_AHEAD {} PASS decoded_bytes={bytes} seconds={seconds:.6} MB/s={:.2}",
            if ahead{"ON"}else{"OFF"},bytes as f64/1e6/seconds);
    }
    Ok(())
}
pub(super) fn recovery(l:&PhysicalMemberLayout,settings:Settings,root:&Path)->Result<bool>{
    let s=sample(l,settings)?;
    // Replay the real packed sample in two isolated scratch replicas; never
    // disconnect production services or change the original source.
    let mut bytes=Vec::new();let mut requests=Vec::new();
    for (r,p) in s.requests.iter().zip(&s.packed){
        let mut r=r.clone();r.offset=bytes.len()as u64;
        bytes.extend_from_slice(p);requests.push(r);
    }
    if requests.len()<2{report!("RECOVERY SKIP INSUFFICIENT_REAL_BLOCKS");return Ok(false);}
    fs::create_dir(root)?;
    let a=root.join("replica-a");let b=root.join("replica-b");
    fs::write(&a,&bytes)?;fs::write(&b,&bytes)?;
    let (mut copies,_)=FileCopySet::prepare_mixed_verified(
        &[CopyEndpoint::Local(a.clone()),CopyEndpoint::Local(b.clone())],
        bytes.len()as u64,disk_cache::key(&bytes))?;
    if copies.mode()!=CopyMode::Dual{return Err(err().into());}
    let mut c=Controller::new(settings,SourceCatalog::new(1),None)?;
    let check=|c:&mut Controller<'_>,copies:&mut FileCopySet|->Result<()>{
        let mut h=Sha256::new();
        // Window conservatively to satisfy the same Controller limits.
        for batch in requests.chunks(4){
            for data in c.read_file_copies(copies,batch,false)?{h.update(data.as_slice());}
        }
        let digest:Key=h.finalize().into();
        if digest!=s.digest{return Err(err().into());}Ok(())
    };
    check(&mut c,&mut copies)?;
    fs::OpenOptions::new().write(true).open(&a)?.set_len(0)?;
    let start=Instant::now();
    check(&mut c,&mut copies)?;
    let failed=copies.statistics().iter().map(|x|x.failed_ranges).sum::<u64>();
    if failed==0{report!("RECOVERY SKIP FAULT_NOT_OBSERVED");return Ok(false);}
    if copies.mode()!=CopyMode::Single{
        report!("RECOVERY SKIP SOURCE_NOT_MARKED_UNAVAILABLE");return Ok(false);
    }
    report!("RECOVERY FAILOVER PASS milliseconds={:.3} failed_ranges={failed}",start.elapsed().as_secs_f64()*1000.0);
    fs::write(&a,&bytes)?;
    let start=Instant::now();
    while start.elapsed()<Duration::from_secs(30){
        match copies.refresh_step(){
            CopyRefresh::Reopened|CopyRefresh::Added=>break,
            CopyRefresh::Checking{..}=>{},
            CopyRefresh::Waiting|CopyRefresh::RetryLater(_)=>std::thread::sleep(Duration::from_millis(20)),
            CopyRefresh::Rejected(_)|CopyRefresh::Idle=>break,
        }
    }
    if copies.mode()!=CopyMode::Dual{return Err(err().into());}
    check(&mut c,&mut copies)?;
    report!("RECOVERY REJOIN PASS milliseconds={:.3} scope=private_real_data_replicas",start.elapsed().as_secs_f64()*1000.0);
    Ok(true)
}


/// Compare the real BNP2 adapter's synchronous Controller stream against its
/// producer-prefetched stream, on the same verified block requests.
pub(super) fn network_prefetch(l:&PhysicalMemberLayout,settings:Settings,
    map:&std::collections::BTreeMap<u32,CopyEndpoint>)->Result<()>{
    use monkey_engine_core::bananapipe::Bnp2File;
    let s=sample(l,settings)?;
    let id=l.blocks.first().ok_or_else(err)?.volume;
    let CopyEndpoint::BananaPipe(loc)=map.get(&id).ok_or_else(err)?else{return Err(err().into());};
    let bytes=s.requests.iter().map(|r|r.decoded_len as u64).sum::<u64>();
    for ahead in [false,true]{
        let mut sources=SourceCatalog::new(1);
        sources.register("remote".into(),SourceKind::External,Bnp2File::open(loc)?)?;
        let mut c=Controller::new(settings,sources,None)?;
        let mut source=Bnp2File::open(loc)?;
        let mut h=Sha256::new();let mut delivered=0u64;
        let mut deliver=|b:std::sync::Arc<Vec<u8>>|->io::Result<()>{
            h.update(b.as_slice());delivered+=b.len()as u64;Ok(())
        };
        let t=Instant::now();
        if ahead{c.read_host_stream(&mut source,&s.requests,16,false,&mut deliver)?;}
        else{c.read_cached_stream("remote",&s.requests,16,false,&mut deliver)?;}
        let seconds=t.elapsed().as_secs_f64().max(1e-9);
        let digest:Key=h.finalize().into();
        if digest!=s.digest||delivered!=bytes{return Err(err().into());}
        report!("BNP2_READ_AHEAD {} PASS decoded_bytes={bytes} seconds={seconds:.6} MB/s={:.2}",
            if ahead{"ON"}else{"OFF"},bytes as f64/1e6/seconds);
    }
    Ok(())
}
