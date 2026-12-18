// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded overlapping host reads and verified decoding with the existing persistent pool.
//! At most one prepared window is queued; producer, queue and consumer can each
//! hold one window. Earlier verified windows may be delivered before a later error.
use crate::{controller::{Error,Request},disk_cache::key,storage::{ReadSource,read_bounded},
    worker_pool::{Job,PoolConfig,PoolError,SharedBytes,WorkerPool}};
use std::{io,sync::{Arc,mpsc::sync_channel},thread,time::Instant};

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub(crate) enum ReadOrigin{Source,PackedRam,Memory,Disk}
#[derive(Debug,Clone,Copy)]
pub(crate) struct ReadObservation{
    pub key:crate::disk_cache::Key,
    pub decoded:crate::disk_cache::Key,
    pub wait_us:u64,
    pub bytes:usize,
    pub origin:ReadOrigin,
    pub cache_error:Option<io::ErrorKind>,
}
/// Ordinary source read with caller-supplied independent digest.
pub(crate) fn read_verified<S:ReadSource+?Sized>(source:&mut S,r:&Request,max:usize)
    ->Result<(SharedBytes,ReadObservation),Error>{
    let start=Instant::now();
    let bytes=read_bounded(source,r.offset,r.packed_len,max)?;
    let wait_us=start.elapsed().as_micros().min(u64::MAX as u128)as u64;
    if key(&bytes)!=r.packed_sha256{return Err(Error::Integrity);}
    Ok((Arc::new(bytes),ReadObservation{key:r.packed_sha256,decoded:r.decoded_sha256,wait_us,bytes:r.packed_len,
        origin:ReadOrigin::Source,cache_error:None}))
}
type Prepared=(Vec<Job>,Vec<ReadObservation>);
/// Select a contiguous window by both item and byte budgets. Requests carry
/// independently supplied digests. No reads or allocations are performed here.
pub(crate) fn window_prefix(requests:&[Request],c:PoolConfig,items:usize)->Result<usize,Error>{
    if items==0||items>c.max_jobs{return Err(Error::Budget);}
    let mut input=0usize;let mut output=0usize;
    let mut count=0usize;
    for r in requests.iter().take(items){
        if r.packed_len>c.decoder.max_input||r.decoded_len>c.decoder.max_output
            ||r.packed_len>c.max_input_bytes||r.decoded_len>c.max_output_bytes
            ||r.offset.checked_add(u64::try_from(r.packed_len).map_err(|_|Error::Budget)?).is_none(){
            if count==0{return Err(Error::Budget);}
            break;
        }
        let Some(next_input)=input.checked_add(r.packed_len)else{break;};
        let Some(next_output)=output.checked_add(r.decoded_len)else{break;};
        if next_input>c.max_input_bytes||next_output>c.max_output_bytes{break;}
        input=next_input;output=next_output;count+=1;
    }
    if count==0&&!requests.is_empty(){return Err(Error::Budget);}
    Ok(count)
}
fn prepare(length:u64,window:&[Request],c:PoolConfig,
    read:&mut impl FnMut(&Request)->Result<(SharedBytes,ReadObservation),Error>)->Result<Prepared,Error>{
    let mut input=0usize;let mut output=0usize;
    for r in window{
        input=input.checked_add(r.packed_len).ok_or(Error::Budget)?;
        output=output.checked_add(r.decoded_len).ok_or(Error::Budget)?;
        if r.packed_len>c.decoder.max_input || r.decoded_len>c.decoder.max_output ||
            input>c.max_input_bytes || output>c.max_output_bytes ||
            r.offset.checked_add(u64::try_from(r.packed_len).map_err(|_|Error::Budget)?)
                .filter(|end|*end<=length).is_none(){
            return Err(Error::Budget);
        }
    }
    let mut jobs=Vec::with_capacity(window.len());
    let mut observations=Vec::with_capacity(window.len());
    for r in window{
        let (bytes,observation)=read(r)?;
        if bytes.len()!=r.packed_len||observation.bytes!=r.packed_len
            ||observation.key!=r.packed_sha256{return Err(Error::Integrity);}
        observations.push(observation);
        jobs.push(Job{codec:r.codec,packed:bytes,decoded_len:r.decoded_len});
    }
    Ok((jobs,observations))
}
pub fn stream<S:ReadSource+Send>(
    source:&mut S,requests:&[Request],config:PoolConfig,window_items:usize,workers:usize,
    deliver:impl FnMut(SharedBytes)->io::Result<()>,
)->Result<(),Error>{
    if window_items==0 || window_items>config.max_jobs || workers==0 || workers>config.max_workers{
        return Err(Error::Budget);
    }
    let mut pool=WorkerPool::new(config)?;
    stream_with(source,requests,config,window_items,|jobs,_,_|pool.execute(jobs,workers).map_err(Error::from),deliver)
}
/// Host-only producer/consumer pipeline with caller-owned execution context.
/// The consumer may reuse a persistent pool across separate stream calls.
pub(crate) fn stream_with<S:ReadSource+Send>(
    source:&mut S,requests:&[Request],config:PoolConfig,window_items:usize,
    execute:impl FnMut(Vec<Job>,u64,&[ReadObservation])->Result<Vec<SharedBytes>,Error>,
    deliver:impl FnMut(SharedBytes)->io::Result<()>,
)->Result<(),Error>{
    let length=source.len();
    stream_with_reader(length,requests,config,window_items,
        |r|read_verified(source,r,config.decoder.max_input),execute,deliver)
}
/// The producer owns its ordinary-data read/cache context. At most one
/// prepared window is queued; verified cache lookups can replace source I/O.
pub(crate) fn stream_with_reader(
    length:u64,requests:&[Request],config:PoolConfig,window_items:usize,
    mut read:impl FnMut(&Request)->Result<(SharedBytes,ReadObservation),Error>+Send,
    mut execute:impl FnMut(Vec<Job>,u64,&[ReadObservation])->Result<Vec<SharedBytes>,Error>,
    mut deliver:impl FnMut(SharedBytes)->io::Result<()>,
)->Result<(),Error>{
    if window_items==0 || window_items>config.max_jobs{return Err(Error::Budget);}
    if requests.is_empty(){return Ok(());}
    thread::scope(|scope|{
        let (tx,rx)=sync_channel::<Result<(Prepared,u64),Error>>(1);
        let reader=thread::Builder::new().name("host-reader".into()).spawn_scoped(scope,move||{
            let mut remaining=requests;
            while !remaining.is_empty(){
                let n=match window_prefix(remaining,config,window_items){
                    Ok(n)=>n,
                    Err(e)=>{let _=tx.send(Err(e));break;}
                };
                let (window,rest)=remaining.split_at(n);
                let start=Instant::now();
                let result=prepare(length,window,config,&mut read).map(|jobs|(jobs,start.elapsed().as_micros().min(u64::MAX as u128) as u64));
                let failed=result.is_err();
                if tx.send(result).is_err()||failed{break;}
                remaining=rest;
            }
        }).map_err(|_|Error::Pool(PoolError::Spawn))?;
        let result=(||->Result<(),Error>{
            for batch in &rx{
                let ((jobs,observations),io_us)=batch?;
                let expected:Vec<usize>=jobs.iter().map(|j|j.decoded_len).collect();
                let decoded=execute(jobs,io_us,&observations)?;
                if decoded.len()!=expected.len()||decoded.iter().zip(&expected).any(|(b,n)|b.len()!=*n){
                    return Err(Error::Pool(PoolError::Worker));
                }
                for bytes in decoded{deliver(bytes)?;}
            }
            Ok(())
        })();
        drop(rx);
        let joined=reader.join();
        result?;
        joined.map_err(|_|Error::Pool(PoolError::Worker))?;
        Ok(())
    })
}
#[cfg(test)]
mod tests{
    use super::*;
    use crate::{decoder::{Codec,Limits},storage::MemorySource};
    fn config()->PoolConfig{PoolConfig{max_workers:2,max_jobs:4,max_input_bytes:4096,max_output_bytes:4096,
        decoder:Limits{max_input:1024,max_output:1024}}}
    fn raw(offset:u64,b:&[u8])->Request{Request{offset,packed_len:b.len(),decoded_len:b.len(),codec:Codec::Raw,
        packed_sha256:key(b),decoded_sha256:key(b)}}
    #[test] fn byte_budget_splits_ordered_windows(){
        let mut c=config();c.max_input_bytes=5;c.max_output_bytes=5;
        let requests=[raw(0,b"abc"),raw(3,b"def"),raw(6,b"ghi")];
        assert_eq!(window_prefix(&requests,c,4).unwrap(),1);
        let mut sizes=Vec::new();let mut result=Vec::new();
        stream_with(&mut MemorySource(b"abcdefghi"),&requests,c,4,|jobs,_,_|{
            sizes.push(jobs.len());
            Ok(jobs.into_iter().map(|j|j.packed).collect())
        },|bytes|{result.extend_from_slice(bytes.as_slice());Ok(())}).unwrap();
        assert_eq!(sizes,vec![1,1,1]);
        assert_eq!(result,b"abcdefghi");
        assert!(window_prefix(&requests,PoolConfig{max_output_bytes:2,..c},4).is_err());
    }
    #[test] fn persistent_windows_ordered(){
        let input=b"abcdefghij";let r:Vec<_>=input.iter().enumerate().map(|(i,b)|raw(i as u64,std::slice::from_ref(b))).collect();
        let mut out=Vec::new();
        stream(&mut MemorySource(input),&r,config(),3,2,|b|{out.extend_from_slice(b.as_slice());Ok(())}).unwrap();
        assert_eq!(out,input);
    }
    #[test] fn rejected_window_not_delivered(){
        let mut out=Vec::new();
        let r=[raw(0,b"a"),raw(1,b"b"),raw(2,b"X"),raw(3,b"d")];
        assert!(matches!(stream(&mut MemorySource(b"abcd"),&r,config(),2,2,|b|{
            out.extend_from_slice(b.as_slice());Ok(())}),Err(Error::Integrity)));
        assert_eq!(out,b"ab");
    }
    #[test] fn malformed_executor_result_not_delivered(){
        let r=[raw(0,b"a"),raw(1,b"b")];
        let mut delivered=0;
        for output in [vec![Arc::new(vec![b'a'])],vec![Arc::new(vec![b'a']),Arc::new(vec![b'b',b'c'])]]{
            let result=stream_with(&mut MemorySource(b"ab"),&r,config(),2,
                |_,_,_|Ok(output.clone()),|_|{delivered+=1;Ok(())});
            assert!(matches!(result,Err(Error::Pool(PoolError::Worker))));
        }
        assert_eq!(delivered,0);
    }
    #[test] fn consumer_error_stops_reader(){
        let r=vec![raw(0,b"a");32];
        assert!(stream(&mut MemorySource(b"a"),&r,config(),2,2,|_|Err(io::Error::other("stop"))).is_err());
    }
}
