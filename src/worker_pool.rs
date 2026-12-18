// SPDX-License-Identifier: GPL-3.0-or-later
//! Persistent, bounded workers for independently encoded ordinary data.
//! Each worker owns a decoder for its lifetime. No platform-specific calls.
use crate::{adaptive::{AdaptiveWorkers,Observation},decoder::{Codec,Decoder,DecodeError,Limits}};
use std::{sync::{Arc,mpsc::{self,SyncSender}},thread::{self,JoinHandle},time::Instant};

pub type SharedBytes = Arc<Vec<u8>>;
/// A bounded decode job containing already admitted immutable input.
#[derive(Clone)]
pub struct Job {
    pub codec: Codec,
    pub packed: SharedBytes,
    pub decoded_len: usize,
}
#[derive(Debug,Clone,Copy)]
pub struct PoolConfig {
    pub max_workers: usize,
    pub max_jobs: usize,
    pub max_input_bytes: usize,
    pub max_output_bytes: usize,
    pub decoder: Limits,
}
#[derive(Debug,PartialEq,Eq)]
pub enum PoolError { Budget, Spawn, Worker, Decode(DecodeError) }
impl std::fmt::Display for PoolError{
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{
        match self{
            Self::Budget=>f.write_str("worker pool budget exceeded"),
            Self::Spawn=>f.write_str("worker creation failed"),
            Self::Worker=>f.write_str("worker unavailable or output missing"),
            Self::Decode(e)=>write!(f,"worker decoding failed: {e}"),
        }
    }
}
impl std::error::Error for PoolError{
    fn source(&self)->Option<&(dyn std::error::Error+'static)>{
        match self{Self::Decode(e)=>Some(e),_=>None}
    }
}
type ResultItem = Result<(usize,SharedBytes),PoolError>;
struct Batch {
    jobs: Vec<(usize,Job)>,
    reply: mpsc::Sender<ResultItem>,
}
pub struct WorkerPool {
    config: PoolConfig,
    workers: Vec<SyncSender<Batch>>,
    handles: Vec<JoinHandle<()>>,
    broken: bool,
}
impl WorkerPool {
    pub fn new(config: PoolConfig) -> Result<Self,PoolError> {
        if config.max_workers==0 || config.max_workers>64 || config.max_jobs==0 {
            return Err(PoolError::Budget);
        }
        let mut pool=Self{config,workers:Vec::new(),handles:Vec::new(),broken:false};
        for id in 0..config.max_workers {
            let (tx,rx)=mpsc::sync_channel::<Batch>(1);
            let limits=config.decoder;
            let handle=thread::Builder::new().name(format!("decode-{id}")).spawn(move || {
                let mut decoder=Decoder::new(limits);
                while let Ok(batch)=rx.recv() {
                    for (index,job) in batch.jobs {
                        let result=(|| {
                            let d=decoder.as_mut().map_err(|e|PoolError::Decode(*e))?;
                            let bytes=d.decode_owned(job.codec,job.packed.as_slice(),job.decoded_len)
                                .map_err(PoolError::Decode)?;
                            Ok((index,Arc::new(bytes)))
                        })();
                        if batch.reply.send(result).is_err(){break;}
                    }
                }
            }).map_err(|_|PoolError::Spawn)?;
            pool.workers.push(tx); pool.handles.push(handle);
        }
        Ok(pool)
    }
    pub fn max_workers(&self)->usize { self.config.max_workers }
    /// Only one batch may be in flight per pool. Errors never publish partial results.
    /// Payload budgets do not count allocator overhead or caller-retained shared buffers.
    pub fn execute(&mut self,jobs:Vec<Job>,active:usize)->Result<Vec<SharedBytes>,PoolError> {
        if self.broken {return Err(PoolError::Worker);}
        if active==0 || active>self.config.max_workers || jobs.len()>self.config.max_jobs {
            return Err(PoolError::Budget);
        }
        let mut input=0usize; let mut output=0usize;
        for job in &jobs {
            let (len,capacity,decoded_len)=(job.packed.len(),job.packed.capacity(),job.decoded_len);
            input=input.checked_add(capacity).ok_or(PoolError::Budget)?;
            output=output.checked_add(decoded_len).ok_or(PoolError::Budget)?;
            if len>self.config.decoder.max_input ||
                decoded_len>self.config.decoder.max_output ||
                input>self.config.max_input_bytes || output>self.config.max_output_bytes {
                return Err(PoolError::Budget);
            }
        }
        let count=jobs.len();
        if count==0 {return Ok(Vec::new());}
        let active=active.min(count);
        let mut groups:Vec<Vec<(usize,Job)>>=(0..active).map(|_|Vec::new()).collect();
        for (i,job) in jobs.into_iter().enumerate(){groups[i%active].push((i,job));}
        let (tx,rx)=mpsc::channel();
        for (i,jobs) in groups.into_iter().enumerate(){
            if self.workers[i].send(Batch{jobs,reply:tx.clone()}).is_err(){
                drop(rx);
                self.broken=true;
                self.stop_workers();
                return Err(PoolError::Worker);
            }
        }
        drop(tx);
        let mut out:Vec<Option<SharedBytes>>=(0..count).map(|_|None).collect();
        let mut failure=None;
        for _ in 0..count {
            match rx.recv() {
                Ok(Ok((i,bytes)))=>out[i]=Some(bytes),
                Ok(Err(e))=>if failure.is_none(){failure=Some(e);},
                Err(_)=>{
                    self.broken=true;
                    self.stop_workers();
                    return Err(PoolError::Worker);
                }
            }
        }
        if let Some(e)=failure{return Err(e);}
        out.into_iter().map(|b|b.ok_or(PoolError::Worker)).collect()
    }
    /// Close all job channels before joining workers. This also handles a
    /// partially constructed pool and a pool that has become unusable.
    fn stop_workers(&mut self){
        self.workers.clear();
        for handle in self.handles.drain(..){let _=handle.join();}
    }
}
impl Drop for WorkerPool {
    fn drop(&mut self){
        self.stop_workers();
    }
}

