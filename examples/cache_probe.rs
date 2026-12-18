// SPDX-License-Identifier: GPL-3.0-or-later
//! Host-only synthetic cache and eviction timing comparison.
use monkey_engine_core::{controller::{Controller,Request},decoder::Codec,disk_cache::key,
    memory_cache::MemoryCache,settings::Settings,source_catalog::{SourceCatalog,SourceKind},storage::MemorySource};
use std::time::Instant;
const BLOCK:usize=64*1024;
const COUNT:usize=256;
const MIB:usize=1024*1024;
fn dataset(mixed:bool)->(Vec<u8>,Vec<Request>){
    let mut source=Vec::new();let mut requests=Vec::new();
    let mut seed=0x5ca1ab1eu32;
    for n in 0..COUNT{
        let mut original=vec![0u8;BLOCK];
        for (i,b) in original.iter_mut().enumerate(){
            seed^=seed<<13;seed^=seed>>17;seed^=seed<<5;
            *b=if mixed&&(n%4==0||i%4==0){seed as u8}else{((i*17+i/37+n)%251)as u8};
        }
        original[..8].copy_from_slice(&(n as u64).to_le_bytes());
        let packed=zstd::bulk::compress(&original,3).unwrap();
        requests.push(Request{offset:source.len() as u64,packed_len:packed.len(),decoded_len:BLOCK,
            codec:Codec::Zstd,packed_sha256:key(&packed),decoded_sha256:key(&original)});
        source.extend_from_slice(&packed);
    }
    (source,requests)
}
fn run(source:&[u8],requests:&[Request],label:&str,packed:usize,decoded:usize,hot:bool){
    let mut sources=SourceCatalog::new(1);
    sources.register("data".into(),SourceKind::Local,MemorySource(source)).unwrap();
    let mut c=Controller::new(Settings::default(),sources,None).unwrap();
    if packed!=0||decoded!=0{c.enable_ram_tiers(packed,decoded).unwrap();}
    let rounds=if hot{64}else{1};
    let workload=if hot{&requests[..32]}else{requests};
    let start=Instant::now();
    for _ in 0..rounds{
        for batch in workload.chunks(16){
            let result=c.read_batch("data",batch,false).unwrap();
            assert_eq!(result.len(),batch.len());
            assert!(result.iter().all(|b|b.len()==BLOCK));
            drop(std::hint::black_box(result));
        }
    }
    let elapsed=start.elapsed().as_secs_f64();
    let mib=(rounds*workload.len()*BLOCK) as f64/MIB as f64;
    let s=c.stats();
    let (p,d)=c.ram_usage();
    println!("{label:12} {:5} {mib:6.1} MiB {:9.2} MiB/s reads={} packed_hits={} decoded_hits={} cache_bytes=({p},{d})",
        if hot{"hot"}else{"cold"},mib/elapsed.max(f64::MIN_POSITIVE),s.source_reads,s.packed_ram_hits,s.decoded_ram_hits);
    let start=Instant::now();c.set_workload(false,true);
    println!("  pressure trim: {:.3} us, usage={:?}, capacities={:?}",start.elapsed().as_secs_f64()*1e6,c.ram_usage(),c.ram_capacities());
}
fn eviction(){
    for size in [4usize,16,64]{
        let mut trims=Vec::new();let mut clears=Vec::new();
        for _ in 0..9{
            let mut c=MemoryCache::new(size*MIB,size*MIB/BLOCK);
            for i in 0..size*MIB/BLOCK{
                c.insert(i,vec![1;BLOCK]);
            }
            assert_eq!(c.used_bytes(),size*MIB);
            let start=Instant::now();c.resize(size*MIB/4);
            trims.push(start.elapsed().as_secs_f64()*1e6);
            assert_eq!(c.used_bytes(),size*MIB/4);
            let start=Instant::now();c.clear();
            clears.push(start.elapsed().as_secs_f64()*1e6);
            assert!(c.is_empty());
        }
        trims.sort_by(f64::total_cmp);clears.sort_by(f64::total_cmp);
        println!("RAM {size} MiB: median trim 75% {:.3} us (max {:.3}); clear remaining 25% {:.3} us (max {:.3})",
            trims[4],trims[8],clears[4],clears[8]);
    }
}
fn main(){
    for mixed in [false,true]{
        let (source,requests)=dataset(mixed);
        println!("=== {} data: {} packed bytes / {} decoded bytes ===",if mixed{"mixed"}else{"compressible"},source.len(),COUNT*BLOCK);
        for hot in [false,true]{
            run(&source,&requests,"off",0,0,hot);
            run(&source,&requests,"packed",8*MIB,0,hot);
            run(&source,&requests,"both",4*MIB,4*MIB,hot);
        }
    }
    eviction();
    println!("Host synthetic data only; no disk writes, OS pressure polling or console timing.");
}
