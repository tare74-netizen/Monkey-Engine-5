// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only bounded access to ordinary files and in-memory test data.
use std::{fs::File, io::{self, Read, Seek, SeekFrom}, path::Path};

pub trait ReadSource {
    fn len(&self) -> u64;
    fn read_exact_at(&mut self, offset: u64, output: &mut [u8]) -> io::Result<()>;
    fn reopen(&mut self) -> io::Result<()> { Err(io::Error::new(io::ErrorKind::Unsupported, "source does not support reopen")) }
    fn is_empty(&self) -> bool { self.len() == 0 }
    fn validate_length(&mut self)->io::Result<()>{Ok(())}
}

pub struct FileSource { file: File, length: u64 }
impl FileSource {
    pub fn open(path: &Path) -> io::Result<Self> {
        // Reject known nonregular inputs before opening (e.g. a FIFO).
        // This is a preflight for caller-owned paths, not a TOCTOU boundary.
        if !std::fs::metadata(path)?.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
        }
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
        }
        Ok(Self { file, length: metadata.len() })
    }
    /// Fingerprint an explicitly opened ordinary file with bounded scratch.
    /// No interpretation of the file format, extraction or source mutation.
    /// The caller must keep content immutable; length checks do not detect
    /// every concurrent same-length modification.
    pub fn sha256(&mut self)->io::Result<crate::disk_cache::Key>{
        use sha2::{Digest,Sha256};
        self.validate_length()?;
        self.file.seek(SeekFrom::Start(0))?;
        let mut h=Sha256::new();
        let mut scratch=vec![0u8;1024*1024];
        let mut remaining=self.length;
        while remaining!=0{
            let count=remaining.min(scratch.len()as u64)as usize;
            self.file.read_exact(&mut scratch[..count])?;
            h.update(&scratch[..count]);
            remaining-=count as u64;
        }
        self.validate_length()?;
        Ok(h.finalize().into())
    }
    /// Validate the open handle's current length against its initial length.
    /// This is a metadata check, not a content or path-identity check.
    pub fn validate_length(&self)->io::Result<()>{
        if self.file.metadata()?.len()!=self.length{
            return Err(io::Error::new(io::ErrorKind::InvalidData,"file length changed"));
        }
        Ok(())
    }
}
fn check_range(length: u64, offset: u64, count: usize) -> io::Result<()> {
    let count = u64::try_from(count).map_err(|_| io::ErrorKind::InvalidInput)?;
    if offset.checked_add(count).filter(|end| *end <= length).is_none() {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "range outside source"));
    }
    Ok(())
}
impl ReadSource for FileSource {
    fn validate_length(&mut self)->io::Result<()>{FileSource::validate_length(self)}
    fn len(&self) -> u64 { self.length }
    fn read_exact_at(&mut self, offset: u64, output: &mut [u8]) -> io::Result<()> {
        check_range(self.length, offset, output.len())?;
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.read_exact(output)
    }
}
/// Session-local verification evidence for an explicitly immutable volume.
/// These fixed-size SHA-256 windows are not the archive's file/extent map.
/// The full-volume fingerprint and window fingerprints are derived in one pass.
pub(crate) const PROOF_WINDOW:usize=1024*1024;
pub(crate) const MAX_PROOF_WINDOWS:usize=262_144;
pub(crate) struct VolumeProof{length:u64,digest:crate::disk_cache::Key,windows:Vec<crate::disk_cache::Key>}
impl VolumeProof{
    pub(crate) fn build(file:&mut dyn ReadSource,expected:Option<crate::disk_cache::Key>,budget:usize)->io::Result<Self>{
        use sha2::{Digest,Sha256};
        let length=file.len();
        let count=usize::try_from(length.div_ceil(PROOF_WINDOW as u64)).map_err(io::Error::other)?;
        if count==0||count>budget||count>MAX_PROOF_WINDOWS{return Err(io::Error::other("volume verification window budget"));}
        let mut windows=Vec::with_capacity(count);
        let mut bytes=vec![0;PROOF_WINDOW];
        let mut full=Sha256::new();
        file.validate_length()?;
        for i in 0..count{
            let at=i as u64*PROOF_WINDOW as u64;
            let n=(length-at).min(PROOF_WINDOW as u64)as usize;
            file.read_exact_at(at,&mut bytes[..n])?;
            full.update(&bytes[..n]);windows.push(crate::disk_cache::key(&bytes[..n]));
        }
        file.validate_length()?;
        let digest=full.finalize().into();
        if expected.is_some_and(|k|k!=digest){return Err(io::Error::new(io::ErrorKind::InvalidData,"volume fingerprint mismatch"));}
        Ok(Self{length,digest,windows})
    }
    pub(crate) fn digest(&self)->crate::disk_cache::Key{self.digest}
    pub(crate) fn count(&self)->usize{self.windows.len()}
    pub(crate) fn matches(&self,length:u64,expected:Option<crate::disk_cache::Key>)->bool{
        self.length==length&&expected.is_none_or(|k|k==self.digest)
    }
    pub(crate) fn reader<'a>(&'a self,file:&'a mut dyn ReadSource)->io::Result<ProofReader<'a>>{
        if file.len()!=self.length{return Err(io::Error::new(io::ErrorKind::InvalidData,"volume length changed"));}
        Ok(ProofReader{proof:self,file,window:None,scratch:vec![0;PROOF_WINDOW]})
    }
}
pub(crate) struct ProofReader<'a>{proof:&'a VolumeProof,file:&'a mut dyn ReadSource,window:Option<usize>,scratch:Vec<u8>}
impl ProofReader<'_>{
    /// Only bytes checked against the earlier full-volume evidence can be used
    /// to derive packed-block identities. The working window is reused.
    pub(crate) fn read(&mut self,offset:u64,out:&mut[u8])->io::Result<()>{
        check_range(self.proof.length,offset,out.len())?;
        let mut cursor=0usize;
        while cursor<out.len(){
            let at=offset+cursor as u64;let i=(at/PROOF_WINDOW as u64)as usize;
            let base=i as u64*PROOF_WINDOW as u64;
            let size=(self.proof.length-base).min(PROOF_WINDOW as u64)as usize;
            if self.window!=Some(i){
                self.window=None;
                self.file.validate_length()?;
                self.file.read_exact_at(base,&mut self.scratch[..size])?;
                if crate::disk_cache::key(&self.scratch[..size])!=self.proof.windows[i]{
                    return Err(io::Error::new(io::ErrorKind::InvalidData,"verified volume window changed"));
                }
                self.window=Some(i);
            }
            let start=(at-base)as usize;let n=(size-start).min(out.len()-cursor);
            out[cursor..cursor+n].copy_from_slice(&self.scratch[start..start+n]);cursor+=n;
        }
        self.file.validate_length()
    }
}
pub(crate) enum ProofOrDirect<'a>{Proof(ProofReader<'a>),Direct(&'a mut dyn ReadSource)}
impl<'a> ProofOrDirect<'a>{
    pub(crate) fn new(file:&'a mut dyn ReadSource,proof:Option<&'a VolumeProof>)->io::Result<Self>{
        match proof{Some(p)=>Ok(Self::Proof(p.reader(file)?)),None=>Ok(Self::Direct(file))}
    }
    pub(crate) fn read(&mut self,offset:u64,out:&mut[u8],limit:usize)->io::Result<()>{
        if out.len()>limit{return Err(io::Error::other("read budget"));}
        match self{Self::Proof(p)=>p.read(offset,out),Self::Direct(f)=>read_bounded_into(&mut **f,offset,out,limit)}
    }
}
pub struct MemorySource<'a>(pub &'a [u8]);
impl ReadSource for MemorySource<'_> {
    fn len(&self) -> u64 { self.0.len() as u64 }
    fn read_exact_at(&mut self, offset: u64, output: &mut [u8]) -> io::Result<()> {
        check_range(self.len(), offset, output.len())?;
        let start = usize::try_from(offset).map_err(|_| io::ErrorKind::InvalidInput)?;
        output.copy_from_slice(&self.0[start..start + output.len()]);
        Ok(())
    }
}
/// Read into caller-owned scratch without allocating. The buffer may be
/// modified on error and must not be published until the call succeeds.
pub fn read_bounded_into<S:ReadSource+?Sized>(source:&mut S,offset:u64,
    out:&mut[u8],max_bytes:usize)->io::Result<()>{
    if out.len()>max_bytes{return Err(io::Error::new(io::ErrorKind::InvalidInput,"read budget"));}
    let length=source.len();
    check_range(length,offset,out.len())?;
    source.read_exact_at(offset,out)?;
    if source.len()!=length{
        return Err(io::Error::new(io::ErrorKind::InvalidData,"source length changed during read"));
    }
    Ok(())
}
/// Allocate only within the caller's explicit read budget.
pub fn read_bounded<S: ReadSource + ?Sized>(source: &mut S, offset: u64, count: usize, max_bytes: usize) -> io::Result<Vec<u8>> {
    if count > max_bytes { return Err(io::Error::new(io::ErrorKind::InvalidInput, "read budget")); }
    let length=source.len();
    check_range(length, offset, count)?;
    let mut out = vec![0; count];
    read_bounded_into(source,offset,&mut out,max_bytes)?;
    if source.len()!=length{return Err(io::Error::new(io::ErrorKind::InvalidData,"source length changed"));}
    Ok(out)
}

