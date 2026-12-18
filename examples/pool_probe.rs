// SPDX-License-Identifier: GPL-3.0-or-later
//! Synthetic portable workload: compare fresh workers with persistent workers
//! using identical preverified encoded data without per-decode hashes. No hardware claims.
use monkey_engine_core::{decoder::{Codec,Decoder,Limits},parallel::{process_ordered,BatchLimits},
    worker_pool::{Job,PoolConfig,WorkerPool}};
use std::{hint::black_box,num::NonZeroUsize,sync::Arc,time::Instant};

fn main(){
    let source:Vec<u8>=(0..65536).map(|i|((i*17+i/37)%251)as u8).collect();
    let packed=Arc::new(zstd::bulk::compress(&source,3).unwrap());
    let limits=Limits{max_input:packed.len(),max_output:source.len()};
    let job=Job{codec:Codec::Zstd,packed,decoded_len:source.len()};
    for workers in [1,2,4] {
        let config=PoolConfig{max_workers:workers,max_jobs:64,
            max_input_bytes:job.packed.capacity()*64,max_output_bytes:source.len()*64,decoder:limits};
        let mut pool=WorkerPool::new(config).unwrap();
        for size in [1,4,16,64] {
            let jobs=vec![job.clone();size];
            let batch=BatchLimits{workers:NonZeroUsize::new(workers).unwrap(),max_items:NonZeroUsize::new(size).unwrap()};
            let rounds=64;
            // Warm both paths before measuring.
            let warm=pool.execute(jobs.clone(),workers).unwrap();
            assert!(warm.iter().all(|b|b.as_slice()==source.as_slice()));
            let start=Instant::now();
            for _ in 0..rounds {
                let out=process_ordered(&jobs,batch,||Decoder::new(limits).unwrap(),|d,j|{
                    let mut b=vec![0;j.decoded_len];
                    d.decode_into(j.codec,j.packed.as_slice(),&mut b).unwrap();
                    Arc::new(b)
                }).unwrap();
                black_box(out);
            }
            let old=start.elapsed().as_secs_f64()*1000.0/rounds as f64;
            let start=Instant::now();
            for _ in 0..rounds {
                let out=pool.execute(jobs.clone(),workers).unwrap();
                black_box(out);
            }
            let new=start.elapsed().as_secs_f64()*1000.0/rounds as f64;
            println!("workers={workers} blocks={size}: fresh={old:.3} ms persistent={new:.3} ms ratio={:.2}x",old/new);
        }
    }
    let mut pool=WorkerPool::new(PoolConfig{max_workers:4,max_jobs:16,
        max_input_bytes:job.packed.capacity()*16,max_output_bytes:source.len()*16,decoder:limits}).unwrap();
    let start=Instant::now();
    for i in 0..1024 {
        if i%127==0 {
            let mut bad=job.clone();bad.decoded_len-=1;
            assert!(pool.execute(vec![bad,job.clone()],2).is_err());
        }
        let out=pool.execute(vec![job.clone();8],1+i%4).unwrap();
        assert!(out.iter().all(|b|b.as_slice()==source.as_slice()));
    }
    println!("stress: 1024 successful batches (8192 blocks), 9 injected wrong-size failures, {:.2} s",start.elapsed().as_secs_f64());
}
