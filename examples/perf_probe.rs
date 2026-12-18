// SPDX-License-Identifier: GPL-3.0-or-later
//! Synthetic, portable microbenchmark. Run with cargo run --release --example perf_probe.
//! Not a console or end-to-end streaming benchmark.
use monkey_engine_core::{decoder::{Codec,Decoder,Limits},parallel::{process_ordered,BatchLimits},memory_cache::MemoryCache};
use std::{hint::black_box,num::NonZeroUsize,time::Instant};

fn main() {
    let source:Vec<u8>=(0..65536).map(|i| ((i*17+i/37)%251) as u8).collect();
    let packed=zstd::bulk::compress(&source,3).unwrap();
    let limits=Limits{max_input:packed.len(),max_output:source.len()};
    let mut reused=Decoder::new(limits).unwrap();
    let mut output=vec![0;source.len()];
    let rounds=256;
    let start=Instant::now();
    for _ in 0..rounds {
        reused.decode_into(Codec::Zstd,&packed,&mut output).unwrap();
        black_box(&output);
    }
    assert_eq!(output,source);
    println!("reused decoder: {:.3} ms total for {} blocks",start.elapsed().as_secs_f64()*1000.0,rounds);
    let start=Instant::now();
    for _ in 0..rounds {
        let mut d=Decoder::new(limits).unwrap();
        d.decode_into(Codec::Zstd,&packed,&mut output).unwrap();
        black_box(&output);
    }
    assert_eq!(output,source);
    println!("new decoder per block: {:.3} ms total",start.elapsed().as_secs_f64()*1000.0);
    for workers in [1,2,4] {
        for size in [1,4,16,64] {
            let jobs=vec![packed.as_slice();size];
            let batch=BatchLimits{workers:NonZeroUsize::new(workers).unwrap(),max_items:NonZeroUsize::new(size).unwrap()};
            let start=Instant::now();
            let iterations=32;
            for _ in 0..iterations {
                let out=process_ordered(&jobs,batch,|| Decoder::new(limits).unwrap(),|d,input|{
                    let mut out=vec![0;limits.max_output];
                    d.decode_into(Codec::Zstd,input,&mut out).unwrap();
                    out
                }).unwrap();
                assert!(out.iter().all(|b|b==&source));
                black_box(&out);
            }
            println!("batch workers={workers} size={size}: {:.3} ms/batch (including validation and allocations)",start.elapsed().as_secs_f64()*1000.0/iterations as f64);
        }
    }
    for entries in [16usize,256,1024,4096] {
        let mut cache=MemoryCache::new(entries*1024,entries);
        for i in 0..entries {assert!(cache.insert(i,vec![42;1024]));}
        let queries=20000usize;
        let start=Instant::now();
        for i in 0..queries {
            let k=(i*17)%entries;
            assert_eq!(black_box(cache.get(&k)).unwrap()[0],42);
        }
        println!("cache entries={entries}: {:.1} ns/hit",start.elapsed().as_secs_f64()*1e9/queries as f64);
    }
}
