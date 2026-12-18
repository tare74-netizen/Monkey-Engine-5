// SPDX-License-Identifier: GPL-3.0-or-later
//! Ordinary local ZSTD dataset reader. Caller supplies an immutable local file
//! of independent checksum-bearing frames and a logical name catalogue.
//! No archive-format parser, filesystem mounting, remote I/O or platform hooks.
use crate::{local_zstd_reader::{FrameRange,LocalBlock,LocalEncoding,LocalZstdReader},memory_cache::MemoryCache,
    path_index::{FileEntry,PathIndex},multipart_source::MultipartSource,storage::ReadSource};
use std::{io,path::{Path,PathBuf},sync::{Arc,mpsc},thread::{self,JoinHandle}};
const MAX_WORKERS:usize=4;
const MAX_BATCH:usize=32;
const MAX_BLOCK:usize=256*1024;
type Reply=mpsc::Sender<(usize,io::Result<Vec<u8>>)>;
type Job=(usize,LocalBlock,Reply);
fn invalid(s:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidInput,s)}
fn failed(s:&str)->io::Error{io::Error::other(s)}
pub struct Dataset {
    pub name:String,
    pub frames:Vec<FrameRange>,
}
/// Caller-provided catalogue for ordinary local data, not a legacy archive parser.
pub struct MixedDataset {
    pub name:String,
    pub blocks:Vec<LocalBlock>,
}
#[derive(Debug,Default,Clone,Copy)]
pub struct LocalStats {
    pub frame_reads:u64,
    pub cache_hits:u64,
    pub delivered_bytes:u64,
}
struct Workers {
    senders:Vec<mpsc::SyncSender<Job>>,
    handles:Vec<JoinHandle<()>>,
}
impl Workers{
    fn new(paths:&[PathBuf],n:usize)->io::Result<Self>{
        let mut pool=Self{senders:Vec::new(),handles:Vec::new()};
        for _ in 0..n{
            let mut reader=LocalZstdReader::open_parts(paths,MAX_BLOCK+4096)?;
            let (tx,rx)=mpsc::sync_channel::<Job>(MAX_BATCH);
            let handle=thread::Builder::new().name("local-zstd".into()).spawn(move||{
                while let Ok((i,range,reply))=rx.recv(){
                    let _=reply.send((i,reader.read_block(range)));
                }
            })?;
            pool.senders.push(tx);pool.handles.push(handle);
        }
        Ok(pool)
    }
}
impl Drop for Workers{
    fn drop(&mut self){
        self.senders.clear();
        for h in self.handles.drain(..){let _=h.join();}
    }
}
pub struct LocalCollection{
    index:PathIndex,
    datasets:Vec<MixedDataset>,
    workers:Workers,
    cache:MemoryCache<(usize,usize)>,
    cache_target:usize,
    active:usize,
    quiet:u8,
    stats:LocalStats,
}
impl LocalCollection{
    /// The local file and catalogue must remain immutable for this instance's
    /// lifetime. Drop and reopen the collection after any source modification.
    pub fn open(path:&Path,datasets:Vec<Dataset>,workers:usize,cache_bytes:usize)->io::Result<Self>{
        Self::open_parts(&[path.to_path_buf()],datasets,workers,cache_bytes)
    }
    /// A caller-provided catalogue over concatenated immutable ordinary files.
    /// Frame offsets are relative to the concatenated byte stream.
    pub fn open_parts(paths:&[PathBuf],datasets:Vec<Dataset>,workers:usize,cache_bytes:usize)->io::Result<Self>{
        let mixed=datasets.into_iter().map(|d|MixedDataset{name:d.name,blocks:d.frames.into_iter().map(LocalBlock::from).collect()}).collect();
        Self::open_mixed_parts(paths,mixed,workers,cache_bytes)
    }
    pub fn open_mixed_parts(paths:&[PathBuf],datasets:Vec<MixedDataset>,workers:usize,cache_bytes:usize)->io::Result<Self>{
        if !(1..=MAX_WORKERS).contains(&workers)||cache_bytes>128*1024*1024||datasets.len()>100_000{
            return Err(invalid("collection limits"));
        }
        let size=MultipartSource::open(paths)?.len();
        let mut index=PathIndex::new(1_000_000);
        let mut total=0usize;
        for (id,d) in datasets.iter().enumerate(){
            total=total.checked_add(d.blocks.len()).ok_or_else(||invalid("frame count"))?;
            if total>1_000_000{return Err(invalid("frame count"));}
            let mut len=0u64;
            for (i,block) in d.blocks.iter().enumerate(){
                let f=block.range;
                let codec_valid=match block.encoding{
                    LocalEncoding::Zstd=>f.packed_len>=9,
                    LocalEncoding::RawCrc32(_)=>f.packed_len==f.decoded_len,
                    LocalEncoding::Lz4Crc32(_)=>f.packed_len>0,
                    LocalEncoding::Lz4FrameCrc32(_)=>f.packed_len>=7,
                };
                if f.decoded_len==0||f.decoded_len>MAX_BLOCK||
                    (i+1<d.blocks.len()&&f.decoded_len!=MAX_BLOCK)||
                    !codec_valid||f.packed_len>MAX_BLOCK+4096||
                    f.offset.checked_add(f.packed_len as u64).is_none_or(|end|end>size){
                    return Err(invalid("frame range"));
                }
                len=len.checked_add(f.decoded_len as u64).ok_or_else(||invalid("dataset size"))?;
            }
            index.insert(&d.name,FileEntry{id,length:len}).map_err(|_|invalid("dataset name or conflict"))?;
        }
        Ok(Self{index,datasets,workers:Workers::new(paths,workers)?,
            cache:MemoryCache::new(cache_bytes,4096),cache_target:cache_bytes,
            active:workers,quiet:0,stats:LocalStats::default()})
    }
    pub fn entry(&self,name:&str)->Option<FileEntry>{self.index.file(name)}
    /// Bounded metadata enumeration without reopening input files.
    pub fn files_page(&self,after:Option<&str>,limit:usize)
        ->Result<Vec<(&str,FileEntry)>,crate::path_index::IndexError>{
        self.index.files_page(after,limit)
    }
    pub fn children(&self,name:&str)->Option<impl Iterator<Item=&str>>{self.index.children(name)}
    pub fn stats(&self)->LocalStats{self.stats}
    pub fn cache_usage(&self)->(usize,usize){(self.cache.used_bytes(),self.cache.capacity())}
    pub fn active_workers(&self)->usize{self.active}
    pub fn clear_cache(&mut self){self.cache.clear();}
    /// Explicit caller-supplied resource pressure. No OS polling. Restore
    /// gradually after quiet requests; no inferred CPU or disk timing.
    pub fn pressure(&mut self,pressure:bool){
        if pressure{
            self.active=1;self.quiet=0;self.cache.resize(self.cache_target/4);
        }else if self.active<self.workers.senders.len()||self.cache.capacity()<self.cache_target{
            self.quiet=self.quiet.saturating_add(1);
            if self.quiet>=8{
                self.active=(self.active+1).min(self.workers.senders.len());
                self.cache.resize(self.cache_target);self.quiet=0;
            }
        }
    }
    /// Read a bounded byte range from a named ordinary dataset. Cache keys
    /// are private to this immutable collection, not content identity hashes.
    pub fn read(&mut self,name:&str,offset:u64,len:usize)->io::Result<Vec<u8>>{
        let e=self.index.file(name).ok_or_else(||io::Error::new(io::ErrorKind::NotFound,"dataset"))?;
        let end=offset.checked_add(len as u64).filter(|v|*v<=e.length).ok_or_else(||invalid("dataset range"))?;
        if len==0{return Ok(Vec::new());}
        if len>MAX_BLOCK*(MAX_BATCH-1){return Err(invalid("read budget"));}
        let first=(offset/MAX_BLOCK as u64)as usize;
        let last=((end-1)/MAX_BLOCK as u64)as usize;
        let count=last-first+1;
        if count>MAX_BATCH{return Err(invalid("batch budget"));}
        let mut ordered:Vec<Option<Arc<Vec<u8>>>>=vec![None;count];
        let (reply,rx)=mpsc::channel();
        let mut pending=0usize;
        for (slot,out) in ordered.iter_mut().enumerate(){
            let block=first+slot;
            if let Some(b)=self.cache.get_shared(&(e.id,block)){
                *out=Some(b);self.stats.cache_hits=self.stats.cache_hits.saturating_add(1);
            }else{
                let frame=self.datasets[e.id].blocks[block];
                self.workers.senders[pending%self.active].send((slot,frame,reply.clone())).map_err(|_|failed("worker unavailable"))?;
                pending+=1;
            }
        }
        drop(reply);
        let mut error=None;
        for _ in 0..pending{
            let (slot,result)=rx.recv().map_err(|_|failed("worker reply"))?;
            match result{
                Ok(b)=>{ordered[slot]=Some(Arc::new(b));self.stats.frame_reads=self.stats.frame_reads.saturating_add(1);},
                Err(e)=>if error.is_none(){error=Some(e);},
            }
        }
        if let Some(e)=error{return Err(e);}
        let mut output=Vec::with_capacity(len);
        for (slot,b) in ordered.into_iter().enumerate(){
            let b=b.ok_or_else(||failed("missing decoded frame"))?;
            let base=(first+slot)as u64*MAX_BLOCK as u64;
            let lo=offset.saturating_sub(base)as usize;
            let hi=(end-base).min(b.len()as u64)as usize;
            output.extend_from_slice(b.get(lo..hi).ok_or_else(||failed("decoded range"))?);
            self.cache.insert_shared((e.id,first+slot),b);
        }
        if output.len()!=len{return Err(failed("decoded length"));}
        self.stats.delivered_bytes=self.stats.delivered_bytes.saturating_add(len as u64);
        Ok(output)
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use std::{fs::{self,OpenOptions},io::Write,path::PathBuf,sync::atomic::{AtomicU64,Ordering}};
    static NEXT:AtomicU64=AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Drop for Temp{fn drop(&mut self){let _=fs::remove_file(&self.0);}}
    fn fixture()->(Temp,Vec<Dataset>,Vec<u8>){
        let p=std::env::temp_dir().join(format!("monkey-collection-{}-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
            NEXT.fetch_add(1,Ordering::Relaxed)));
        let mut f=OpenOptions::new().create_new(true).write(true).open(&p).unwrap();
        let raw:Vec<u8>=(0..MAX_BLOCK*3+137).map(|i|((i/31+i/65536)%251)as u8).collect();
        let mut offset=0;let mut frames=Vec::new();
        for b in raw.chunks(MAX_BLOCK){
            let mut enc=zstd::stream::Encoder::new(Vec::new(),3).unwrap();
            enc.include_checksum(true).unwrap();enc.write_all(b).unwrap();
            let packed=enc.finish().unwrap();f.write_all(&packed).unwrap();
            frames.push(FrameRange{offset,packed_len:packed.len(),decoded_len:b.len()});
            offset+=packed.len()as u64;
        }
        drop(f);
        (Temp(p),vec![Dataset{name:"ordinary/data".into(),frames},Dataset{name:"ordinary/empty".into(),frames:vec![]}],raw)
    }
    #[test]fn indexed_read_and_cache(){
        let (tmp,data,raw)=fixture();
        let mut c=LocalCollection::open(&tmp.0,data,4,MAX_BLOCK*4).unwrap();
        assert_eq!(c.children("ordinary").unwrap().collect::<Vec<_>>(),["data","empty"]);
        assert_eq!(c.entry("ordinary/data").unwrap().length,raw.len()as u64);
        let offset=MAX_BLOCK-31;let len=MAX_BLOCK+100;
        for _ in 0..2{assert_eq!(c.read("ordinary/data",offset as u64,len).unwrap(),raw[offset..offset+len]);}
        assert_eq!(c.stats().frame_reads,3);assert_eq!(c.stats().cache_hits,3);
        assert!(c.read("ordinary/empty",0,0).unwrap().is_empty());
        assert!(c.read("ordinary/data",u64::MAX,1).is_err());
        assert!(c.read("unknown",0,1).is_err());
    }
    #[test]fn pressure_and_recovery(){
        let (tmp,data,raw)=fixture();
        let mut c=LocalCollection::open(&tmp.0,data,4,MAX_BLOCK*4).unwrap();
        assert_eq!(c.read("ordinary/data",0,raw.len()).unwrap(),raw);
        c.pressure(true);assert_eq!(c.active_workers(),1);
        assert!(c.cache_usage().0<=MAX_BLOCK);assert_eq!(c.cache_usage().1,MAX_BLOCK);
        for _ in 0..24{c.pressure(false);}
        assert_eq!(c.active_workers(),4);assert_eq!(c.cache_usage().1,MAX_BLOCK*4);
        assert_eq!(c.read("ordinary/data",0,raw.len()).unwrap(),raw);
    }
    #[test]fn split_file_collection(){
        let (tmp,data,raw)=fixture();
        let packed=fs::read(&tmp.0).unwrap();
        let split=(data[0].frames[1].offset as usize)+5;
        let a=Temp(tmp.0.with_extension("part-a"));
        let b=Temp(tmp.0.with_extension("part-b"));
        for (p,bytes) in [(&a.0,&packed[..split]),(&b.0,&packed[split..])]{
            let mut f=OpenOptions::new().create_new(true).write(true).open(p).unwrap();
            f.write_all(bytes).unwrap();
        }
        let mut c=LocalCollection::open_parts(&[a.0.clone(),b.0.clone()],data,4,MAX_BLOCK*4).unwrap();
        assert_eq!(c.read("ordinary/data",0,raw.len()).unwrap(),raw);
        assert_eq!(c.stats().frame_reads,4);
        assert_eq!(c.read("ordinary/data",0,raw.len()).unwrap(),raw);
        assert_eq!(c.stats().cache_hits,4);
    }
    #[test]fn mixed_local_collection(){
        let (tmp,data,raw)=fixture();
        let mut stored=fs::read(&tmp.0).unwrap();
        let mut blocks:Vec<LocalBlock>=data[0].frames.iter().copied().map(LocalBlock::from).collect();
        let a=&raw[..MAX_BLOCK];
        let b=lz4_flex::block::compress(&raw[MAX_BLOCK..2*MAX_BLOCK]);
        blocks[0]=LocalBlock{range:FrameRange{offset:stored.len()as u64,packed_len:a.len(),decoded_len:a.len()},encoding:LocalEncoding::RawCrc32(crc32fast::hash(a))};
        stored.extend_from_slice(a);
        blocks[1]=LocalBlock{range:FrameRange{offset:stored.len()as u64,packed_len:b.len(),decoded_len:MAX_BLOCK},encoding:LocalEncoding::Lz4Crc32(crc32fast::hash(&b))};
        stored.extend_from_slice(&b);
        let mixed=Temp(tmp.0.with_extension("mixed"));
        let mut f=OpenOptions::new().create_new(true).write(true).open(&mixed.0).unwrap();
        f.write_all(&stored).unwrap();drop(f);
        let mut c=LocalCollection::open_mixed_parts(std::slice::from_ref(&mixed.0),vec![MixedDataset{name:"ordinary/mixed".into(),blocks}],4,MAX_BLOCK*4).unwrap();
        assert_eq!(c.read("ordinary/mixed",0,raw.len()).unwrap(),raw);
        assert_eq!(c.stats().frame_reads,4);
        assert_eq!(c.read("ordinary/mixed",0,raw.len()).unwrap(),raw);
        assert_eq!(c.stats().cache_hits,4);
    }
    #[test]fn bad_metadata(){
        let (tmp,mut data,_)=fixture();data[0].frames[0].decoded_len=1;
        assert!(LocalCollection::open(&tmp.0,data,2,0).is_err());
    }
    #[test]fn no_partial_result_on_corrupt_frame(){
        let (tmp,data,_)=fixture();
        use std::io::{Seek,SeekFrom};
        let frame=data[0].frames[1];
        let mut f=OpenOptions::new().write(true).open(&tmp.0).unwrap();
        f.seek(SeekFrom::Start(frame.offset)).unwrap();f.write_all(b"BAD!").unwrap();drop(f);
        let mut c=LocalCollection::open(&tmp.0,data,2,MAX_BLOCK*4).unwrap();
        assert!(c.read("ordinary/data",0,MAX_BLOCK*2).is_err());
        assert_eq!(c.cache_usage().0,0);assert_eq!(c.stats().delivered_bytes,0);
        assert_eq!(c.read("ordinary/data",0,MAX_BLOCK).unwrap().len(),MAX_BLOCK);
    }
}