/// Read two explicitly selected ordinary file ranges concurrently into
/// caller-owned buffers. Both ranges are checked before either read starts.
/// The caller may use this for comparing independent copies of a file.
/// On error neither buffer may be treated as a completed result.
/// This does not establish identity between files or implement a scheduler.
pub fn read_file_pair(
    first: &mut FileSource, first_offset: u64, first_output: &mut [u8],
    second: &mut FileSource, second_offset: u64, second_output: &mut [u8],
) -> io::Result<()> {
    check_range(first.len(), first_offset, first_output.len())?;
    check_range(second.len(), second_offset, second_output.len())?;
    std::thread::scope(|scope| {
        let task = std::thread::Builder::new().name("file-pair-read".into())
            .spawn_scoped(scope, move || first.read_exact_at(first_offset, first_output))?;
        let right = second.read_exact_at(second_offset, second_output);
        // Always join, including when the second read failed.
        let left = task.join().map_err(|_| io::Error::other("file reader panicked"))?;
        left?;
        right
    })
}

/// A range in an ordinary immutable file with independently trusted identity.
/// The digest must correspond to this exact range, not to the entire file.
#[derive(Debug,Clone,Copy)]
pub struct VerifiedFileRange {
    pub offset:u64,
    pub length:usize,
    pub expected:crate::disk_cache::Key,
}

#[derive(Debug)]
struct RangeDigestMismatch;
impl std::fmt::Display for RangeDigestMismatch{
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{
        f.write_str("file range digest mismatch")
    }
}
impl std::error::Error for RangeDigestMismatch{}
fn is_range_digest_mismatch(e:&io::Error)->bool{
    e.get_ref().is_some_and(|cause|cause.is::<RangeDigestMismatch>())
}
fn read_verified_range(file:&mut FileSource,range:&VerifiedFileRange)->io::Result<Vec<u8>>{
    file.validate_length()?;
    let bytes=read_bounded(file,range.offset,range.length,range.length)?;
    file.validate_length()?;
    if crate::disk_cache::key(&bytes)!=range.expected{
        return Err(io::Error::new(io::ErrorKind::InvalidData,RangeDigestMismatch));
    }
    Ok(bytes)
}

type RangeResults=Vec<(usize,io::Result<Vec<u8>>)>;

fn read_file_jobs(file:&mut FileSource,ranges:&[VerifiedFileRange],jobs:&[usize])->(RangeResults,u64){
    let start=std::time::Instant::now();
    let results=jobs.iter().map(|&i|(i,read_verified_range(file,&ranges[i]))).collect();
    (results,start.elapsed().as_micros().max(1).min(u64::MAX as u128) as u64)
}

