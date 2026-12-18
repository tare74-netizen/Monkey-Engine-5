// SPDX-License-Identifier: GPL-3.0-or-later
//! Compare trusted host decoding with explicit external output audit; independent byte-for-byte oracle
//! outside the timed interval. No console adapter or production data.
use monkey_engine_core::{controller::{Controller,Request},decoder::Codec,disk_cache::key,
    settings::Settings,source_catalog::{SourceCatalog,SourceKind},storage::MemorySource};
use std::time::{Duration,Instant};
const MIB:usize=1024*1024;
const N:usize=32;
const ROUNDS:usize=4;
fn main(){
    let mut total_bytes=0u64;let mut total_blocks=0u64;let mut bad=0u64;
    for size in [64*1024,256*1024,MIB]{
        for mixed in [false,true]{
            let mut source=Vec::new();let mut original=Vec::new();let mut requests=Vec::new();
            let mut seed=0x5ca1ab1eu32;
            for n in 0..N{
                let mut bytes:Vec<u8>=(0..size).map(|i|{
                    seed^=seed<<13;seed^=seed>>17;seed^=seed<<5;
                    if mixed&&(n%4==0||i%4==0){seed as u8}else{((i*17+i/37+n)%251)as u8}
                }).collect();
                bytes[..8].copy_from_slice(&(n as u64).to_le_bytes());
                let p=zstd::bulk::compress(&bytes,3).unwrap();
                requests.push(Request{offset:source.len() as u64,packed_len:p.len(),decoded_len:size,
                    codec:Codec::Zstd,packed_sha256:key(&p),decoded_sha256:key(&bytes)});
                source.extend_from_slice(&p);original.push(bytes);
            }
            println!("=== {} KiB {}: {} packed bytes ===",size/1024,if mixed{"mixed"}else{"compressible"},source.len());
            for workers in [1,2,4]{
                for audit in [true,false]{
                    let mode=if audit{"external_output_audit"}else{"trusted_decode"};
                    let settings=Settings{max_workers:workers,initial_workers:workers,max_jobs:8,..Settings::default()};
                    let mut sources=SourceCatalog::new(1);
                    sources.register("data".into(),SourceKind::Local,MemorySource(&source)).unwrap();
                    let mut c=Controller::new(settings,sources,None).unwrap();
                    let mut time=Duration::ZERO;let mut max=Duration::ZERO;let mut failures=0u64;
                    for _ in 0..ROUNDS{
                        for (r,expected) in requests.chunks(8).zip(original.chunks(8)){
                            let start=Instant::now();
                            let out=c.read_batch("data",r,false).unwrap();
                            if audit{for (bytes,req) in out.iter().zip(r){assert_eq!(key(bytes.as_slice()),req.decoded_sha256);}}
                            let elapsed=start.elapsed();time+=elapsed;max=max.max(elapsed);
                            assert_eq!(out.len(),expected.len());
                            for (a,b) in out.iter().zip(expected){
                                if a.as_slice()!=b.as_slice(){failures+=1;}
                            }
                        }
                    }
                    let blocks=(N*ROUNDS) as u64;let bytes=blocks*size as u64;
                    total_blocks+=blocks;total_bytes+=bytes;bad+=failures;
                    println!("{mode} workers={workers} final={} {:.2} MiB/s mean batch={:.3} ms max={:.3} ms blocks={blocks} mismatches={failures} source_hashes={}",
                        c.active_workers(),bytes as f64/MIB as f64/time.as_secs_f64().max(f64::MIN_POSITIVE),
                        time.as_secs_f64()*1000./(N*ROUNDS/8)as f64,max.as_secs_f64()*1000.,c.stats().source_digest_checks);
                }
            }
        }
    }
    println!("TOTAL decoded GiB={:.3} blocks={total_blocks} mismatches={bad} observed rate={:.8}%",
        total_bytes as f64/(1024.*1024.*1024.),bad as f64/total_blocks as f64*100.);
    assert_eq!(bad,0);
    println!("PASS. Both measurements retain system-side packed verification; audit hashes are outside the decoder. External byte comparison is outside timed read calls. Synthetic memory-source host data only.");
}