pub struct AdaptivePool { pool:WorkerPool, sizing:AdaptiveWorkers }
impl AdaptivePool {
    pub fn new(config:PoolConfig,min:usize,initial:usize)->Result<Self,PoolError>{
        let sizing=AdaptiveWorkers::new(min,config.max_workers,initial).ok_or(PoolError::Budget)?;
        Ok(Self{pool:WorkerPool::new(config)?,sizing})
    }
    pub fn workers(&self)->usize{self.sizing.current()}
    /// Caller supplies measured upstream I/O time and resource-pressure state.
    /// Measured batch wall time includes scheduling and decoding only.
    pub fn execute(&mut self,jobs:Vec<Job>,io_us:u64,pressure:bool)->Result<Vec<SharedBytes>,PoolError>{
        let queued=jobs.len();
        self.execute_measured(queued,io_us,pressure,|pool,active|pool.execute(jobs,active))
    }
    fn execute_measured(&mut self,queued:usize,io_us:u64,pressure:bool,
        run:impl FnOnce(&mut WorkerPool,usize)->Result<Vec<SharedBytes>,PoolError>)
        ->Result<Vec<SharedBytes>,PoolError>{
        if pressure {
            self.sizing.observe(Observation{queued:0,decode_us:0,io_us,resource_pressure:true});
        }
        let start=Instant::now();
        let active=self.sizing.current();
        let out=match run(&mut self.pool,active){
            Ok(out)=>out,
            Err(e)=>{self.sizing.reset_evidence();return Err(e);}
        };
        let decode_us=start.elapsed().as_micros().min(u64::MAX as u128) as u64;
        // No decoder work: cache-only batches are not evidence of a bottleneck.
        if !pressure && queued != 0 {
            self.sizing.observe(Observation{queued,decode_us,io_us,resource_pressure:false});
        }
        Ok(out)
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    fn config()->PoolConfig{PoolConfig{max_workers:4,max_jobs:16,max_input_bytes:65536,
        max_output_bytes:65536,decoder:Limits{max_input:4096,max_output:4096}}}
    fn raw(n:u8)->Job{
        let bytes=Arc::new(vec![n;1024]);
        Job{codec:Codec::Raw,decoded_len:bytes.len(),packed:bytes}
    }
    #[test] fn repeated_batches_ordered(){
        let mut p=WorkerPool::new(config()).unwrap();
        for n in 0..128 {
            let out=p.execute((0..8).map(|i|raw((n+i) as u8)).collect(),1+n%4).unwrap();
            for(i,b)in out.iter().enumerate(){assert_eq!(b[0],(n+i)as u8);}
        }
    }
    #[test] fn wrong_size_then_recovery(){
        let mut p=WorkerPool::new(config()).unwrap();let mut b=raw(2);b.decoded_len=1023;
        assert_eq!(p.execute(vec![raw(1),b],2).unwrap_err(),PoolError::Decode(DecodeError::SizeMismatch));
        assert_eq!(p.execute(vec![raw(3)],1).unwrap()[0][0],3);
    }
    #[test] fn malformed_frame_then_recovery(){
        let mut p=WorkerPool::new(config()).unwrap();let mut b=raw(1);b.codec=Codec::Zstd;
        assert!(matches!(p.execute(vec![b],1),Err(PoolError::Decode(_))));
        assert!(p.execute(vec![raw(2)],1).is_ok());
    }
    #[test] fn compressed_and_raw(){
        let mut p=WorkerPool::new(config()).unwrap();let mut b=raw(7);
        b.packed=Arc::new(zstd::bulk::compress(b.packed.as_slice(),3).unwrap());b.codec=Codec::Zstd;
        assert_eq!(p.execute(vec![b,raw(8)],2).unwrap()[0].as_slice(),&[7;1024]);
    }
    #[test] fn standard_lz4_frame_in_mixed_batch(){
        use std::io::Write;
        let mut p=WorkerPool::new(config()).unwrap();
        let mut frame=raw(9);
        let mut encoder=lz4_flex::frame::FrameEncoder::new(Vec::new());
        encoder.write_all(frame.packed.as_slice()).unwrap();
        frame.packed=Arc::new(encoder.finish().unwrap());
        frame.codec=Codec::Lz4Frame;
        let out=p.execute(vec![raw(7),frame,raw(8)],3).unwrap();
        assert_eq!(out.len(),3);
        for (bytes,expected) in out.iter().zip([7,9,8]){
            assert_eq!(bytes.as_slice(),&[expected;1024]);
        }
    }
    #[test] fn budget(){
        let mut p=WorkerPool::new(config()).unwrap();
        assert_eq!(p.execute(vec![raw(0);17],4).unwrap_err(),PoolError::Budget);
        assert_eq!(p.execute(vec![raw(0)],0).unwrap_err(),PoolError::Budget);
        assert!(p.execute(vec![],1).unwrap().is_empty());
    }
    #[test] fn adaptive_pressure(){
        let mut p=AdaptivePool::new(config(),1,4).unwrap();
        for expected in [3,2,1,1] {
            p.execute(vec![raw(1)],0,true).unwrap();assert_eq!(p.workers(),expected);
        }
    }
}