/// Retained measurements for processing independently verified ordinary file
/// copies. Estimates include verification time and are not device benchmarks.
#[derive(Debug,Default)]
pub struct FileBatchBalance{
    rates:[Option<u64>;2],
    failed:[bool;2],
}
impl FileBatchBalance{
    fn weights(&self)->[u64;2]{
        match self.rates{
            [Some(a),Some(b)]=>{
                let cap=a.min(b).max(1).saturating_mul(8);
                [a.min(cap).max(1),b.min(cap).max(1)]
            }
            _=>[1,1],
        }
    }
    fn observe(&mut self,side:usize,results:&RangeResults,elapsed_us:u64){
        if results.is_empty(){return;}
        self.failed[side]=results.iter().any(|(_,r)|r.is_err());
        if self.failed[side]{self.rates[side]=None;return;}
        let bytes=results.iter().filter_map(|(_,r)|r.as_ref().ok())
            .map(|b|b.len() as u128).sum::<u128>();
        let rate=(bytes*1_000_000/elapsed_us.max(1) as u128).clamp(1,u64::MAX as u128) as u64;
        self.rates[side]=Some(match self.rates[side]{
            Some(old)=>((old as u128*3+rate as u128)/4).max(1) as u64,
            None=>rate,
        });
    }
    /// Diagnostic-only snapshot of measured ordinary file-copy read rates.
    /// Values include digest verification time, not raw device throughput.
    pub fn measured_bytes_per_second(&self)->[Option<u64>;2]{self.rates}
    /// Reset a measurement after reopening or replacing a file handle.
    pub fn reset(&mut self){*self=Self::default();}
    /// Concurrent read of verified ranges from two immutable ordinary copies.
    /// No writes, protocol integration, archive interpretation or platform calls.
    /// The caller supplies independent trusted digests for every requested range.
    pub fn read_batch(&mut self,first:&mut FileSource,second:&mut FileSource,
        ranges:&[VerifiedFileRange],max_bytes:usize)->io::Result<Vec<Vec<u8>>>{
        if first.len()!=second.len(){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"file lengths differ"));
        }
        validate_file_batch(first.len(),ranges,max_bytes)?;
        if ranges.is_empty(){return Ok(Vec::new());}
        let weights=self.weights();
        let mut assigned=[0usize;2];
        let mut left_jobs=Vec::new();
        let mut right_jobs=Vec::new();
        for (i,r) in ranges.iter().enumerate(){
            let left=(assigned[0]+r.length) as u128*weights[1] as u128;
            let right=(assigned[1]+r.length) as u128*weights[0] as u128;
            if left<=right{assigned[0]+=r.length;left_jobs.push(i);}
            else{assigned[1]+=r.length;right_jobs.push(i);}
        }
        let ((left,left_us),(right,right_us))=std::thread::scope(|scope|->io::Result<_>{
            let a=&mut *first;
            let l=&left_jobs;
            let task=std::thread::Builder::new().name("ordinary-file-batch".into())
                .spawn_scoped(scope,move||read_file_jobs(a,ranges,l))?;
            let right=read_file_jobs(second,ranges,&right_jobs);
            let left=task.join().map_err(|_|io::Error::other("file reader panicked"))?;
            Ok((left,right))
        })?;
        self.observe(0,&left,left_us);
        self.observe(1,&right,right_us);
        let mut ordered:Vec<Option<Vec<u8>>>=
            std::iter::repeat_with(||None).take(ranges.len()).collect();
        for (i,result) in left{
            ordered[i]=Some(match result{
                Ok(bytes)=>bytes,
                Err(_)=>match read_verified_range(second,&ranges[i]){
                    Ok(bytes)=>bytes,
                    Err(e)=>{self.failed[1]=true;self.rates[1]=None;return Err(e);}
                },
            });
        }
        for (i,result) in right{
            ordered[i]=Some(match result{
                Ok(bytes)=>bytes,
                Err(_)=>match read_verified_range(first,&ranges[i]){
                    Ok(bytes)=>bytes,
                    Err(e)=>{self.failed[0]=true;self.rates[0]=None;return Err(e);}
                },
            });
        }
        ordered.into_iter().map(|r|r.ok_or_else(||io::Error::other("missing file range"))).collect()
    }
}
fn validate_file_batch(length:u64,ranges:&[VerifiedFileRange],max_bytes:usize)->io::Result<()>{
    if max_bytes==0||max_bytes>64*1024*1024||ranges.len()>4096{
        return Err(io::Error::new(io::ErrorKind::InvalidInput,"file batch bounds"));
    }
    let mut total=0usize;
    for r in ranges{
        if r.length==0{return Err(io::Error::new(io::ErrorKind::InvalidInput,"empty range"));}
        check_range(length,r.offset,r.length)?;
        total=total.checked_add(r.length).filter(|n|*n<=max_bytes)
            .ok_or_else(||io::Error::new(io::ErrorKind::InvalidInput,"file batch byte budget"))?;
    }
    Ok(())
}

/// One-shot ordinary file comparison/recovery batch. Use FileBatchBalance
/// for retained measurement estimates across successive processing calls.
pub fn read_verified_file_batch(
    first:&mut FileSource,second:&mut FileSource,
    ranges:&[VerifiedFileRange],max_bytes:usize,
)->io::Result<Vec<Vec<u8>>>{
    FileBatchBalance::default().read_batch(first,second,ranges,max_bytes)
}

/// Diagnostic state of the explicitly opened ordinary file handles.
/// Availability does not imply content authenticity.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum CopyMode{Unavailable,Single,Dual,MultiSource}
#[derive(Debug,Clone,Copy,Default,PartialEq,Eq)]
pub struct CopyStatistics{
    pub completed_ranges:u64,
    /// Bytes delivered from admitted copies; in Forge mode not rehashed per read.
    pub verified_bytes:u64,
    pub failed_ranges:u64,
    pub last_error:Option<io::ErrorKind>,
    pub measured_bytes_per_second:Option<u64>,
}

type ObservedRange=(usize,ObservedRead);
#[derive(Debug)]
pub(crate) struct ObservedRead{pub bytes:Vec<u8>,pub wait_us:u64,pub advice:bool,pub network:bool}
type CopyJobs=(Vec<ObservedRange>,Option<(usize,io::Error)>,u64);
fn claim_copy_jobs_from(file:&mut CopyHandle,ranges:&[VerifiedFileRange],
    next:&std::sync::atomic::AtomicUsize,advice:bool,check_digest:bool,mut first:Option<usize>)->CopyJobs{
    use std::sync::atomic::Ordering;
    let start=std::time::Instant::now();
    let mut done=Vec::new();
    let mut error=None;
    loop{
        let i=first.take().unwrap_or_else(||next.fetch_add(1,Ordering::Relaxed));
        if i>=ranges.len(){break;}
        let begin=std::time::Instant::now();
        match file.read_range(&ranges[i],advice,check_digest){
            Ok((bytes,hint))=>done.push((i,ObservedRead{bytes,wait_us:begin.elapsed().as_micros().max(1).min(u64::MAX as u128)as u64,advice:hint,network:matches!(file,CopyHandle::BananaPipe(_))})),
            Err(e)=>{error=Some((i,e));break;}
        }
    }
    (done,error,start.elapsed().as_micros().max(1).min(u64::MAX as u128)as u64)
}

