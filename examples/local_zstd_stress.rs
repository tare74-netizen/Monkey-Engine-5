// SPDX-License-Identifier: GPL-3.0-or-later
//! Synthetic local ZSTD throughput and sustained correctness diagnostic.
//! Generated data only; no persistent cache, remote source or platform adapter.
use monkey_engine_core::local_zstd_reader::{FrameRange,LocalZstdReader};
use std::{env,fs::{self,OpenOptions},io::Write,path::{Path,PathBuf},time::Instant,sync::Barrier};
const BLOCK:usize=256*1024;
const MIB:f64=1048576.;
struct Temp(PathBuf);
impl Temp{
    fn new()->Self{
        let p=env::temp_dir().join(format!("monkey-zstd-stress-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&p).unwrap();Self(p)
    }
}
impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
fn next(s:&mut u64)->u64{*s^=*s<<13;*s^=*s>>7;*s^=*s<<17;*s}
fn fixture(path:&Path)->(Vec<FrameRange>,Vec<Vec<u8>>){
    let mut f=OpenOptions::new().create_new(true).write(true).open(path).unwrap();
    let mut raw=Vec::new();let mut ranges=Vec::new();let mut offset=0;
    let mut rng=0x9e3779b97f4a7c15u64;
    for i in 0..256usize{
        let n=if i%17==0{BLOCK/3+i}else{BLOCK};
        let b:Vec<u8>=(0..n).map(|j|{
            let x=next(&mut rng)as u8;
            if j%8<i%7+1{x}else{((i+j/19)%251)as u8}
        }).collect();
        let mut encoder=zstd::stream::Encoder::new(Vec::new(),3).unwrap();
        encoder.include_checksum(true).unwrap();encoder.write_all(&b).unwrap();
        let p=encoder.finish().unwrap();
        assert!(p.len()<=BLOCK+4096);
        f.write_all(&p).unwrap();
        ranges.push(FrameRange{offset,packed_len:p.len(),decoded_len:b.len()});
        offset+=p.len()as u64;raw.push(b);
    }
    f.sync_all().unwrap();
    println!("Fixture: blocks={} packed_bytes={offset} decoded_bytes={}",raw.len(),raw.iter().map(Vec::len).sum::<usize>());
    (ranges,raw)
}
fn run(path:&Path,ranges:&[FrameRange],raw:&[Vec<u8>],workers:usize,seconds:Option<u64>){
    let barrier=Barrier::new(workers+1);
    let elapsed_and_results=std::thread::scope(|scope|{
        let mut handles=Vec::new();
        for w in 0..workers{
            let barrier=&barrier;
            handles.push(scope.spawn(move ||{
                let mut reader=LocalZstdReader::open(path,BLOCK+4096).unwrap();
                barrier.wait();
                let t=Instant::now();
                let mut count=0u64;let mut bytes=0u64;let mut packed=0u64;
                let mut rng=0x123456789abcdefu64+w as u64;
                let mut next_report=10;
                loop{
                    let i=if seconds.is_some(){next(&mut rng)as usize%ranges.len()}
                        else{(count as usize*workers+w)%ranges.len()};
                    let b=reader.read(ranges[i]).unwrap();
                    assert_eq!(b,raw[i],"decoded byte mismatch");
                    bytes+=b.len()as u64;packed+=ranges[i].packed_len as u64;count+=1;
                    if let Some(s)=seconds{
                        let e=t.elapsed().as_secs();
                        if w==0&&e>=next_report{
                            println!("Stress progress: {e}/{s} s, worker 0 blocks={count}");next_report+=10;
                        }
                        if e>=s{break;}
                    }else if count>=((ranges.len()/workers)*32)as u64{break;}
                }
                (count,bytes,packed)
            }));
        }
        let t=Instant::now();barrier.wait();
        let results=handles.into_iter().map(|h|h.join().unwrap()).collect::<Vec<_>>();
        (t.elapsed().as_secs_f64(),results)
    });
    let (elapsed,results)=elapsed_and_results;
    let count:u64=results.iter().map(|r|r.0).sum();
    let bytes:u64=results.iter().map(|r|r.1).sum();
    let packed:u64=results.iter().map(|r|r.2).sum();
    println!("PASS workers={workers} mode={} blocks={count} decoded_bytes={bytes} packed_bytes={packed} elapsed_s={elapsed:.3} decoded_MiB_s={:.2}",
        if seconds.is_some(){"stress"}else{"fixed"},bytes as f64/MIB/elapsed);
}
fn main(){
    let seconds=env::args().nth(1).map(|x|x.parse::<u64>().expect("seconds")).unwrap_or(60);
    assert!((1..=600).contains(&seconds));
    let temp=Temp::new();let p=temp.0.join("generated.zstd");
    let (ranges,raw)=fixture(&p);
    for workers in [1,2,4]{run(&p,&ranges,&raw,workers,None);}
    run(&p,&ranges,&raw,4,Some(seconds));
    println!("ALL PASS: ZSTD checksum + exact size + every block compared to generated original. Warm OS cache possible; no hardware or console performance claim.");
}
