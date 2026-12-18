// SPDX-License-Identifier: GPL-3.0-or-later
//! End-to-end portable host test with generated ordinary files only.
//! No platform integration, legacy archive parsing, or writes to user data.
use monkey_engine_core::{
    controller::{Controller,Request},decoder::{Codec,Decoder,Limits},disk_cache::key,
    path_index::{FileEntry,PathIndex},settings::Settings,
    source_catalog::{SourceCatalog,SourceKind},storage::{FileSource,ReadSource},
};
use std::{env,fs::{self,OpenOptions},io::Write,path::{Path,PathBuf},time::{Duration,Instant}};
const BLOCK:usize=256*1024;
const MIB:usize=1024*1024;
struct Temp(PathBuf);
impl Temp{
    fn new()->Self{
        let dir=env::temp_dir().join(format!("monkey-host-chain-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&dir).unwrap();Self(dir)
    }
}
impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
struct Entry{raw:Vec<u8>,blocks:Vec<Request>}
fn rand(state:&mut u64)->u64{*state^=*state<<13;*state^=*state>>7;*state^=*state<<17;*state}
fn rss()->u64{
    fs::read_to_string("/proc/self/status").ok().and_then(|s|s.lines()
        .find(|l|l.starts_with("VmRSS:")).and_then(|l|l.split_whitespace().nth(1)?.parse().ok())).unwrap_or(0)
}
fn tree_scale(){
    let n=100_000;let t=Instant::now();let mut index=PathIndex::new(300_000);
    for i in 0..n{
        let name=format!("root/{:03}/deep/ä/层/{:05}.bin",i%100,i);
        index.insert(&name,FileEntry{id:i,length:i as u64}).unwrap();
    }
    let build=t.elapsed();let t=Instant::now();
    for i in (0..n).rev(){
        let name=format!("root/{:03}/deep/ä/层/{:05}.bin",i%100,i);
        assert_eq!(index.file(&name),Some(FileEntry{id:i,length:i as u64}));
    }
    for i in 0..100{
        let dir=format!("root/{i:03}/deep/ä/层");
        assert_eq!(index.children(&dir).unwrap().count(),1000);
    }
    assert!(index.file("root/no-such-file").is_none());
    println!("PASS index scale files={} directories={} build_ms={:.2} lookup_ms={:.2} rss_KiB={}",
        index.counts().0,index.counts().1,build.as_secs_f64()*1000.,t.elapsed().as_secs_f64()*1000.,rss());
}
fn fixture(path:&Path)->(PathIndex,Vec<Entry>){
    let mut f=OpenOptions::new().write(true).create_new(true).open(path).unwrap();
    let mut index=PathIndex::new(512);let mut entries=Vec::new();let mut offset=0u64;
    let mut rng=0x9e3779b97f4a7c15;
    for id in 0..64{
        let n=if id==0{0}else{BLOCK*3+17+id*251};
        let raw:Vec<u8>=(0..n).map(|j|{
            let x=rand(&mut rng)as u8;
            if id%2==0||j%4==0{((j/31+id*17)%251)as u8}else{x}
        }).collect();
        let mut blocks=Vec::new();
        for (i,b) in raw.chunks(BLOCK).enumerate(){
            let candidate=match (i+id)%3{
                0=>(Codec::Raw,b.to_vec()),
                1=>(Codec::Zstd,zstd::bulk::compress(b,3).unwrap()),
                _=>(Codec::Lz4Block,lz4_flex::block::compress(b)),
            };
            let (codec,packed)=if candidate.1.len()>b.len(){(Codec::Raw,b.to_vec())}else{candidate};
            blocks.push(Request{offset,packed_len:packed.len(),decoded_len:b.len(),codec,
                packed_sha256:key(&packed),decoded_sha256:key(b)});
            f.write_all(&packed).unwrap();offset+=packed.len()as u64;
        }
        let name=format!("fixture/{:02}/file-{id:03}.bin",id%8);
        index.insert(&name,FileEntry{id,length:n as u64}).unwrap();
        entries.push(Entry{raw,blocks});
    }
    f.sync_all().unwrap();drop(f);
    println!("PASS generated fixture files={} packed_bytes={} decoded_bytes={}",
        entries.len(),offset,entries.iter().map(|e|e.raw.len()).sum::<usize>());
    (index,entries)
}
fn controller(path:&Path,workers:usize,cached:bool)->Controller<'static>{
    let s=Settings{max_workers:workers,initial_workers:workers,max_jobs:16,
        max_block_bytes:BLOCK,max_batch_bytes:16*BLOCK,memory_bytes:16*MIB,memory_entries:256,
        ..Settings::default()};
    let mut sources=SourceCatalog::new(1);
    sources.register("fixture".into(),SourceKind::Local,FileSource::open(path).unwrap()).unwrap();
    let mut c=Controller::new(s,sources,None).unwrap();
    if cached{c.enable_ram_tiers(8*MIB,8*MIB).unwrap();}
    c
}
fn read_range(c:&mut Controller<'_>,e:&Entry,offset:usize,len:usize,pressure:bool)->Result<Vec<u8>,String>{
    let end=offset.checked_add(len).filter(|v|*v<=e.raw.len()).ok_or("range outside file")?;
    if len==0{return Ok(Vec::new());}
    if len>BLOCK*4{return Err("range budget".into());}
    let first=offset/BLOCK;let last=(end-1)/BLOCK;
    let blocks=c.read_batch("fixture",&e.blocks[first..=last],pressure).map_err(|e|format!("{e:?}"))?;
    let mut out=Vec::with_capacity(len);
    for (i,b) in blocks.iter().enumerate(){
        let base=(first+i)*BLOCK;
        let lo=offset.saturating_sub(base);let hi=(end-base).min(b.len());
        out.extend_from_slice(&b[lo..hi]);
    }
    assert_eq!(out.len(),len);Ok(out)
}
// Diagnostic only: compare optional extra hash work on identical generated
// blocks. The actual Controller and its integrity policy are not changed.
fn fixed_compare(path:&Path,requests:&[Request],expected:&[&[u8]],workers:usize,hash:bool){
    let repeats=8;
    let wall=Instant::now();
    let results=std::thread::scope(|scope|{
        let mut handles=Vec::new();
        for worker in 0..workers{
            handles.push(scope.spawn(move ||{
                let mut src=FileSource::open(path).unwrap();
                let mut decoder=Decoder::new(Limits{max_input:BLOCK,max_output:BLOCK}).unwrap();
                let mut input=vec![0;BLOCK];let mut output=vec![0;BLOCK];
                let(mut read,mut hashing,mut decode,mut comparison)=(Duration::ZERO,Duration::ZERO,Duration::ZERO,Duration::ZERO);
                let mut bytes=0u64;let mut blocks=0u64;
                for _ in 0..repeats{
                    for i in (worker..requests.len()).step_by(workers){
                        let r=&requests[i];let packed=&mut input[..r.packed_len];
                        let t=Instant::now();src.read_exact_at(r.offset,packed).unwrap();read+=t.elapsed();
                        if hash{
                            let t=Instant::now();assert_eq!(key(packed),r.packed_sha256);hashing+=t.elapsed();
                        }
                        let out=&mut output[..r.decoded_len];
                        let t=Instant::now();decoder.decode_into(r.codec,packed,out).unwrap();decode+=t.elapsed();
                        let t=Instant::now();assert_eq!(&*out,expected[i]);comparison+=t.elapsed();
                        bytes+=out.len()as u64;blocks+=1;
                    }
                }
                (bytes,blocks,read,hashing,decode,comparison)
            }));
        }
        handles.into_iter().map(|h|h.join().unwrap()).collect::<Vec<_>>()
    });
    let elapsed=wall.elapsed().as_secs_f64();
    let bytes: u64=results.iter().map(|r|r.0).sum();
    let blocks:u64=results.iter().map(|r|r.1).sum();
    let read: f64=results.iter().map(|r|r.2.as_secs_f64()).sum();
    let hashing:f64=results.iter().map(|r|r.3.as_secs_f64()).sum();
    let decode:f64=results.iter().map(|r|r.4.as_secs_f64()).sum();
    let comparison:f64=results.iter().map(|r|r.5.as_secs_f64()).sum();
    println!("PASS fixed diagnostic workers={workers} extra_sha256={hash} blocks={blocks} decoded_MiB_s={:.2} wall_s={elapsed:.3} read_worker_s={read:.3} hash_worker_s={hashing:.3} decode_worker_s={decode:.3} compare_worker_s={comparison:.3}",
        bytes as f64/MIB as f64/elapsed);
}
fn main(){
    let seconds=env::args().nth(1).map(|s|s.parse::<u64>().expect("stress seconds")).unwrap_or(60);
    assert!((1..=600).contains(&seconds),"stress seconds must be 1..600");
    tree_scale();
    let temp=Temp::new();let path=temp.0.join("fixture.bin");
    let (index,entries)=fixture(&path);
    let mut c=controller(&path,4,true);
    let t=Instant::now();let mut rng=123456789u64;
    for id in 0..entries.len(){
        let name=format!("fixture/{:02}/file-{id:03}.bin",id%8);
        let entry=index.file(&name).unwrap();let e=&entries[entry.id];let n=entry.length as usize;
        assert_eq!(read_range(&mut c,e,n,0,false).unwrap(),b"");
        assert!(read_range(&mut c,e,n,1,false).is_err());
        assert!(read_range(&mut c,e,usize::MAX,1,false).is_err());
        if n>BLOCK{
            let at=BLOCK-31;let len=BLOCK+63;
            assert_eq!(read_range(&mut c,e,at,len,false).unwrap(),e.raw[at..at+len]);
        }
    }
    for _ in 0..2000{
        let id=(rand(&mut rng)as usize%(entries.len()-1))+1;let e=&entries[id];
        let at=rand(&mut rng)as usize%e.raw.len();
        let len=(rand(&mut rng)as usize%(BLOCK*2)).min(e.raw.len()-at);
        assert_eq!(read_range(&mut c,e,at,len,false).unwrap(),e.raw[at..at+len]);
    }
    println!("PASS cross-block, EOF, overflow and 2000 random reads elapsed_s={:.3}",t.elapsed().as_secs_f64());
    drop(c);
    // Compare identical ordered batches. Controller workers adapt, so these
    // are configured maxima, not guaranteed active thread counts.
    let requests:Vec<_>=entries.iter().flat_map(|e|e.blocks.iter().cloned()).collect();
    let expected:Vec<_>=entries.iter().flat_map(|e|e.raw.chunks(BLOCK)).collect();
    println!("=== Fixed-thread generated-data diagnostic; every decoded block compared ===");
    for workers in [1,2,4]{
        fixed_compare(&path,&requests,&expected,workers,true);
        fixed_compare(&path,&requests,&expected,workers,false);
    }
    println!("=== Existing verified Controller and RAM-cache regression ===");
    for workers in [1,2,4]{
        for cached in [false,true]{
            let mut c=controller(&path,workers,cached);
            let mut elapsed=0.;let mut bytes=0usize;
            // Small recurring working set for cache mode; identical across workers.
            let count=if cached{requests.len().min(24)}else{requests.len()};
            for _ in 0..8{
                for (batch,original) in requests[..count].chunks(16).zip(expected[..count].chunks(16)){
                    let t=Instant::now();
                    let out=c.read_batch("fixture",batch,false).unwrap();
                    elapsed+=t.elapsed().as_secs_f64();
                    assert!(out.iter().zip(original).all(|(a,b)|a.as_slice()==*b));
                    bytes+=original.iter().map(|b|b.len()).sum::<usize>();
                }
            }
            let stats=c.stats();let (p,d)=c.ram_usage();
            println!("PASS chain max_workers={workers} final_active={} cache={cached} decoded_MiB_s={:.2} source_reads={} packed_hits={} decoded_hits={} cache_bytes=({p},{d})",
                c.active_workers(),bytes as f64/MIB as f64/elapsed,stats.source_reads,stats.packed_ram_hits,stats.decoded_ram_hits);
        }
    }
    let mut c=controller(&path,4,true);let t=Instant::now();let mut count=0u64;let mut bytes=0u64;let mut peak=rss();let mut next_report=10;
    println!("Stress starting: {seconds} s");
    while t.elapsed().as_secs()<seconds{
        let id=(rand(&mut rng)as usize%(entries.len()-1))+1;let e=&entries[id];
        let at=rand(&mut rng)as usize%e.raw.len();let len=(BLOCK+137).min(e.raw.len()-at);
        let pressure=count%128<4;
        let out=read_range(&mut c,e,at,len,pressure).unwrap();
        assert_eq!(out,e.raw[at..at+len]);
        let (p,d)=c.ram_usage();let (pc,dc)=c.ram_capacities();
        assert!(p<=pc&&d<=dc&&pc+dc<=16*MIB);
        if pressure{assert_eq!((pc,dc),(2*MIB,2*MIB));}
        if count%128==16{assert_eq!((pc,dc),(8*MIB,8*MIB));}
        count+=1;bytes+=len as u64;
        if count.is_multiple_of(128){peak=peak.max(rss());}
        if t.elapsed().as_secs()>=next_report{
            println!("Stress progress: {} s / {seconds} s, reads={count}",t.elapsed().as_secs());
            next_report+=10;
        }
    }
    peak=peak.max(rss());
    let stats=c.stats();
    println!("PASS stress reads={count} requested_bytes={bytes} elapsed_s={:.2} peak_sampled_RSS_KiB={peak} source_reads={} packed_hits={} decoded_hits={}",
        t.elapsed().as_secs_f64(),stats.source_reads,stats.packed_ram_hits,stats.decoded_ram_hits);
    println!("ALL PASS: generated fixture; packed SHA256 retained; byte comparison outside timed benchmark; OS file cache may be warm; no console timing claim.");
}