/// Bounded local file-copy verification and recovery utility for ordinary
/// immutable files. Every requested range has an independently trusted
/// digest. No archive interpretation, transport or platform calls.
/// A worker claims another range only after completing its previous range.
/// This is not a real-time scheduler or a raw device throughput benchmark.
/// Rejected candidate during explicit ordinary-file preparation.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct CopyRejection{
    pub candidate:usize,
    pub kind:io::ErrorKind,
}
/// Explicit ordinary file endpoint; a mounted USB path is a Local endpoint.
#[derive(Debug,Clone,PartialEq,Eq)]
pub enum CopyEndpoint{
    Local(std::path::PathBuf),
    BananaPipe(crate::bananapipe::Bnp2Location),
}
pub(crate) enum CopyHandle{Local(FileSource),BananaPipe(crate::bananapipe::Bnp2File)}
impl CopyHandle{
    pub(crate) fn open(endpoint:&CopyEndpoint)->io::Result<Self>{
        match endpoint{
            CopyEndpoint::Local(path)=>Ok(Self::Local(FileSource::open(path)?)),
            CopyEndpoint::BananaPipe(location)=>Ok(Self::BananaPipe(crate::bananapipe::Bnp2File::open(location)?)),
        }
    }
    pub(crate) fn len(&self)->u64{match self{Self::Local(f)=>f.len(),Self::BananaPipe(f)=>f.len()}}
    pub(crate) fn sha256(&mut self)->io::Result<crate::disk_cache::Key>{
        match self{Self::Local(f)=>f.sha256(),Self::BananaPipe(f)=>f.sha256()}
    }
    fn read_range(&mut self,r:&VerifiedFileRange,advice:bool,check_digest:bool)->io::Result<(Vec<u8>,bool)>{
        match self{
            Self::Local(f)=>{
                if check_digest{return Ok((read_verified_range(f,r)?,false));}
                f.validate_length()?;
                let bytes=read_bounded(f,r.offset,r.length,r.length)?;
                f.validate_length()?;
                Ok((bytes,false))
            },
            Self::BananaPipe(f)=>{
                let (bytes,hint)=if advice&&r.length<=crate::bananapipe::MAX_ADVISED_READ{
                    let mut bytes=vec![0;r.length];
                    let hint=f.read_with_advice(r.offset,&mut bytes)?;
                    (bytes,hint)
                }else{(read_bounded(f,r.offset,r.length,r.length)?,false)};
                if check_digest&&crate::disk_cache::key(&bytes)!=r.expected{
                    return Err(io::Error::new(io::ErrorKind::InvalidData,RangeDigestMismatch));
                }
                Ok((bytes,hint))
            }
        }
    }
}
impl ReadSource for CopyHandle{
    fn len(&self)->u64{CopyHandle::len(self)}
    fn validate_length(&mut self)->io::Result<()>{
        match self{Self::Local(f)=>FileSource::validate_length(f),Self::BananaPipe(f)=>f.validate_length()}
    }
    fn read_exact_at(&mut self,offset:u64,out:&mut[u8])->io::Result<()>{
        match self{Self::Local(f)=>f.read_exact_at(offset,out),Self::BananaPipe(f)=>f.read_exact_at(offset,out)}
    }
}
/// Outcome of one explicitly scheduled, bounded ordinary-file refresh.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum CopyRefresh{
    Idle,
    Waiting,
    Checking{bytes:u64,total:u64},
    Added,
    Reopened,
    Rejected(io::ErrorKind),
    RetryLater(io::ErrorKind),
}
struct CopyCheck{
    endpoint:CopyEndpoint,
    side:Option<usize>,
    file:CopyHandle,
    offset:u64,
    hash:sha2::Sha256,
}
fn retryable_copy_error(kind:io::ErrorKind)->bool{
    matches!(kind,io::ErrorKind::NotFound|io::ErrorKind::NotConnected|
        io::ErrorKind::ConnectionRefused|io::ErrorKind::ConnectionReset|
        io::ErrorKind::ConnectionAborted|io::ErrorKind::TimedOut|
        io::ErrorKind::WouldBlock|io::ErrorKind::BrokenPipe|io::ErrorKind::UnexpectedEof)
}
pub struct FileCopySet{
    expected:Option<crate::disk_cache::Key>,
    pending:std::collections::VecDeque<CopyEndpoint>,
    checking:Option<CopyCheck>,
    retry_after:Option<std::time::Instant>,
    refresh_cursor:usize,
    pending_turn:bool,
    paths:Vec<CopyEndpoint>,
    files:Vec<Option<CopyHandle>>,
    stats:Vec<CopyStatistics>,
    length:u64,
    // Transport lanes belong to an admitted source, never to the replica map.
    forge_network_lanes:usize,
    peers:Vec<Vec<CopyHandle>>,
    last_network_lanes:usize,
}
impl FileCopySet{
    pub fn open(paths:&[std::path::PathBuf])->io::Result<Self>{
        if !(1..=16).contains(&paths.len()){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"copy count"));
        }
        let mut files=Vec::with_capacity(paths.len());
        let mut length=None;
        for path in paths{
            let file=FileSource::open(path)?;
            if length.is_some_and(|n|n!=file.len()){
                return Err(io::Error::new(io::ErrorKind::InvalidInput,"file lengths differ"));
            }
            length=Some(file.len());
            files.push(Some(CopyHandle::Local(file)));
        }
        Ok(Self{paths:paths.iter().cloned().map(CopyEndpoint::Local).collect(),files,stats:vec![CopyStatistics::default();paths.len()],
            length:length.unwrap_or(0),forge_network_lanes:1,peers:(0..paths.len()).map(|_|Vec::new()).collect(),last_network_lanes:0,expected:None,pending:Default::default(),checking:None,retry_after:None,refresh_cursor:0,pending_turn:true})
    }
    /// Prepare explicitly selected ordinary immutable file copies against a
    /// trusted independent whole-file fingerprint. Keep the verified handles.
    /// Later reads still require independent range digests; preparation does
    /// not authorize changed content. Failed candidates do not become active;
    /// transiently unavailable endpoints may be retried by the idle owner.
    pub fn prepare_verified(paths:&[std::path::PathBuf],length:u64,expected:crate::disk_cache::Key)
        ->io::Result<(Self,Vec<CopyRejection>)>{
        if !(1..=16).contains(&paths.len()){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"copy count"));
        }
        let endpoints:Vec<_>=paths.iter().cloned().map(CopyEndpoint::Local).collect();
        Self::prepare_mixed_verified(&endpoints,length,expected)
    }
    /// Use the same read scheduler and independent digest checks for explicit
    /// local and BNP2 replicas. Remote fingerprinting is an idle preparation
    /// operation, not a foreground read or automatic catalogue scan.
    pub fn prepare_mixed_verified(endpoints:&[CopyEndpoint],length:u64,expected:crate::disk_cache::Key)
        ->io::Result<(Self,Vec<CopyRejection>)>{
        if !(1..=16).contains(&endpoints.len()){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"copy count"));
        }
        let mut accepted=Vec::new();
        let mut files=Vec::new();
        let mut rejected=Vec::new();
        let mut pending=std::collections::VecDeque::new();
        #[cfg(unix)]
        let mut identities=std::collections::BTreeSet::new();
        for (candidate,endpoint) in endpoints.iter().enumerate(){
            let result=(||->io::Result<(CopyEndpoint,CopyHandle)>{
                let endpoint=match endpoint{
                    CopyEndpoint::Local(path)=>CopyEndpoint::Local(std::fs::canonicalize(path)?),
                    CopyEndpoint::BananaPipe(_)=>endpoint.clone(),
                };
                if accepted.contains(&endpoint){
                    return Err(io::Error::new(io::ErrorKind::InvalidInput,"duplicate copy endpoint"));
                }
                let mut file=CopyHandle::open(&endpoint)?;
                #[cfg(unix)]
                let identity=if let CopyHandle::Local(f)=&file{
                    use std::os::unix::fs::MetadataExt;
                    let meta=f.file.metadata()?;
                    let identity=(meta.dev(),meta.ino());
                    if identities.contains(&identity){
                        return Err(io::Error::new(io::ErrorKind::InvalidInput,"duplicate file identity"));
                    }
                    Some(identity)
                }else{None};
                if file.len()!=length||file.sha256()?!=expected{
                    return Err(io::Error::new(io::ErrorKind::InvalidData,"copy fingerprint mismatch"));
                }
                #[cfg(unix)]
                if let Some(identity)=identity{identities.insert(identity);}
                Ok((endpoint,file))
            })();
            match result{
                Ok((endpoint,file))=>{accepted.push(endpoint);files.push(Some(file));}
                Err(e)=>{
                    if retryable_copy_error(e.kind())&&!pending.contains(endpoint){pending.push_back(endpoint.clone());}
                    rejected.push(CopyRejection{candidate,kind:e.kind()});
                }
            }
        }
        if files.is_empty(){return Err(io::Error::new(io::ErrorKind::InvalidData,"no verified copy"));}
        let stats=vec![CopyStatistics::default();files.len()];
        let peers=(0..files.len()).map(|_|Vec::new()).collect();
        Ok((Self{paths:accepted,files,stats,length,forge_network_lanes:1,peers,last_network_lanes:0,expected:Some(expected),pending,checking:None,retry_after:None,refresh_cursor:0,pending_turn:true},rejected))
    }
    pub fn len(&self)->u64{self.length}
    pub fn is_empty(&self)->bool{self.length==0}
    pub fn available(&self)->Vec<bool>{self.files.iter().map(Option::is_some).collect()}
    pub fn statistics(&self)->&[CopyStatistics]{&self.stats}
    pub fn endpoints(&self)->&[CopyEndpoint]{&self.paths}
    pub(crate) fn authorized_endpoints(&self)->impl Iterator<Item=&CopyEndpoint>{
        self.paths.iter().chain(self.pending.iter()).chain(self.checking.iter().map(|c|&c.endpoint))
    }
    pub(crate) fn mirror_location(&self,offset:u64)->Option<crate::sparse_mirror::Location>{
        self.expected.map(|volume|crate::sparse_mirror::Location{volume,volume_len:self.length,offset})
    }
    pub(crate) fn matches_identity(&self,length:u64,expected:crate::disk_cache::Key)->bool{
        self.length==length&&self.expected==Some(expected)
    }
    pub fn mode(&self)->CopyMode{
        match self.files.iter().filter(|f|f.is_some()).count(){
            0=>CopyMode::Unavailable,1=>CopyMode::Single,2=>CopyMode::Dual,_=>CopyMode::MultiSource,
        }
    }
    /// Explicit re-open of a caller-selected copy. Returned ranges must
    /// still match the independent digests; length is not identity.
    pub fn reopen(&mut self,side:usize)->io::Result<()>{
        let path=self.paths.get(side).ok_or_else(||
            io::Error::new(io::ErrorKind::InvalidInput,"copy index"))?;
        let file=CopyHandle::open(path)?;
        if file.len()!=self.length{
            return Err(io::Error::new(io::ErrorKind::InvalidData,"file length changed"));
        }
        self.files[side]=Some(file);
        self.peers[side].clear();
        self.stats[side].measured_bytes_per_second=None;
        self.stats[side].last_error=None;
        Ok(())
    }
    /// Number of candidate endpoints awaiting or undergoing verification.
    pub fn pending_count(&self)->usize{
        self.pending.len()+usize::from(self.checking.as_ref().is_some_and(|c|c.side.is_none()))
    }
    /// Cancel only not-yet-admitted replicas, including a partial candidate check.
    /// Existing verified copies and recovery of a previously admitted copy remain intact.
    pub(crate) fn cancel_candidates(&mut self)->usize{
        let count=self.pending_count();self.pending.clear();
        if self.checking.as_ref().is_some_and(|c|c.side.is_none()){self.checking=None;}
        count
    }
    /// Queue a caller-authorized endpoint without opening it or reading bytes.
    /// No network discovery, no implicit new paths, no trust in names.
    pub fn queue_candidate(&mut self,endpoint:CopyEndpoint)->io::Result<bool>{
        if self.expected.is_none(){return Err(io::Error::new(io::ErrorKind::Unsupported,"no independent fingerprint"));}
        if self.paths.contains(&endpoint)||self.pending.contains(&endpoint)||
            self.checking.as_ref().is_some_and(|c|c.endpoint==endpoint){return Ok(false);}
        if self.paths.len()+self.pending_count()>=16{
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"copy count"));
        }
        self.pending.push_back(endpoint);
        Ok(true)
    }
    fn check_endpoint(&self,endpoint:&CopyEndpoint,side:Option<usize>)->io::Result<(CopyEndpoint,CopyHandle)>{
        let endpoint=match endpoint{
            CopyEndpoint::Local(path)=>CopyEndpoint::Local(std::fs::canonicalize(path)?),
            CopyEndpoint::BananaPipe(_)=>endpoint.clone(),
        };
        if self.paths.iter().enumerate().any(|(i,p)|Some(i)!=side&&p==&endpoint){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"duplicate copy endpoint"));
        }
        let file=CopyHandle::open(&endpoint)?;
        if file.len()!=self.length{return Err(io::Error::new(io::ErrorKind::InvalidData,"copy length mismatch"));}
        self.check_distinct_handle(&file,side)?;
        Ok((endpoint,file))
    }
    fn check_distinct_handle(&self,file:&CopyHandle,side:Option<usize>)->io::Result<()>{
        #[cfg(unix)]
        if let CopyHandle::Local(f)=file{
            use std::os::unix::fs::MetadataExt;
            let meta=f.file.metadata()?;
            for (i,other) in self.files.iter().enumerate(){
                if Some(i)==side{continue;}
                if let Some(CopyHandle::Local(other))=other{
                    let m=other.file.metadata()?;
                    if (m.dev(),m.ino())==(meta.dev(),meta.ino()){
                        return Err(io::Error::new(io::ErrorKind::InvalidInput,"duplicate file identity"));
                    }
                }
            }
        }
        #[cfg(not(unix))]
        let _=(file,side);
        Ok(())
    }
    fn defer_candidate(&mut self,endpoint:CopyEndpoint,side:Option<usize>,kind:io::ErrorKind)->CopyRefresh{
        let retry=retryable_copy_error(kind);
        if retry&&side.is_none(){self.pending.push_back(endpoint);}
        // Avoid repeated probes on a disconnected or changed source.
        if retry||side.is_some(){self.retry_after=Some(std::time::Instant::now()+std::time::Duration::from_secs(2));}
        if retry{CopyRefresh::RetryLater(kind)}else{CopyRefresh::Rejected(kind)}
    }
    /// At most one connection/open or 1 MiB fingerprint read per idle call.
    /// Only a whole-file digest match publishes a new/recovered endpoint.
    /// Existing foreground reads retain their independent per-range checks.
    pub fn refresh_step(&mut self)->CopyRefresh{
        use sha2::Digest;
        const WINDOW:usize=1024*1024;
        let Some(expected)=self.expected else{return CopyRefresh::Idle;};
        if self.checking.is_none(){
            if self.retry_after.is_some_and(|t|std::time::Instant::now()<t){
                return CopyRefresh::Waiting;
            }
            self.retry_after=None;
            // Rotate across unavailable accepted handles and alternate with
            // pending endpoints, so one absent copy cannot starve the others.
            let count=self.files.len();
            let missing=(0..count).map(|i|(self.refresh_cursor+i)%count)
                .find(|&i|self.files[i].is_none());
            let (endpoint,side)=if !self.pending.is_empty()&&(self.pending_turn||missing.is_none()){
                self.pending_turn=false;
                (self.pending.pop_front().expect("pending endpoint"),None)
            }else if let Some(i)=missing{
                self.pending_turn=true;
                self.refresh_cursor=(i+1)%count;
                (self.paths[i].clone(),Some(i))
            }else{return CopyRefresh::Idle;};
            match self.check_endpoint(&endpoint,side){
                Ok((endpoint,file))=>{
                    self.checking=Some(CopyCheck{endpoint,side,file,offset:0,hash:sha2::Sha256::new()});
                    return CopyRefresh::Checking{bytes:0,total:self.length};
                }
                Err(e)=>return self.defer_candidate(endpoint,side,e.kind()),
            }
        }
        let mut check=self.checking.take().expect("checking state");
        let count=(self.length-check.offset).min(WINDOW as u64)as usize;
        let result=(||->io::Result<Vec<u8>>{
            match &mut check.file{
                CopyHandle::Local(f)=>{
                    f.validate_length()?;
                    let bytes=read_bounded(f,check.offset,count,WINDOW)?;
                    f.validate_length()?;
                    Ok(bytes)
                }
                CopyHandle::BananaPipe(f)=>read_bounded(f,check.offset,count,WINDOW),
            }
        })();
        let bytes=match result{
            Ok(bytes)=>bytes,
            Err(e)=>return self.defer_candidate(check.endpoint,check.side,e.kind()),
        };
        check.hash.update(&bytes);
        check.offset+=bytes.len()as u64;
        if check.offset<self.length{
            let progress=CopyRefresh::Checking{bytes:check.offset,total:self.length};
            self.checking=Some(check);
            return progress;
        }
        let actual:crate::disk_cache::Key=check.hash.finalize().into();
        if actual!=expected{
            return self.defer_candidate(check.endpoint,check.side,io::ErrorKind::InvalidData);
        }
        if let Err(e)=self.check_distinct_handle(&check.file,check.side){
            return self.defer_candidate(check.endpoint,check.side,e.kind());
        }
        if let Some(i)=check.side{
            if self.files[i].is_some(){return CopyRefresh::Idle;}
            self.paths[i]=check.endpoint;
            self.files[i]=Some(check.file);
            self.peers[i].clear();
            self.stats[i].measured_bytes_per_second=None;
            self.stats[i].last_error=None;
            CopyRefresh::Reopened
        }else{
            self.paths.push(check.endpoint);
            self.files.push(Some(check.file));
            self.peers.push(Vec::new());
            self.stats.push(CopyStatistics::default());
            CopyRefresh::Added
        }
    }
    fn observe(&mut self,side:usize,done:&[ObservedRange],error:Option<&io::Error>,elapsed_us:u64){
        let s=&mut self.stats[side];
        let bytes=done.iter().map(|(_,r)|r.bytes.len()as u64).sum::<u64>();
        s.completed_ranges=s.completed_ranges.saturating_add(done.len()as u64);
        s.verified_bytes=s.verified_bytes.saturating_add(bytes);
        if let Some(error)=error{
            s.failed_ranges=s.failed_ranges.saturating_add(1);
            s.last_error=Some(error.kind());s.measured_bytes_per_second=None;
            // A mismatch may be local to one range or its expected digest.
            // A handle/length/I/O failure still quarantines the entire copy.
            if !is_range_digest_mismatch(error){self.files[side]=None;self.peers[side].clear();}
        }else if bytes>0{
            let rate=(u128::from(bytes)*1_000_000/u128::from(elapsed_us.max(1)))
                .min(u128::from(u64::MAX))as u64;
            s.measured_bytes_per_second=Some(match s.measured_bytes_per_second{
                Some(old)=>((u128::from(old)*3+u128::from(rate))/4)as u64,None=>rate,
            });
            s.last_error=None;
        }
    }
    pub fn read_batch(&mut self,ranges:&[VerifiedFileRange],max_bytes:usize)->io::Result<Vec<Vec<u8>>>{
        Ok(self.read_batch_observed(ranges,max_bytes)?.into_iter().map(|(bytes,_)|bytes).collect())
    }
    /// Per-range successful physical read timing, including digest verification.
    pub fn read_batch_observed(&mut self,ranges:&[VerifiedFileRange],max_bytes:usize)->io::Result<Vec<(Vec<u8>,u64)>>{
        Ok(self.read_batch_advised(ranges,max_bytes,false)?.into_iter().map(|r|(r.bytes,r.wait_us)).collect())
    }
    pub(crate) fn read_batch_advised(&mut self,ranges:&[VerifiedFileRange],max_bytes:usize,advice:bool)->io::Result<Vec<ObservedRead>>{
        self.read_batch_policy(ranges,max_bytes,advice,true)
    }
    /// Only for an immutable, title-bound Forge session after full copy admission.
    /// No public arbitrary-range API may select this policy.
    pub(crate) fn read_forge_batch(&mut self,ranges:&[VerifiedFileRange],max_bytes:usize,advice:bool)->io::Result<Vec<ObservedRead>>{
        if self.expected.is_none(){return Err(io::Error::new(io::ErrorKind::InvalidInput,"Forge source not admitted"));}
        self.read_batch_policy(ranges,max_bytes,advice,false)
    }
    /// One source can own multiple TCP lanes without changing CopyMode.
    /// Additional lanes are opened lazily, bounded and retained across requests.
    pub(crate) fn set_forge_network_lanes(&mut self,count:usize){
        self.forge_network_lanes=count.clamp(1,8);
        for peers in &mut self.peers{peers.truncate(self.forge_network_lanes-1);}
    }
    pub(crate) fn last_network_lanes(&self)->usize{self.last_network_lanes}
    fn read_batch_policy(&mut self,ranges:&[VerifiedFileRange],max_bytes:usize,advice:bool,check_digest:bool)->io::Result<Vec<ObservedRead>>{
        validate_file_batch(self.length,ranges,max_bytes)?;
        if ranges.is_empty(){return Ok(Vec::new());}
        self.last_network_lanes=0;
        let active=self.files.iter().filter(|f|f.is_some()).count();
        if active==0{return Err(io::Error::new(io::ErrorKind::NotConnected,"ordinary file copies unavailable"));}
        // Explicit parallel transport requires a fully admitted source. Strict
        // reads still verify every range on every lane; default remains one lane.
        let desired=if self.expected.is_none(){1}else{self.forge_network_lanes.min(ranges.len())};
        for (file,peers) in self.files.iter().zip(&mut self.peers){
            if let Some(CopyHandle::BananaPipe(base))=file{
                // Do not repeatedly open rejected connections within one request.
                while peers.len()+1<desired{
                    match base.open_peer(){
                        Ok(peer)=>peers.push(CopyHandle::BananaPipe(peer)),
                        Err(_)=>break,
                    }
                }
            }else{peers.clear();}
        }
        let next=std::sync::atomic::AtomicUsize::new(0);
        let lanes=active+self.peers.iter().map(|p|p.len().min(desired.saturating_sub(1))).sum::<usize>();
        // Reserve the first range for each lane so that participating lanes
        // actually contribute before competing for the remaining work.
        next.store(lanes.min(ranges.len()),std::sync::atomic::Ordering::Relaxed);
        let results=if lanes==1{
            let (side,file)=self.files.iter_mut().enumerate().find_map(|(i,f)|f.as_mut().map(|f|(i,f)))
                .ok_or_else(||io::Error::other("missing available file"))?;
            vec![(side,None,claim_copy_jobs_from(file,ranges,&next,advice,check_digest,Some(0)))]
        }else{
            std::thread::scope(|scope|->io::Result<Vec<(usize,Option<usize>,CopyJobs)>>{
                let mut tasks=Vec::with_capacity(lanes);
                let mut spawn_error=None;
                let mut ordinal=0usize;
                for (side,(file,peers)) in self.files.iter_mut().zip(&mut self.peers).enumerate(){
                    let Some(file)=file.as_mut()else{continue;};
                    for (peer,file) in std::iter::once((None,file)).chain(peers.iter_mut().take(desired.saturating_sub(1)).enumerate().map(|(i,f)|(Some(i),f))){
                        let first=ordinal;ordinal+=1;
                        if first>=ranges.len(){break;}
                        let next=&next;
                        match std::thread::Builder::new().name("forge-source-lane".into())
                            .spawn_scoped(scope,move||claim_copy_jobs_from(file,ranges,next,advice,check_digest,Some(first))){
                            Ok(task)=>tasks.push((side,peer,task)),
                            Err(e)=>{spawn_error=Some(e);break;}
                        }
                    }
                    if spawn_error.is_some(){break;}
                }
                let mut out=Vec::with_capacity(tasks.len());
                for (side,peer,task) in tasks{
                    match task.join(){
                        Ok(result)=>out.push((side,peer,result)),
                        Err(_)=>{spawn_error=Some(io::Error::other("copy worker panicked"));}
                    }
                }
                if let Some(e)=spawn_error{return Err(e);}
                Ok(out)
            })?
        };
        let mut ordered:Vec<Option<ObservedRead>>=
            std::iter::repeat_with(||None).take(ranges.len()).collect();
        let mut first_failed=vec![None;self.files.len()];
        let mut last_error=None;
        let mut failed_peers=Vec::new();
        // Keep per-source accounting even though several sockets delivered it.
        for (side,peer,(done,error,elapsed)) in results{
            if done.iter().any(|(_,r)|r.network){self.last_network_lanes+=1;}
            if let Some(peer)=peer{
                self.observe(side,&done,None,elapsed);
                if let Some((_,e))=error{
                    self.stats[side].failed_ranges=self.stats[side].failed_ranges.saturating_add(1);
                    self.stats[side].last_error=Some(e.kind());
                    failed_peers.push((side,peer));
                    last_error=Some(e);
                }
            }else{
                self.observe(side,&done,error.as_ref().map(|(_,e)|e),elapsed);
                if let Some((i,e))=error{first_failed[side]=Some(i);last_error=Some(e);}
            }
            for (i,read) in done{ordered[i]=Some(read);}
        }
        failed_peers.sort_unstable_by(|a,b|b.cmp(a));
        for (side,peer) in failed_peers{
            if peer<self.peers[side].len(){self.peers[side].remove(peer);}
        }
        // Never retry the same failed source/range in this batch. Digest
        // mismatches do not disable verification of unrelated ranges in
        // future batches. Forge mode instead relies on prior immutable-copy admission.
        for (i,slot) in ordered.iter_mut().enumerate(){
            if slot.is_some(){continue;}
            for (side,failed) in first_failed.iter().enumerate(){
                if *failed==Some(i){continue;}
                let Some(file)=self.files[side].as_mut()else{continue;};
                let start=std::time::Instant::now();
                match file.read_range(&ranges[i],advice,check_digest){
                    Ok((bytes,hint))=>{
                        let elapsed=start.elapsed().as_micros().max(1).min(u64::MAX as u128)as u64;
                        let done=[(i,ObservedRead{bytes,wait_us:elapsed,advice:hint,network:matches!(file,CopyHandle::BananaPipe(_))})];
                        self.observe(side,&done,None,elapsed);
                        let [(_,read)]=done;*slot=Some(read);break;
                    }
                    Err(e)=>{
                        self.observe(side,&[],Some(&e),1);
                        last_error=Some(e);
                    }
                }
            }
            if slot.is_none(){
                return Err(last_error.take().unwrap_or_else(||
                    io::Error::new(io::ErrorKind::NotConnected,"no verified copy for range")));
            }
        }
        ordered.into_iter().map(|r|r.ok_or_else(||io::Error::other("missing file range"))).collect()
    }
}

