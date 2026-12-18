// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure RAM decoder benchmark: no per-job hashes, no storage or cache I/O.
//! An independent byte-for-byte oracle runs outside each timed worker call.
use monkey_engine_core::{decoder::{Codec,Limits},worker_pool::{Job,PoolConfig,WorkerPool}};
use std::{sync::Arc,time::{Duration,Instant}};
const MIB:usize=1024*1024;
const COUNT:usize=32;
const ROUNDS:usize=8;
fn main(){
    let mut total=0usize;
    for size in [64*1024,256*1024,MIB]{
        for mixed in [false,true]{
            let mut seed=0x5ca1ab1eu32;
            let originals:Vec<Vec<u8>>=(0..COUNT).map(|n|{
                let mut bytes:Vec<u8>=(0..size).map(|i|{
                    seed^=seed<<13;seed^=seed>>17;seed^=seed<<5;
                    if mixed&&(n%4==0||i%4==0){seed as u8}else{((i*17+i/37+n)%251)as u8}
                }).collect();
                bytes[..8].copy_from_slice(&(n as u64).to_le_bytes());
                bytes
            }).collect();
            for codec in [Codec::Zstd,Codec::Lz4Block]{
                let jobs:Vec<Job>=originals.iter().map(|bytes|{
                    let packed=match codec{
                        Codec::Zstd=>zstd::bulk::compress(bytes,3).unwrap(),
                        Codec::Lz4Block=>lz4_flex::block::compress(bytes),
                        _=>unreachable!(),
                    };
                    Job{codec,packed:Arc::new(packed),decoded_len:bytes.len()}
                }).collect();
                for workers in [1,2,4]{
                    let config=PoolConfig{max_workers:workers,max_jobs:8,
                        max_input_bytes:16*MIB,max_output_bytes:8*MIB,
                        decoder:Limits{max_input:2*MIB,max_output:MIB}};
                    let mut pool=WorkerPool::new(config).unwrap();
                    let warm=pool.execute(jobs[..8].to_vec(),workers).unwrap();
                    assert!(warm.iter().zip(&originals).all(|(a,b)|a.as_slice()==b.as_slice()));
                    let mut elapsed=Duration::ZERO;
                    let mut max=Duration::ZERO;
                    for _ in 0..ROUNDS{
                        for (batch,expected) in jobs.chunks(8).zip(originals.chunks(8)){
                            let batch=batch.to_vec();
                            let start=Instant::now();
                            let output=pool.execute(batch,workers).unwrap();
                            let dt=start.elapsed();elapsed+=dt;max=max.max(dt);
                            assert_eq!(output.len(),expected.len());
                            assert!(output.iter().zip(expected).all(|(a,b)|a.as_slice()==b.as_slice()));
                        }
                    }
                    let blocks=COUNT*ROUNDS;total+=blocks;
                    let rate=(blocks*size)as f64/MIB as f64/elapsed.as_secs_f64().max(f64::MIN_POSITIVE);
                    println!("{codec:?} {} KiB {} workers={workers} {rate:.2} MiB/s mean={:.3} ms max={:.3} ms blocks={blocks} mismatches=0",
                        size/1024,if mixed{"mixed"}else{"compressible"},elapsed.as_secs_f64()*1000./(blocks/8)as f64,max.as_secs_f64()*1000.);
                }
            }
        }
    }
    println!("PASS: {total} decoded blocks; independent exact-byte checks outside timing; no payload hashes in worker path.");
}
