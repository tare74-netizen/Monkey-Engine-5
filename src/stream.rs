// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded windowed processing of ordinary independently encoded blocks.
//! A reader feeds a bounded queue while workers decode. Each window is
//! verified before delivery. No platform, network or disk-cache integration.
use crate::{decoder::{Decoder,Limits},pipeline::{Block,Error,verified},parallel::BatchError,
    storage::{ReadSource,read_bounded}};
use std::{sync::{mpsc::sync_channel,Arc,Mutex},thread};

#[derive(Debug,Clone,Copy)]
pub struct StreamConfig {
    pub workers:usize,
    pub window_items:usize,
    pub queue_items:usize,
    pub max_input_bytes:usize,
    pub max_output_bytes:usize,
    pub decoder:Limits,
}
/// Consumer receives verified blocks in original order, one window at a time.
/// Earlier windows may have been delivered if a later window fails.
/// Limits bound payload sizes, not allocator or decoder-internal memory.
pub fn stream<S:ReadSource>(
    source:&mut S, blocks:&[Block], c:StreamConfig,
    mut deliver:impl FnMut(Vec<u8>)->Result<(),Error>,
)->Result<(),Error> {
    if c.workers==0 || c.workers>64 || c.window_items==0 || c.queue_items==0
        || c.queue_items>c.window_items { return Err(Error::Budget); }
    for window in blocks.chunks(c.window_items) {
        let mut input=0usize; let mut output=0usize;
        for b in window {
            input=input.checked_add(b.packed_len).ok_or(Error::Budget)?;
            output=output.checked_add(b.decoded_len).ok_or(Error::Budget)?;
            if b.packed_len>c.decoder.max_input || b.decoded_len>c.decoder.max_output
                || input>c.max_input_bytes || output>c.max_output_bytes
                || b.offset.checked_add(u64::try_from(b.packed_len).map_err(|_|Error::Budget)?)
                    .filter(|end|*end<=source.len()).is_none() {
                return Err(Error::Budget);
            }
        }
        let mut result=run_window(source,window,c)?;
        result.sort_unstable_by_key(|r|r.0);
        if result.len()!=window.len() { return Err(Error::Parallel(BatchError::MissingOutput)); }
        // Explicit system audit after the pure decode workers finish.
        // Never deliver a partial failed window.
        if result.iter().enumerate().any(|(i,(index,bytes))|*index!=i||!verified(&window[i],bytes)){
            return Err(Error::Integrity);
        }
        for (_,bytes) in result { deliver(bytes)?; }
    }
    Ok(())
}
fn run_window<S:ReadSource>(
    source:&mut S, window:&[Block], c:StreamConfig
)->Result<Vec<(usize,Vec<u8>)>,Error>{
    thread::scope(|scope|{
        let (tx,rx)=sync_channel::<(usize,Block,Vec<u8>)>(c.queue_items);
        let rx=Arc::new(Mutex::new(rx));
        let mut handles=Vec::new();
        let mut spawn_failed=false;
        for _ in 0..c.workers.min(window.len()) {
            let rx=Arc::clone(&rx);
            let handle=thread::Builder::new().spawn_scoped(scope,move || {
                let mut decoder=Decoder::new(c.decoder);
                let mut results=Vec::new();
                loop {
                    let task=match rx.lock() {
                        Ok(guard)=>guard.recv(),Err(_)=>break,
                    };
                    let Ok((i,b,packed))=task else { break; };
                    let r=(||{
                        let d=decoder.as_mut().map_err(|e|Error::Decode(*e))?;
                        let out=d.decode_owned(b.codec,&packed,b.decoded_len).map_err(Error::Decode)?;
                        Ok((i,out))
                    })();
                    results.push(r);
                }
                results
            });
            match handle{
                Ok(h)=>handles.push(h),
                Err(_)=>{spawn_failed=true;break;}
            }
        }
        drop(rx);
        // Each worker catches processing failures as results and continues
        // draining the bounded queue. No early return before sender closure.
        let mut reader_error=spawn_failed.then_some(Error::Parallel(BatchError::WorkerSpawn));
        for (i,b) in window.iter().enumerate(){
            if reader_error.is_some(){break;}
            match read_bounded(source,b.offset,b.packed_len,c.decoder.max_input) {
                Ok(bytes)=>{
                    if tx.send((i,*b,bytes)).is_err(){
                        reader_error=Some(Error::Parallel(BatchError::MissingOutput));break;
                    }
                }
                Err(e)=>{reader_error=Some(Error::Io(e));break;}
            }
        }
        drop(tx);
        let mut out=Vec::new(); let mut worker_error=None;
        for h in handles{
            match h.join(){
                Ok(results)=>for r in results{
                    match r{Ok(v)=>out.push(v),Err(e)=>{if worker_error.is_none(){worker_error=Some(e);}}}
                },
                Err(_)=>worker_error=Some(Error::Parallel(BatchError::WorkerPanicked)),
            }
        }
        if let Some(e)=reader_error.or(worker_error){return Err(e);}
        Ok(out)
    })
}
#[cfg(test)]
mod tests{
    use super::*;
    use sha2::{Digest,Sha256};
    use crate::{storage::MemorySource,decoder::Codec};
    fn config()->StreamConfig{StreamConfig{workers:3,window_items:4,queue_items:1,
        max_input_bytes:16384,max_output_bytes:16384,
        decoder:Limits{max_input:4096,max_output:4096}}}
    fn raw(offset:u64,data:&[u8])->Block{Block{offset,packed_len:data.len(),decoded_len:data.len(),
        codec:Codec::Raw,decoded_sha256:Sha256::digest(data).into()}}
    #[test] fn ordered_across_windows(){
        let data=b"abcdefghi";let blocks:Vec<_>=data.iter().enumerate()
            .map(|(i,b)|raw(i as u64,std::slice::from_ref(b))).collect();
        let mut out=Vec::new();
        stream(&mut MemorySource(data),&blocks,config(),|b|{out.extend(b);Ok(())}).unwrap();
        assert_eq!(out,data);
    }
    #[test] fn failed_window_not_delivered(){
        let data=b"abcd";let blocks=[raw(0,b"ab"),raw(2,b"xx")];let mut count=0;
        assert!(matches!(stream(&mut MemorySource(data),&blocks,config(),|_|{count+=1;Ok(())}),Err(Error::Integrity)));
        assert_eq!(count,0);
    }
    #[test] fn compressed_roundtrip(){
        let input=vec![42;2048];let packed=zstd::bulk::compress(&input,3).unwrap();
        let b=Block{offset:0,packed_len:packed.len(),decoded_len:input.len(),
            codec:Codec::Zstd,decoded_sha256:Sha256::digest(&input).into()};
        let mut out=Vec::new();
        stream(&mut MemorySource(&packed),&[b],config(),|b|{out=b;Ok(())}).unwrap();
        assert_eq!(out,input);
    }
    #[test] fn standard_lz4_frame_roundtrip(){
        use std::io::Write;
        let input=vec![42;2048];
        let mut encoder=lz4_flex::frame::FrameEncoder::new(Vec::new());
        encoder.write_all(&input).unwrap();
        let packed=encoder.finish().unwrap();
        let b=Block{offset:0,packed_len:packed.len(),decoded_len:input.len(),
            codec:Codec::Lz4Frame,decoded_sha256:Sha256::digest(&input).into()};
        let mut out=Vec::new();
        stream(&mut MemorySource(&packed),&[b],config(),|b|{out=b;Ok(())}).unwrap();
        assert_eq!(out,input);
    }
    #[test] fn delivery_failure_is_returned(){
        let mut calls=0;
        let r=[raw(0,b"a"),raw(1,b"b"),raw(2,b"c")];
        let result=stream(&mut MemorySource(b"abc"),&r,config(),|_|{
            calls+=1;
            Err(Error::Io(std::io::Error::other("consumer stopped")))
        });
        assert!(matches!(result,Err(Error::Io(_))));
        assert_eq!(calls,1);
    }
    #[test] fn invalid_config_and_budget(){
        let mut c=config();c.workers=0;
        assert!(matches!(stream(&mut MemorySource(b"a"),&[],c,|_|Ok(())),Err(Error::Budget)));
        let mut c=config();c.max_output_bytes=1;
        assert!(matches!(stream(&mut MemorySource(b"ab"),&[raw(0,b"ab")],c,|_|Ok(())),Err(Error::Budget)));
    }
}