/// Compatibility reader for two explicitly chosen ordinary local file copies.
/// Uses the same verification path as single- and multi-copy sets. This
/// legacy wrapper retains its bounded opportunistic reopen behavior.
pub struct FileCopyReader{copies:FileCopySet}
impl FileCopyReader{
    pub fn open(first:&Path,second:&Path)->io::Result<Self>{
        Ok(Self{copies:FileCopySet::open(&[first.to_path_buf(),second.to_path_buf()])?})
    }
    pub fn available(&self)->[bool;2]{[self.copies.files[0].is_some(),self.copies.files[1].is_some()]}
    pub fn len(&self)->u64{self.copies.len()}
    pub fn is_empty(&self)->bool{self.copies.is_empty()}
    pub fn measured_bytes_per_second(&self)->[Option<u64>;2]{
        [self.copies.stats[0].measured_bytes_per_second,self.copies.stats[1].measured_bytes_per_second]
    }
    pub fn read_batch(&mut self,ranges:&[VerifiedFileRange],max_bytes:usize)->io::Result<Vec<Vec<u8>>>{
        validate_file_batch(self.copies.len(),ranges,max_bytes)?;
        if ranges.is_empty(){return Ok(Vec::new());}
        for side in 0..2{
            if self.copies.files[side].is_none(){let _=self.copies.reopen(side);}
        }
        self.copies.read_batch(ranges,max_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn forge_bnp2_two_persistent_lanes_one_source(){
        use std::{io::{Read,Write},net::{Ipv4Addr,SocketAddr,TcpListener}};
        let listener=TcpListener::bind((Ipv4Addr::LOCALHOST,0)).unwrap();
        let SocketAddr::V4(address)=listener.local_addr().unwrap()else{panic!("IPv4 expected")};
        let server=std::thread::spawn(move||{
            let mut tasks=Vec::new();
            for expected_reads in [3usize,2]{
                let (mut socket,_)=listener.accept().unwrap();
                socket.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
                tasks.push(std::thread::spawn(move||{
                    let data=b"abcdefgh";
                    let mut reads=Vec::new();
                    for i in 0..=expected_reads{
                        let mut h=[0;28];socket.read_exact(&mut h).unwrap();
                        assert_eq!(&h[..4],b"BNP2");
                        let op=u32::from_be_bytes(h[4..8].try_into().unwrap());
                        let off=u64::from_be_bytes(h[12..20].try_into().unwrap())as usize;
                        let n=u32::from_be_bytes(h[24..28].try_into().unwrap())as usize;
                        let mut path=vec![0;u32::from_be_bytes(h[20..24].try_into().unwrap())as usize];
                        socket.read_exact(&mut path).unwrap();assert_eq!(path,b"data");
                        let payload=if i==0{assert_eq!(op,2);&data[..0]}else{
                            assert_eq!(op,3);reads.push((off,n));&data[off..off+n]
                        };
                        let mut reply=[0;24];reply[..4].copy_from_slice(b"BNP2");
                        reply[8..12].copy_from_slice(&h[8..12]);
                        reply[12..20].copy_from_slice(&8u64.to_be_bytes());
                        reply[20..24].copy_from_slice(&(payload.len()as u32).to_be_bytes());
                        socket.write_all(&reply).unwrap();socket.write_all(payload).unwrap();
                    }
                    reads
                }));
            }
            tasks.into_iter().map(|t|t.join().unwrap()).collect::<Vec<_>>()
        });
        let endpoint=CopyEndpoint::BananaPipe(crate::bananapipe::Bnp2Location::new(address,"data".into()).unwrap());
        let (mut set,_)=FileCopySet::prepare_mixed_verified(&[endpoint],8,crate::disk_cache::key(b"abcdefgh")).unwrap();
        let ranges=[VerifiedFileRange{offset:0,length:4,expected:crate::disk_cache::key(b"abcd")},
            VerifiedFileRange{offset:4,length:4,expected:crate::disk_cache::key(b"efgh")}];
        set.set_forge_network_lanes(2);
        for strict in [true,false]{
            let reads=if strict{set.read_batch_advised(&ranges,8,false)}else{set.read_forge_batch(&ranges,8,false)}.unwrap();
            assert_eq!(reads.into_iter().map(|r|r.bytes).collect::<Vec<_>>().concat(),b"abcdefgh");
            assert_eq!(set.mode(),CopyMode::Single);
            assert_eq!(set.last_network_lanes(),2);
        }
        assert_eq!(set.statistics().len(),1);
        assert_eq!(set.statistics()[0].verified_bytes,16);
        drop(set);
        let reads=server.join().unwrap();
        assert_eq!(reads[0],vec![(0,8),(0,4),(0,4)]);
        assert_eq!(reads[1],vec![(4,4),(4,4)]);
    }
    #[test] fn ordinary_copy_set_modes_and_digest_recovery(){
        let dir=std::env::temp_dir().join(format!("monkey-copy-set-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&dir).unwrap();
        struct Temp(std::path::PathBuf);
        impl Drop for Temp{fn drop(&mut self){let _=std::fs::remove_dir_all(&self.0);}}
        let t=Temp(dir);
        let paths:Vec<_>=(0..3).map(|i|t.0.join(format!("copy-{i}"))).collect();
        for p in &paths{std::fs::write(p,b"abcdefgh").unwrap();}
        let ranges:Vec<_>=b"abcdefgh".chunks(2).enumerate().map(|(i,b)|VerifiedFileRange{
            offset:(i*2)as u64,length:2,expected:crate::disk_cache::key(b),
        }).collect();
        for (n,mode) in [(1,CopyMode::Single),(2,CopyMode::Dual),(3,CopyMode::MultiSource)]{
            let mut set=FileCopySet::open(&paths[..n]).unwrap();
            assert_eq!(set.mode(),mode);
            assert!(set.read_batch(&ranges,7).is_err());
            assert_eq!(set.read_batch(&ranges,8).unwrap().concat(),b"abcdefgh");
            assert_eq!(set.statistics().iter().map(|s|s.verified_bytes).sum::<u64>(),8);
        }
        let mut set=FileCopySet::open(&paths[..1]).unwrap();
        std::fs::write(&paths[0],b"badxxxxx").unwrap();
        assert!(set.read_batch(&ranges,8).is_err());
        assert_eq!(set.mode(),CopyMode::Single);
        std::fs::write(&paths[0],b"abcdefgh").unwrap();
        set.reopen(0).unwrap();
        assert_eq!(set.read_batch(&ranges,8).unwrap().concat(),b"abcdefgh");
        let mut set=FileCopySet::open(&paths).unwrap();
        std::fs::write(&paths[0],b"badxxxxx").unwrap();
        std::fs::write(&paths[1],b"badxxxxx").unwrap();
        assert_eq!(set.read_batch(&ranges,8).unwrap().concat(),b"abcdefgh");
        // A common damaged range must fail; unrelated independently
        // verified ranges remain checkable. Actual handle length changes
        // still quarantine the corresponding copy.
        for p in &paths{std::fs::write(p,b"XXcdefgh").unwrap();}
        let mut set=FileCopySet::open(&paths).unwrap();
        assert_eq!(set.read_batch(&ranges[..1],2).unwrap_err().kind(),io::ErrorKind::InvalidData);
        assert_eq!(set.mode(),CopyMode::MultiSource);
        assert_eq!(set.read_batch(&ranges[1..],6).unwrap().concat(),b"cdefgh");
        let mut one=FileCopySet::open(&paths[..1]).unwrap();
        std::fs::write(&paths[0],b"short").unwrap();
        assert!(one.read_batch(&ranges[1..],6).is_err());
        assert_eq!(one.mode(),CopyMode::Unavailable);
    }
    #[test] fn exact_range() {
        let mut s = MemorySource(b"abcdef");
        assert_eq!(read_bounded(&mut s, 2, 3, 3).unwrap(), b"cde");
    }
    #[test] fn empty_at_end() {
        let mut s = MemorySource(b"abc");
        assert!(read_bounded(&mut s, 3, 0, 0).unwrap().is_empty());
    }
    #[test] fn range_errors() {
        let mut s = MemorySource(b"abc");
        assert_eq!(read_bounded(&mut s, 2, 2, 8).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        assert!(read_bounded(&mut s, u64::MAX, 1, 8).is_err());
    }
    #[test] fn changed_length_rejects_completed_read(){
        struct Changing(u64);
        impl ReadSource for Changing{
            fn len(&self)->u64{self.0}
            fn read_exact_at(&mut self,_:u64,b:&mut[u8])->io::Result<()>{
                b.fill(7);
                self.0+=1;
                Ok(())
            }
        }
        let mut s=Changing(4);
        assert_eq!(read_bounded(&mut s,0,2,2).unwrap_err().kind(),io::ErrorKind::InvalidData);
    }
    #[test] fn open_handle_length_validation(){
        let path=std::env::temp_dir().join(format!("monkey-length-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::write(&path,b"abc").unwrap();
        let file=FileSource::open(&path).unwrap();
        file.validate_length().unwrap();
        std::fs::write(&path,b"abcd").unwrap();
        assert_eq!(file.validate_length().unwrap_err().kind(),io::ErrorKind::InvalidData);
        drop(file);
        std::fs::remove_file(path).unwrap();
    }
    #[test] fn budget() {
        let mut s = MemorySource(b"abc");
        assert_eq!(read_bounded(&mut s, 0, 3, 2).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }
}

#[cfg(test)]
mod volume_proof_tests{
    use super::*;
    #[test]
    fn retained_window_evidence_rejects_changed_bytes(){
        let p=std::env::temp_dir().join(format!("volume-proof-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let mut bytes=vec![7u8;PROOF_WINDOW+16];
        std::fs::write(&p,&bytes).unwrap();
        let mut f=FileSource::open(&p).unwrap();
        let proof=VolumeProof::build(&mut f,Some(crate::disk_cache::key(&bytes)),2).unwrap();
        assert_eq!(proof.count(),2);
        let mut out=[0;8];
        proof.reader(&mut f).unwrap().read(PROOF_WINDOW as u64-4,&mut out).unwrap();
        assert_eq!(out,[7;8]);
        bytes[PROOF_WINDOW+1]=8;
        std::fs::write(&p,&bytes).unwrap();
        assert!(proof.reader(&mut f).unwrap().read(PROOF_WINDOW as u64,&mut out).is_err());
        assert!(proof.reader(&mut f).unwrap().read(0,&mut out).is_ok());
        drop(f);std::fs::remove_file(p).unwrap();
    }
}
