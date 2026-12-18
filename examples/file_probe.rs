// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only host diagnostic for an ordinary compressed block and its known original.
//! No archive-container assumptions; no installation or platform adapter.
use monkey_engine_core::{controller::{Controller,Request},decoder::Codec,disk_cache::key,
    settings::Settings,source_catalog::{SourceCatalog,SourceKind},storage::FileSource};
use std::{env,fs,io::{self,Read},path::Path,time::{Duration,Instant}};
const LIMIT:usize=64*1024*1024;
fn read_bounded_file(p:&Path)->io::Result<Vec<u8>>{
    let f=fs::File::open(p)?;
    if !f.metadata()?.is_file() || f.metadata()?.len()>LIMIT as u64{
        return Err(io::Error::new(io::ErrorKind::InvalidInput,"expected a regular file <= 64 MiB"));
    }
    let mut bytes=Vec::new();
    f.take(LIMIT as u64+1).read_to_end(&mut bytes)?;
    if bytes.len()>LIMIT{return Err(io::Error::new(io::ErrorKind::InvalidInput,"file too large"));}
    Ok(bytes)
}
fn main(){
    let args:Vec<_>=env::args_os().skip(1).collect();
    if !(3..=4).contains(&args.len()){
        eprintln!("Usage: file_probe <zstd|lz4-block|lz4-frame|raw> <packed-file> <original-file> [rounds=10]");
        std::process::exit(2);
    }
    let codec=match args[0].to_str(){
        Some("zstd")=>Codec::Zstd,Some("lz4-block")=>Codec::Lz4Block,
        Some("lz4-frame")=>Codec::Lz4Frame,Some("raw")=>Codec::Raw,
        _=>panic!("unsupported codec"),
    };
    let packed=Path::new(&args[1]);let original=Path::new(&args[2]);
    let rounds:usize=args.get(3).map_or(10,|v|v.to_str().expect("rounds").parse().expect("rounds"));
    assert!((1..=1000).contains(&rounds));
    let input=read_bounded_file(packed).expect("read compressed input");
    let expected=read_bounded_file(original).expect("read original");
    assert!(!input.is_empty()&&!expected.is_empty(),"empty test input");
    let request=Request{offset:0,packed_len:input.len(),decoded_len:expected.len(),codec,
        packed_sha256:key(&input),decoded_sha256:key(&expected)};
    let settings=Settings{max_workers:1,initial_workers:1,max_jobs:1,max_block_bytes:LIMIT,
        max_batch_bytes:LIMIT,..Settings::default()};
    println!("PREPARED packed={} decoded={} rounds={rounds}",input.len(),expected.len());
    drop(input);
    for audit in [true,false]{
        let mode=if audit{"external_output_audit"}else{"trusted_decode"};
        let mut sources=SourceCatalog::new(1);
        sources.register("file".into(),SourceKind::Local,FileSource::open(packed).expect("open packed input")).unwrap();
        let mut controller=Controller::new(settings,sources,None).unwrap();
        let mut elapsed=Duration::ZERO;let mut max=Duration::ZERO;
        for i in 0..rounds{
            let start=Instant::now();
            let out=controller.read_batch("file",std::slice::from_ref(&request),false).expect("decode");
            if audit{assert_eq!(key(out[0].as_slice()),request.decoded_sha256);}
            let dt=start.elapsed();elapsed+=dt;max=max.max(dt);
            assert_eq!(out.len(),1);
            assert!(out[0].as_slice()==expected.as_slice(),"output differs at round {i}");
        }
        let mib=expected.len() as f64*rounds as f64/1048576.;
        println!("{mode}: {:.2} MiB/s mean={:.3} ms max={:.3} ms verified={rounds} source_hashes={}",
            mib/elapsed.as_secs_f64().max(f64::MIN_POSITIVE),
            elapsed.as_secs_f64()*1000./rounds as f64,max.as_secs_f64()*1000.,
            controller.stats().source_digest_checks);
    }
    println!("PASS. Independent exact byte comparison outside timed reads. OS file cache may be warm. Not an archive-container or console test.");
}
