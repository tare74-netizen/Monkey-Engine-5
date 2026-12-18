// SPDX-License-Identifier: GPL-3.0-or-later
//! Synthetic host benchmark. No platform-specific runtime or real game data.
use monkey_engine_core::{controller::{Controller,Request},decoder::{Codec,Decoder,Limits},
    disk_cache::key,host_stream,settings::Settings,source_catalog::{SourceCatalog,SourceKind},
    storage::MemorySource,worker_pool::{PoolConfig,WorkerPool,Job}};
use std::{hint::black_box,sync::Arc,time::Instant};
const MIB:usize=1024*1024;
const COUNT:usize=32;
const ROUNDS:usize=3;
struct Dataset{bytes:Vec<u8>,requests:Vec<Request>,originals:Vec<Vec<u8>>}
fn dataset(size:usize,mixed:bool)->Dataset{
    let mut bytes=Vec::new();let mut requests=Vec::new();let mut originals=Vec::new();
    let mut seed=0x9c71ab25u32;
    for n in 0..COUNT{
        let mut original:Vec<u8>=(0..size).map(|i|{
            seed^=seed<<13;seed^=seed>>17;seed^=seed<<5;
            if mixed&&(n%4==0||i%4==0){seed as u8}else{((i*17+i/37+n)%251)as u8}
        }).collect();
        original[..8].copy_from_slice(&(n as u64).to_le_bytes());
        let packed=zstd::bulk::compress(&original,3).unwrap();
        requests.push(Request{offset:bytes.len() as u64,packed_len:packed.len(),decoded_len:size,
            codec:Codec::Zstd,packed_sha256:key(&packed),decoded_sha256:key(&original)});
        bytes.extend_from_slice(&packed);originals.push(original);
    }
    Dataset{bytes,requests,originals}
}
fn packed<'a>(d:&'a Dataset,r:&Request)->&'a [u8]{
    &d.bytes[r.offset as usize..r.offset as usize+r.packed_len]
}
fn timing(mut work:impl FnMut())->f64{
    let start=Instant::now();
    for _ in 0..ROUNDS{work();}
    start.elapsed().as_secs_f64()*1000./ROUNDS as f64
}
fn phase(d:&Dataset,size:usize){
    let limits=Limits{max_input:2*MIB,max_output:MIB};
    let mut decoder=Decoder::new(limits).unwrap();
    let mut output=vec![0u8;size];
    let input_hash=timing(||for r in &d.requests{
        assert_eq!(key(black_box(packed(d,r))),r.packed_sha256);
    });
    let decode_reuse=timing(||for r in &d.requests{
        decoder.decode_into(r.codec,black_box(packed(d,r)),&mut output).unwrap();
        black_box(output.as_slice());
    });
    let decode_alloc=timing(||for r in &d.requests{
        let mut b=vec![0u8;size];
        decoder.decode_into(r.codec,black_box(packed(d,r)),&mut b).unwrap();
        drop(black_box(b));
    });
    let output_hash=timing(||for (r,b) in d.requests.iter().zip(&d.originals){
        assert_eq!(key(black_box(b)),r.decoded_sha256);
    });
    let copy=timing(||for r in &d.requests{drop(black_box(packed(d,r).to_vec()));});
    for (r,original) in d.requests.iter().zip(&d.originals){
        decoder.decode_into(r.codec,packed(d,r),&mut output).unwrap();
        assert_eq!(&output,original);
    }
    println!("phase ms per {COUNT} blocks: packed_hash={input_hash:.3} decode_reuse={decode_reuse:.3} decode_alloc={decode_alloc:.3} decoded_hash={output_hash:.3} copy_alloc={copy:.3}");
}
fn config(workers:usize)->PoolConfig{
    PoolConfig{max_workers:workers,max_jobs:8,max_input_bytes:16*MIB,max_output_bytes:8*MIB,
        decoder:Limits{max_input:2*MIB,max_output:MIB}}
}
fn compare(d:&Dataset,size:usize,workers:usize){
    let c=config(workers);
    let mut pool=WorkerPool::new(c).unwrap();
    let fixed=timing(||{
        for batch in d.requests.chunks(8){
            let mut jobs=Vec::with_capacity(batch.len());
            for r in batch{
                let b=packed(d,r).to_vec();
                assert_eq!(key(&b),r.packed_sha256);
                jobs.push(Job{codec:r.codec,packed:Arc::new(b),decoded_len:r.decoded_len});
            }
            let out=pool.execute(jobs,workers).unwrap();
            assert_eq!(out.len(),batch.len());drop(black_box(out));
        }
    });
    let stream=timing(||{
        let mut n=0;
        host_stream::stream(&mut MemorySource(&d.bytes),&d.requests,c,8,workers,|b|{
            assert_eq!(b.len(),size);n+=1;drop(black_box(b));Ok(())
        }).unwrap();assert_eq!(n,COUNT);
    });
    let s=Settings{max_workers:workers,initial_workers:workers,max_jobs:8,
        max_block_bytes:2*MIB,max_batch_bytes:16*MIB,..Settings::default()};
    let mut sources=SourceCatalog::new(1);
    sources.register("memory".into(),SourceKind::Local,MemorySource(&d.bytes)).unwrap();
    let mut controller=Controller::new(s,sources,None).unwrap();
    let batch=timing(||for requests in d.requests.chunks(8){
        let out=controller.read_batch("memory",requests,false).unwrap();
        assert_eq!(out.len(),requests.len());drop(black_box(out));
    });
    let mib=(COUNT*size)as f64/MIB as f64;
    let rate=|ms:f64|mib*1000./ms.max(f64::MIN_POSITIVE);
    println!("workers={workers}: fixed serial input + parallel decode {:.2} MiB/s ({fixed:.2} ms); overlapping host stream {:.2} MiB/s ({stream:.2} ms); Controller adaptive {:.2} MiB/s ({batch:.2} ms), final active={}",
        rate(fixed),rate(stream),rate(batch),controller.active_workers());
}
fn main(){
    for size in [64*1024,256*1024,MIB]{
        for mixed in [false,true]{
            let d=dataset(size,mixed);
            println!("=== {} KiB {}: {} packed bytes / {} decoded bytes ===",size/1024,if mixed{"mixed"}else{"compressible"},d.bytes.len(),COUNT*size);
            phase(&d,size);
            for workers in [1,2,4]{compare(&d,size,workers);}
        }
    }
    println!("PASS. Timed chains verify packed input only; independent phase timings isolate hash and decode costs. Memory-source host workload, no physical disk/network/console timing.");
}
