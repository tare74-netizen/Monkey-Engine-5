// SPDX-License-Identifier: GPL-3.0-or-later
//! Independent host preparation diagnostic using ordinary generated data.
//! The index is an in-memory test descriptor list, not a new archive format.
//! No console adapter, installation, game data, or persistent cache writes.
use monkey_engine_core::{controller::{Controller,Request},decoder::{Codec,Decoder,Limits},
    disk_cache::key,settings::Settings,source_catalog::{SourceCatalog,SourceKind},
    storage::{MemorySource,ReadSource,read_bounded},source_view::CallbackSource};
use std::{io,time::Instant};

const BLOCK:usize=256*1024;
#[derive(Clone,Copy)]
struct Layout{offset:u64,packed_len:usize,decoded_len:usize,codec:Codec}
fn prepare<S:ReadSource>(source:&mut S,layout:&[Layout],original:&[Vec<u8>])->Result<Vec<Request>,String>{
    if layout.len()!=original.len(){return Err("record count mismatch".into());}
    let mut previous_end=0u64;
    let mut out=Vec::with_capacity(layout.len());
    let mut decoder=Decoder::new(Limits{max_input:BLOCK,max_output:BLOCK}).map_err(|e|format!("{e:?}"))?;
    for (r,expected) in layout.iter().zip(original){
        if r.offset<previous_end||r.packed_len==0||r.decoded_len==0||
            r.packed_len>BLOCK||r.decoded_len>BLOCK||r.decoded_len!=expected.len(){
            return Err("invalid or overlapping layout".into());
        }
        let end=r.offset.checked_add(r.packed_len as u64).ok_or("offset overflow")?;
        if end>source.len(){return Err("truncated source".into());}
        let input=read_bounded(source,r.offset,r.packed_len,BLOCK).map_err(|e|e.to_string())?;
        let mut decoded=vec![0;r.decoded_len];
        decoder.decode_into(r.codec,&input,&mut decoded).map_err(|e|format!("{e:?}"))?;
        if decoded!=*expected{return Err("original data mismatch".into());}
        out.push(Request{offset:r.offset,packed_len:r.packed_len,decoded_len:r.decoded_len,codec:r.codec,
            packed_sha256:key(&input),decoded_sha256:key(expected)});
        previous_end=end;
    }
    Ok(out)
}
fn main(){
    let mut original=Vec::new();let mut packed=Vec::new();let mut layout=Vec::new();
    for i in 0..96usize{
        let n=if i==95{1031}else{BLOCK};
        let raw:Vec<u8>=(0..n).map(|j|((i+j*17+j/37)%251)as u8).collect();
        let codec=match i%3{0=>Codec::Raw,1=>Codec::Zstd,_=>Codec::Lz4Block};
        let bytes=match codec{Codec::Raw=>raw.clone(),Codec::Zstd=>zstd::bulk::compress(&raw,3).unwrap(),
            Codec::Lz4Block=>lz4_flex::block::compress(&raw),
            Codec::Lz4Frame=>{
                use std::io::Write;
                let mut encoder=lz4_flex::frame::FrameEncoder::new(Vec::new());
                encoder.write_all(&raw).unwrap();
                encoder.finish().unwrap()
            }};
        layout.push(Layout{offset:packed.len()as u64,packed_len:bytes.len(),decoded_len:raw.len(),codec});
        packed.extend_from_slice(&bytes);original.push(raw);
    }
    let start=Instant::now();
    let index=prepare(&mut MemorySource(&packed),&layout,&original).unwrap();
    println!("PASS index preparation: records={} elapsed={:.3} ms",index.len(),start.elapsed().as_secs_f64()*1000.);
    let start=Instant::now();
    let rebuilt=prepare(&mut MemorySource(&packed),&layout,&original).unwrap();
    assert!(index.iter().zip(&rebuilt).all(|(a,b)|a.offset==b.offset&&a.packed_len==b.packed_len&&
        a.decoded_len==b.decoded_len&&a.codec==b.codec&&a.packed_sha256==b.packed_sha256&&a.decoded_sha256==b.decoded_sha256));
    println!("PASS deterministic rebuild: {:.3} ms",start.elapsed().as_secs_f64()*1000.);
    let mut damaged=packed.clone();damaged[0]^=1;
    let mut sources=SourceCatalog::new(4);
    sources.register("local".into(),SourceKind::Local,MemorySource(&packed)).unwrap();
    sources.register("alternate".into(),SourceKind::External,MemorySource(&packed)).unwrap();
    sources.register("damaged".into(),SourceKind::Local,MemorySource(&damaged)).unwrap();
    sources.register("timeout".into(),SourceKind::External,CallbackSource::new(packed.len()as u64,
        |_:u64,_:&mut[u8]|Err(io::Error::new(io::ErrorKind::TimedOut,"simulated timeout")))).unwrap();
    let mut c=Controller::new(Settings::default(),sources,None).unwrap();
    for source in ["local","alternate"]{
        let start=Instant::now();
        for (r,expected) in index.chunks(8).zip(original.chunks(8)){
            let output=c.read_batch(source,r,false).unwrap();
            assert!(output.iter().zip(expected).all(|(a,b)|a.as_slice()==b.as_slice()));
        }
        println!("PASS prepared index + engine: {source}, {:.3} ms",start.elapsed().as_secs_f64()*1000.);
    }
    assert!(c.read_batch("missing",&index[..1],false).is_err());
    assert!(c.read_batch("damaged",&index[..1],false).is_err());
    assert!(c.read_batch("timeout",&index[..1],false).is_err());
    assert_eq!(c.read_batch("local",&index[..1],false).unwrap()[0].as_slice(),original[0].as_slice());
    println!("PASS missing source, wrong bytes, timeout, subsequent valid read");
    assert!(prepare(&mut MemorySource(&packed[..packed.len()-1]),&layout,&original).is_err());
    assert!(prepare(&mut MemorySource(&damaged),&layout,&original).is_err());
    let mut bad=layout.clone();bad[1].offset=0;
    assert!(prepare(&mut MemorySource(&packed),&bad,&original).is_err());
    bad=layout.clone();bad[0].offset=u64::MAX;
    assert!(prepare(&mut MemorySource(&packed),&bad,&original).is_err());
    bad=layout.clone();bad[0].decoded_len=BLOCK+1;
    assert!(prepare(&mut MemorySource(&packed),&bad,&original).is_err());
    assert!(prepare(&mut MemorySource(&packed),&layout[..1],&original).is_err());
    println!("PASS truncated source, wrong data, overlapping range, overflow, oversized record, count mismatch");
    assert!(prepare(&mut MemorySource(b""),&[],&[]).unwrap().is_empty());
    let high=(1u64<<32)+123;
    let mut virtual_source=CallbackSource::new(high+3,move |offset:u64,b:&mut[u8]|{
        if offset!=high||b.len()!=3{return Err(io::Error::new(io::ErrorKind::InvalidInput,"unexpected range"));}
        b.copy_from_slice(b"abc");Ok(())
    });
    let large=prepare(&mut virtual_source,&[Layout{offset:high,packed_len:3,decoded_len:3,codec:Codec::Raw}],&[b"abc".to_vec()]).unwrap();
    assert_eq!(large[0].offset,high);
    println!("PASS empty index and 64-bit offset above 4 GiB (simulated source)");
    println!("ALL PASS: test descriptors only, no legacy archive parser, persistent index, network transport or console integration.");
}
