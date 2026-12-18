// SPDX-License-Identifier: GPL-3.0-or-later
//! Host-only generated data: measure the actual Controller read chain.
use monkey_engine_core::{budget_ledger::BudgetLedger,cache_policy::{FillSource,Mode,Policy,Proposal},
    controller::{Controller,Request},decoder::Codec,disk_cache::{DiskCache,key},
    layered_cache::{LayeredCache,Store},settings::Settings,
    source_catalog::{SourceCatalog,SourceKind},storage::FileSource};
use std::{fs,path::{Path,PathBuf},sync::Arc,time::{Instant,SystemTime,UNIX_EPOCH}};
const MIB:usize=1024*1024;
struct Temp(PathBuf);
impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
fn settings()->Settings{Settings{memory_bytes:16*MIB,disk_bytes:32*MIB as u64,
    write_budget:32*MIB as u64,local_writes_allowed:true,..Settings::default()}}
fn sources(path:&Path)->SourceCatalog<'static>{
    let mut s=SourceCatalog::new(1);
    s.register("file".into(),SourceKind::Local,FileSource::open(path).unwrap()).unwrap();s
}
fn cache(root:&Path,create:bool)->(LayeredCache,BudgetLedger){
    let s=settings();let start=Instant::now();
    let d=DiskCache::open(&root.join("cache"),s.disk_bytes,s.max_block_bytes,s.write_budget).unwrap();
    println!("metadata open: {:.3} ms; locations={}",start.elapsed().as_secs_f64()*1000.,d.location_count());
    let l=if create{BudgetLedger::create(&root.join("ledger"),s.write_budget)}
        else{BudgetLedger::open(&root.join("ledger"))}.unwrap();
    (LayeredCache::new(d,0,0),l)
}
fn measure(c:&mut Controller<'_>,r:&Request,expected:&[u8],label:&str,n:usize){
    let before=c.stats();let mut times=Vec::with_capacity(n);
    for _ in 0..n{
        let start=Instant::now();
        let out=c.read_batch("file",std::slice::from_ref(r),false).unwrap();
        times.push(start.elapsed().as_secs_f64()*1000.);
        assert_eq!(out[0].as_slice(),expected);
    }
    let after=c.stats();
    times.sort_by(f64::total_cmp);
    println!("{label}: median {:.4} ms, max {:.4} ms, reads={}, source hashes={}, SSD hits={}, packed RAM hits={}, decoded RAM hits={}, corrupt={}",
        times[n/2],times[n-1],after.source_reads-before.source_reads,
        after.source_digest_checks-before.source_digest_checks,after.disk_hits-before.disk_hits,
        after.packed_ram_hits-before.packed_ram_hits,after.decoded_ram_hits-before.decoded_ram_hits,
        after.corrupt_cache_reads-before.corrupt_cache_reads);
}
fn main(){
    let root=std::env::temp_dir().join(format!("monkey-chain-{}-{}",std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();let temp=Temp(root);
    let path=temp.0.join("source");
    let mut seed=1234567u32;
    let original:Vec<u8>=(0..MIB).map(|i|{
        seed^=seed<<13;seed^=seed>>17;seed^=seed<<5;
        if i%4==0{seed as u8}else{(i%251)as u8}
    }).collect();
    let packed=zstd::bulk::compress(&original,3).unwrap();
    fs::write(&path,&packed).unwrap();
    let r=Request{offset:0,packed_len:packed.len(),decoded_len:original.len(),codec:Codec::Zstd,
        packed_sha256:key(&packed),decoded_sha256:key(&original)};
    println!("Generated block: {} packed bytes / {} decoded bytes",packed.len(),original.len());
    let mut c=Controller::new(settings(),sources(&path),None).unwrap();
    measure(&mut c,&r,&original,"file + verify + decode + verify",32);
    c.enable_ram_tiers(4*MIB,0).unwrap();
    measure(&mut c,&r,&original,"packed RAM warmup",1);
    measure(&mut c,&r,&original,"packed RAM + decode + verify",32);
    c.enable_ram_tiers(4*MIB,4*MIB).unwrap();
    measure(&mut c,&r,&original,"decoded RAM warmup",1);
    measure(&mut c,&r,&original,"decoded RAM hit",32);
    drop(c);
    let mut c=Controller::new(settings(),sources(&path),Some(cache(&temp.0,true))).unwrap();
    let p=Policy{mode:Mode::Manual,local_writes_allowed:true,paused:false,foreground_active:false,
        foreground_pressure:false,allow_local_background:true,allow_network_idle:false,source_available:true,
        remaining_write_budget:32*MIB as u64,remaining_capacity:32*MIB as u64};
    let q=Proposal{source:FillSource::LocalRemovable,bytes:0,already_ready:false,repeated_io_wait:false,manually_approved:true};
    let start=Instant::now();
    assert_eq!(c.store(r.packed_sha256,Arc::new(packed.clone()),p,q).unwrap(),Store::Written);
    println!("explicit cache store including synced reservation and file: {:.3} ms",start.elapsed().as_secs_f64()*1000.);
    drop(c);
    let mut c=Controller::new(settings(),sources(&path),Some(cache(&temp.0,false))).unwrap();
    measure(&mut c,&r,&original,"disk cache + verify + decode + verify",32);
    let remaining=c.remaining_write_budget();drop(c);
    let entry=fs::read_dir(temp.0.join("cache")).unwrap().next().unwrap().unwrap().path();
    let mut bad=packed;bad[0]^=1;fs::write(&entry,&bad).unwrap();
    let mut c=Controller::new(settings(),sources(&path),Some(cache(&temp.0,false))).unwrap();
    measure(&mut c,&r,&original,"corrupt cache + source fallback",1);
    assert_eq!(c.stats().corrupt_cache_reads,1);
    assert_eq!(c.stats().source_reads,1);
    assert_eq!(c.remaining_write_budget(),remaining);
    assert_eq!(fs::read(&entry).unwrap(),bad);
    drop(c);
    fs::write(&path,&bad).unwrap();
    let mut c=Controller::new(settings(),sources(&path),None).unwrap();
    let start=Instant::now();
    assert!(matches!(c.read_batch("file",&[r],false),Err(monkey_engine_core::controller::Error::Integrity)));
    println!("bad source rejected: {:.3} ms",start.elapsed().as_secs_f64()*1000.);
    println!("PASS. Host filesystem cache may be warm; no physical SSD, network or console timing claim.");
}
