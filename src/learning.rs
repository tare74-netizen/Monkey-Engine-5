// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded advisory telemetry for ordinary data workloads. Never writes cache data.
use crate::disk_cache::Key;
use std::collections::{BTreeMap,VecDeque};
#[derive(Debug,Clone,Copy,Default,PartialEq,Eq)]
pub struct Evidence{pub reads:u64,pub slow_reads:u64,pub total_wait_us:u64}
/// Aggregate statistics suitable for sharing without content identifiers.
#[derive(Debug,Clone,Copy,Default,PartialEq,Eq)]
pub struct LearningReport{
    pub tracked_entries:usize,
    pub reads:u64,
    pub slow_reads:u64,
    pub total_wait_us:u64,
    pub slow_threshold_us:u64,
    pub dropped_observations:u64,
}

impl LearningReport {
    fn validate(&self) -> std::io::Result<()> {
        if self.slow_reads > self.reads || self.tracked_entries as u64 > self.reads
            || self.slow_threshold_us == 0
            || (self.reads == 0 && self.total_wait_us != 0)
            || (self.reads > 0 && self.tracked_entries == 0)
            || self.total_wait_us < self.slow_reads.saturating_mul(self.slow_threshold_us) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid learning report"));
        }
        Ok(())
    }
    /// Combine independent reporting intervals only when their slow-read
    /// thresholds match. Entry counts are summed, not deduplicated.
    pub fn combine_intervals(self, other: Self) -> std::io::Result<Self> {
        self.validate()?;
        other.validate()?;
        if self.slow_threshold_us != other.slow_threshold_us {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput,
                "different slow-read thresholds"));
        }
        let overflow = || std::io::Error::other("report counter overflow");
        Ok(Self {
            tracked_entries: self.tracked_entries.checked_add(other.tracked_entries).ok_or_else(overflow)?,
            reads: self.reads.checked_add(other.reads).ok_or_else(overflow)?,
            slow_reads: self.slow_reads.checked_add(other.slow_reads).ok_or_else(overflow)?,
            total_wait_us: self.total_wait_us.checked_add(other.total_wait_us).ok_or_else(overflow)?,
            slow_threshold_us: self.slow_threshold_us,
            dropped_observations: self.dropped_observations.checked_add(other.dropped_observations).ok_or_else(overflow)?,
        })
    }
    /// Read an anonymous report for inspection, not as restored learning state.
    pub fn load_snapshot(path: &std::path::Path) -> std::io::Result<Self> {
        use std::io::{self, Read};
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid learning report");
        let meta = std::fs::symlink_metadata(path)?;
        if !meta.file_type().is_file() || meta.len() > 4096 { return Err(invalid()); }
        let mut input = String::new();
        let file=std::fs::File::open(path)?;
        let opened=file.metadata()?;
        if !opened.is_file()||opened.len()!=meta.len(){return Err(invalid());}
        (&file).take(4097).read_to_string(&mut input)?;
        if input.len() as u64!=opened.len()||file.metadata()?.len()!=opened.len()||!input.ends_with('\n'){return Err(invalid());}
        let mut lines = input.lines();
        if lines.next() != Some("MONKEY-LEARNING-REPORT-1") { return Err(invalid()); }
        let mut value = |name: &str| -> io::Result<u64> {
            let (k,v) = lines.next().and_then(|l| l.split_once('=')).ok_or_else(invalid)?;
            if k != name || v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid());
            }
            v.parse().map_err(|_| invalid())
        };
        let report = Self {
            tracked_entries: usize::try_from(value("tracked_entries")?).map_err(|_| invalid())?,
            reads: value("reads")?,
            slow_reads: value("slow_reads")?,
            total_wait_us: value("total_wait_us")?,
            slow_threshold_us: value("slow_threshold_us")?,
            dropped_observations: value("dropped_observations")?,
        };
        if lines.next().is_some() { return Err(invalid()); }
        report.validate()?;
        Ok(report)
    }
    pub fn save_snapshot(
        &self,
        path: &std::path::Path,
    ) -> std::io::Result<()> {
        use std::io::Write;
        self.validate()?;

        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path)?;

        // A final newline is required by the reader. A partial write is
        // never presented as a successfully saved report.
        let result = (|| -> std::io::Result<()> {
            writeln!(file, "MONKEY-LEARNING-REPORT-1")?;
            writeln!(file, "tracked_entries={}", self.tracked_entries)?;
            writeln!(file, "reads={}", self.reads)?;
            writeln!(file, "slow_reads={}", self.slow_reads)?;
            writeln!(file, "total_wait_us={}", self.total_wait_us)?;
            writeln!(file, "slow_threshold_us={}", self.slow_threshold_us)?;
            writeln!(file, "dropped_observations={}", self.dropped_observations)?;
            file.sync_all()
        })();
        drop(file);
        // Caller owns the private destination directory exclusively.
        if result.is_err() { let _ = std::fs::remove_file(path); }
        result
    }
}

/// Compact source-specific evidence, not a second block geometry map.
/// The low bit is the newest of at most eight successful observations.
#[derive(Debug,Clone,Copy,Default,PartialEq,Eq)]
pub struct BlockSignal{samples:u8,mask:u8,last_wait_us:u64}
impl BlockSignal{
    fn observe(&mut self,slow:bool,wait_us:u64){
        self.samples=self.samples.saturating_add(1).min(8);
        self.mask=(self.mask<<1)|u8::from(slow);
        self.last_wait_us=wait_us;
    }
    pub fn slow_count(&self)->u32{self.mask.count_ones()}
    fn valid(&self,threshold:u64)->bool{
        self.samples<=8&&u16::from(self.mask)<(1u16<<self.samples)&&
            if self.samples==0{self.last_wait_us==0}else{(self.mask&1!=0)==(self.last_wait_us>=threshold)}
    }
}
#[derive(Debug,Clone,Copy,Default,PartialEq,Eq)]
pub struct BlockEvidence{pub local:BlockSignal,pub lan:BlockSignal}
impl BlockEvidence{
    fn has_signal(&self)->bool{self.local.mask!=0||self.lan.mask!=0}
    fn repeated(&self)->bool{self.local.slow_count()>=3||self.lan.slow_count()>=3}
}
type BlockIdentity=(Key,u32);
const BLOCK_EVIDENCE_MAX:usize=1024;
const BLOCK_EVIDENCE_RECORD:usize=56;
const DEMAND_RECORD:usize=52;
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
struct Demand{reads:u64,next:u32,votes:u32}
pub struct Learning{
    demand:BTreeMap<BlockIdentity,Demand>,
    demand_order:VecDeque<BlockIdentity>,
    last_request:Option<BlockIdentity>,
    blocks:BTreeMap<BlockIdentity,BlockEvidence>,
    block_order:VecDeque<BlockIdentity>,
    block_changes:u64,
    entries:BTreeMap<Key,Evidence>,
    // FIFO admission order, also serialized in the existing record format.
    order:VecDeque<Key>,
    max_entries:usize,
    slow_us:u64,
    dropped:u64,
    // Aggregates are maintained on observation, not by scanning on status.
    reads:u128,
    slow_reads:u128,
    total_wait_us:u128,
}
/// Private, source-independent Learning state name for a verified archive revision.
/// The same digest is used for matching local and network sources.
pub fn revision_profile_path(root:&std::path::Path,revision:&Key)->std::path::PathBuf{
    use std::fmt::Write;
    let mut name=String::from("learning-");
    for byte in revision{write!(&mut name,"{byte:02x}").expect("write string");}
    name.push_str(".v1");root.join(name)
}
impl Learning{
    pub fn new(max_entries:usize,slow_us:u64)->Self{
        Self{demand:BTreeMap::new(),demand_order:VecDeque::new(),last_request:None,blocks:BTreeMap::new(),block_order:VecDeque::new(),block_changes:0,entries:BTreeMap::new(),order:VecDeque::new(),max_entries,slow_us:slow_us.max(1),dropped:0,
            reads:0,slow_reads:0,total_wait_us:0}
    }
    /// Open an explicitly selected private ordinary-data profile.
    /// Only a genuinely absent state file starts empty; invalid files fail closed.
    pub fn open_profile(path:&std::path::Path,max_entries:usize,slow_us:u64)->std::io::Result<Self>{
        use std::{fs,io};
        if !(1..=65536).contains(&max_entries)||slow_us==0{
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"learning profile bounds"));
        }
        if path.file_name().and_then(|n|n.to_str()).is_none(){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"state filename"));
        }
        let mut learning=Self::new(max_entries,slow_us);
        match fs::symlink_metadata(path){
            Ok(_)=>learning.restore_state(path)?,
            Err(e) if e.kind()==io::ErrorKind::NotFound=>{
                let parent=path.parent().filter(|p|!p.as_os_str().is_empty())
                    .unwrap_or_else(||std::path::Path::new("."));
                if !fs::metadata(parent)?.is_dir(){
                    return Err(io::Error::new(io::ErrorKind::InvalidInput,"profile directory required"));
                }
            }
            Err(e)=>return Err(e),
        }
        Ok(learning)
    }
    /// Observe successful physical reads only. Retain at most max_entries
    /// distinct keys. Oldest admitted evidence rotates out when full.
    /// Dropped observations count evicted reads and zero-capacity rejects.
    pub fn observe(&mut self,k:Key,wait_us:u64){
        if self.max_entries==0{
            self.dropped=self.dropped.saturating_add(1);return;
        }
        if !self.entries.contains_key(&k){
            if self.entries.len()>=self.max_entries{
                let old=self.order.pop_front().expect("learning admission order");
                let e=self.entries.remove(&old).expect("learning admission entry");
                self.reads-=u128::from(e.reads);
                self.slow_reads-=u128::from(e.slow_reads);
                self.total_wait_us-=u128::from(e.total_wait_us);
                self.dropped=self.dropped.saturating_add(e.reads);
            }
            self.order.push_back(k);
        }
        let e=self.entries.entry(k).or_default();
        let before=*e;
        e.reads=e.reads.saturating_add(1);
        e.total_wait_us=e.total_wait_us.saturating_add(wait_us);
        if wait_us>=self.slow_us{e.slow_reads=e.slow_reads.saturating_add(1);}
        self.reads+=u128::from(e.reads-before.reads);
        self.slow_reads+=u128::from(e.slow_reads-before.slow_reads);
        self.total_wait_us+=u128::from(e.total_wait_us-before.total_wait_us);
    }
    /// Physical source timing is independent of the runtime observer.
    /// Aggregate observations are
    /// not incremented here. Eight later fast observations age out a signal.
    pub fn observe_title_block(&mut self,revision:Key,ordinal:u32,network:bool,wait_us:u64){
        let max=self.max_entries.min(BLOCK_EVIDENCE_MAX);
        if max==0||ordinal>=4_000_000{return;}
        let identity=(revision,ordinal);
        let slow=wait_us>=self.slow_us;
        if !self.blocks.contains_key(&identity){
            if !slow{return;}
            if self.blocks.len()>=max{
                let oldest=self.block_order.pop_front().expect("block evidence admission order");
                self.blocks.remove(&oldest);
            }
            self.block_order.push_back(identity);
        }
        let evidence=self.blocks.entry(identity).or_default();
        let before=*evidence;
        let signal=if network{&mut evidence.lan}else{&mut evidence.local};
        signal.observe(slow,wait_us);
        if *evidence!=before{self.block_changes=self.block_changes.saturating_add(1);}
        if !evidence.has_signal(){
            self.blocks.remove(&identity);
            self.block_order.retain(|k|*k!=identity);
        }
    }
    // Successful demand only, including RAM hits. Latency signals remain independent.
    pub(crate) fn demand_read(&mut self,revision:Key,ordinal:u32){
        let max=self.max_entries.min(BLOCK_EVIDENCE_MAX);
        if max==0||ordinal>=4_000_000{return;}
        let id=(revision,ordinal);
        if let Some(prev)=self.last_request.filter(|p|p.0==revision&&*p!=id){
            if let Some(d)=self.demand.get_mut(&prev){
                // Bounded majority candidate, not an instruction to prefetch.
                if d.votes==0{d.next=ordinal;}
                if d.next==ordinal{d.votes=d.votes.saturating_add(1);}else{d.votes-=1;}
            }
        }
        if !self.demand.contains_key(&id){
            if self.demand.len()>=max{
                // Prefer dropping a one-off scan over a frequently requested block.
                // Inspect a bounded window even when every retained block is hot.
                let victim=self.demand_order.iter().take(8).enumerate()
                    .min_by_key(|(_,k)|self.demand[*k].reads).map(|(i,_)|i).unwrap_or(0);
                let old=self.demand_order.remove(victim).expect("demand order");
                self.demand.remove(&old);
            }
            self.demand_order.push_back(id);
        }
        let d=self.demand.entry(id).or_default();
        d.reads=d.reads.saturating_add(1);
        self.last_request=Some(id);
        self.block_changes=self.block_changes.saturating_add(1);
    }
    pub fn frequent_blocks(&self,revision:Key)->Vec<(u32,u64,Option<u32>)>{
        let mut rows=self.demand.iter().filter(|((r,_),d)|*r==revision&&d.reads>=2)
            .map(|((_,n),d)|(*n,d.reads,(d.votes>=2).then_some(d.next))).collect::<Vec<_>>();
        rows.sort_unstable_by_key(|&(n,reads,_)|(std::cmp::Reverse(reads),n));
        rows.truncate(16);rows
    }
    pub fn block_changes(&self)->u64{self.block_changes}
    pub(crate) fn priority(&self,revision:Key,n:u32)->u64{
        let id=(revision,n);
        let Some(e)=self.blocks.get(&id).filter(|e|e.repeated())else{return 0;};
        let slow=e.local.slow_count().max(e.lan.slow_count());
        self.demand.get(&id).map_or(1,|d|d.reads).saturating_mul(u64::from(slow))
    }
    pub fn problem_blocks(&self,revision:Key,limit:usize)->Vec<(u32,BlockEvidence)>{
        let mut rows=self.blocks.iter().filter(|((r,_),e)|*r==revision&&e.repeated())
            .map(|((_,n),e)|(*n,*e)).collect::<Vec<_>>();
        rows.sort_unstable_by_key(|&(n,_)|(std::cmp::Reverse(self.priority(revision,n)),n));
        rows.truncate(limit.min(BLOCK_EVIDENCE_MAX));rows
    }
    pub fn evidence(&self,k:&Key)->Option<Evidence>{self.entries.get(k).copied()}
    pub fn repeated_wait(&self,k:&Key)->bool{
        self.evidence(k).is_some_and(|e|e.slow_reads>=3)
    }
    /// Number of retained observations' distinct content identifiers.
    /// This does not expose the identifiers themselves.
    pub fn tracked_entries(&self)->usize{self.entries.len()}
    pub fn entry_limit(&self)->usize{self.max_entries}
    /// Reporting only: no content identities, paths or cache recommendations.
    pub fn report(&self)->LearningReport{
        LearningReport{tracked_entries:self.entries.len(),slow_threshold_us:self.slow_us,
            dropped_observations:self.dropped,reads:self.reads.min(u64::MAX as u128)as u64,
            slow_reads:self.slow_reads.min(u64::MAX as u128)as u64,
            total_wait_us:self.total_wait_us.min(u64::MAX as u128)as u64}
    }
    /// Private, explicitly saved state for ordinary immutable data.
    /// Unlike an anonymous report, this contains content identifiers.
    /// Never grants write permission or starts background work.
    pub fn save_state(&self,path:&std::path::Path)->std::io::Result<()>{
        use std::{fs,io::{self,Write},sync::atomic::{AtomicU64,Ordering}};
        static NEXT:AtomicU64=AtomicU64::new(0);
        if !(1..=65536).contains(&self.max_entries){return Err(io::Error::new(io::ErrorKind::InvalidInput,"learning state limit"));}
        let v3=!self.demand.is_empty();
        let extra=if !v3&&self.blocks.is_empty(){0}else{4+self.blocks.len()*BLOCK_EVIDENCE_RECORD};
        let mut bytes=Vec::with_capacity(36+self.entries.len()*56+extra);
        bytes.extend_from_slice(if v3{b"MLRN0003"}else if extra==0{b"MLRN0001"}else{b"MLRN0002"});
        bytes.extend_from_slice(&(self.max_entries as u32).to_le_bytes());
        bytes.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&self.slow_us.to_le_bytes());
        bytes.extend_from_slice(&self.dropped.to_le_bytes());
        for k in &self.order{
            let e=&self.entries[k];
            bytes.extend_from_slice(k);
            bytes.extend_from_slice(&e.reads.to_le_bytes());
            bytes.extend_from_slice(&e.slow_reads.to_le_bytes());
            bytes.extend_from_slice(&e.total_wait_us.to_le_bytes());
        }
        if extra!=0{
            bytes.extend_from_slice(&(self.blocks.len()as u32).to_le_bytes());
            for (revision,ordinal) in &self.block_order{
                let e=self.blocks[&(*revision,*ordinal)];
                bytes.extend_from_slice(revision);bytes.extend_from_slice(&ordinal.to_le_bytes());
                bytes.extend_from_slice(&[e.local.samples,e.local.mask,e.lan.samples,e.lan.mask]);
                bytes.extend_from_slice(&e.local.last_wait_us.to_le_bytes());
                bytes.extend_from_slice(&e.lan.last_wait_us.to_le_bytes());
            }
        }
        if v3{
            bytes.extend_from_slice(&(self.demand.len()as u32).to_le_bytes());
            for (rev,n) in &self.demand_order{
                let d=self.demand[&(*rev,*n)];
                bytes.extend_from_slice(rev);bytes.extend_from_slice(&n.to_le_bytes());
                bytes.extend_from_slice(&d.reads.to_le_bytes());
                bytes.extend_from_slice(&d.next.to_le_bytes());bytes.extend_from_slice(&d.votes.to_le_bytes());
            }
        }
        let crc=crc32fast::hash(&bytes);
        bytes.extend_from_slice(&crc.to_le_bytes());
        match fs::symlink_metadata(path){
            Ok(m) if !m.file_type().is_file()=>return Err(io::Error::new(io::ErrorKind::InvalidInput,"state destination")),
            Ok(_)=>{},
            Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
            Err(e)=>return Err(e),
        }
        let name=path.file_name().and_then(|n|n.to_str()).ok_or_else(||io::Error::new(io::ErrorKind::InvalidInput,"state filename"))?;
        let temp=path.with_file_name(format!(".{name}-{}-{}.pending",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
        let mut options=fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]{
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file=options.open(&temp)?;
        let result=(||->io::Result<()>{
            file.write_all(&bytes)?;file.sync_all()?;drop(file);fs::rename(&temp,path)?;
            let parent=path.parent().filter(|p|!p.as_os_str().is_empty()).unwrap_or_else(||std::path::Path::new("."));
            fs::File::open(parent)?.sync_all()
        })();
        if result.is_err(){let _=fs::remove_file(&temp);}
        result
    }
    /// Restore the same explicitly selected profile and configuration.
    /// On any error the current observations remain intact.
    pub fn restore_state(&mut self,path:&std::path::Path)->std::io::Result<()>{
        use std::{fs,io::{self,Read}};
        const MAX:usize=44+65536*56+BLOCK_EVIDENCE_MAX*(BLOCK_EVIDENCE_RECORD+DEMAND_RECORD);
        let invalid=||io::Error::new(io::ErrorKind::InvalidData,"invalid or incompatible learning state");
        let meta=fs::symlink_metadata(path)?;
        if !meta.file_type().is_file()||meta.len()<36||meta.len()>MAX as u64{return Err(invalid());}
        let mut bytes=vec![0;meta.len() as usize];
        let mut file=fs::File::open(path)?;
        let opened=file.metadata()?;
        if !opened.is_file()||opened.len()!=meta.len(){return Err(invalid());}
        file.read_exact(&mut bytes)?;
        let mut extra=[0u8;1];
        if file.read(&mut extra)?!=0||file.metadata()?.len()!=opened.len(){return Err(invalid());}
        let v3=&bytes[..8]==b"MLRN0003";
        let v2=match &bytes[..8]{b"MLRN0001"=>false,b"MLRN0002"|b"MLRN0003"=>true,_=>return Err(invalid())};
        let u32_at=|i:usize|u32::from_le_bytes(bytes[i..i+4].try_into().unwrap());
        let u64_at=|i:usize|u64::from_le_bytes(bytes[i..i+8].try_into().unwrap());
        let max=u32_at(8) as usize;let count=u32_at(12) as usize;let slow=u64_at(16);
        if max!=self.max_entries||!(1..=65536).contains(&max)||count>max||slow!=self.slow_us{return Err(invalid());}
        let base=36+count*56;
        if (!v2&&bytes.len()!=base)||(v2&&bytes.len()<base+4){return Err(invalid());}
        let block_count=if v2{u32_at(base-4)as usize}else{0};
        if v2&&((!v3&&block_count==0)||block_count>max.min(BLOCK_EVIDENCE_MAX)){return Err(invalid());}
        let end=base+block_count*BLOCK_EVIDENCE_RECORD;
        let mut demand=BTreeMap::new();
        let mut demand_order=VecDeque::new();
        if v3{
            if bytes.len()<end+8{return Err(invalid());}
            let count=u32_at(end)as usize;
            if count==0||count>max.min(BLOCK_EVIDENCE_MAX)||bytes.len()!=end+8+count*DEMAND_RECORD{return Err(invalid());}
            for i in 0..count{
                let at=end+4+i*DEMAND_RECORD;
                let id:BlockIdentity=(bytes[at..at+32].try_into().unwrap(),u32_at(at+32));
                let d=Demand{reads:u64_at(at+36),next:u32_at(at+44),votes:u32_at(at+48)};
                if id.1>=4_000_000||d.next>=4_000_000||d.reads==0||u64::from(d.votes)>d.reads||
                    demand.insert(id,d).is_some(){return Err(invalid());}
                demand_order.push_back(id);
            }
        }else if v2&&bytes.len()!=end+4{return Err(invalid());}
        if crc32fast::hash(&bytes[..bytes.len()-4])!=u32_at(bytes.len()-4){return Err(invalid());}
        let mut entries=BTreeMap::new();
        let mut order=VecDeque::with_capacity(count);
        for i in 0..count{
            let at=32+i*56;
            let k:Key=bytes[at..at+32].try_into().unwrap();
            let e=Evidence{reads:u64_at(at+32),slow_reads:u64_at(at+40),total_wait_us:u64_at(at+48)};
            if e.reads==0||e.slow_reads>e.reads||e.total_wait_us<e.slow_reads.saturating_mul(slow)
                ||entries.insert(k,e).is_some(){return Err(invalid());}
            order.push_back(k);
        }
        let (reads,slow_reads,total_wait_us)=entries.values().fold((0u128,0u128,0u128),|a,e|(
            a.0+u128::from(e.reads),a.1+u128::from(e.slow_reads),
            a.2+u128::from(e.total_wait_us)));
        let mut blocks=BTreeMap::new();
        let mut block_order=VecDeque::with_capacity(block_count);
        for i in 0..block_count{
            let at=base+i*BLOCK_EVIDENCE_RECORD;
            let revision:Key=bytes[at..at+32].try_into().unwrap();
            let ordinal=u32_at(at+32);
            let e=BlockEvidence{
                local:BlockSignal{samples:bytes[at+36],mask:bytes[at+37],last_wait_us:u64_at(at+40)},
                lan:BlockSignal{samples:bytes[at+38],mask:bytes[at+39],last_wait_us:u64_at(at+48)},
            };
            let identity=(revision,ordinal);
            if ordinal>=4_000_000||!e.has_signal()||!e.local.valid(slow)||!e.lan.valid(slow)||
                blocks.insert(identity,e).is_some(){return Err(invalid());}
            block_order.push_back(identity);
        }
        if self.demand!=demand||self.blocks!=blocks||self.block_order!=block_order{self.block_changes=self.block_changes.saturating_add(1);}
        self.demand=demand;self.demand_order=demand_order;self.last_request=None;
        self.blocks=blocks;self.block_order=block_order;
        self.entries=entries;self.order=order;self.dropped=u64_at(24);
        self.reads=reads;self.slow_reads=slow_reads;self.total_wait_us=total_wait_us;
        Ok(())
    }
    pub fn clear(&mut self){
        if !self.demand.is_empty()||!self.blocks.is_empty(){self.block_changes=self.block_changes.saturating_add(1);}
        self.demand.clear();self.demand_order.clear();self.last_request=None;
        self.entries.clear();self.order.clear();self.blocks.clear();self.block_order.clear();self.dropped=0;
        self.reads=0;self.slow_reads=0;self.total_wait_us=0;
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test] fn independent_interval_totals(){
        let mut a=Learning::new(4,100);a.observe([1;32],200);a.observe([1;32],20);
        let mut b=Learning::new(4,100);b.observe([1;32],300);
        let r=a.report().combine_intervals(b.report()).unwrap();
        assert_eq!(r.tracked_entries,2);
        assert_eq!(r.reads,3);
        assert_eq!(r.slow_reads,2);
        assert_eq!(r.total_wait_us,520);
        assert!(r.combine_intervals(Learning::new(4,50).report()).is_err());
        let saturated=LearningReport{total_wait_us:u64::MAX,..r};
        assert!(saturated.combine_intervals(b.report()).is_err());
    }
    #[test] fn snapshot_roundtrip_and_rejection(){
        let dir=std::env::temp_dir().join(format!("monkey-learning-report-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&dir).unwrap();
        let path=dir.join("report");
        let mut l=Learning::new(4,100);l.observe([1;32],200);
        let report=l.report();
        report.save_snapshot(&path).unwrap();
        assert_eq!(LearningReport::load_snapshot(&path).unwrap(),report);
        assert!(report.save_snapshot(&path).is_err());
        let invalid=LearningReport{slow_reads:2,..report};
        assert!(invalid.save_snapshot(&dir.join("invalid")).is_err());
        assert!(!dir.join("invalid").exists());
        let original=std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path,original.trim_end_matches('\n')).unwrap();
        assert!(LearningReport::load_snapshot(&path).is_err());
        std::fs::write(&path,original.replace("slow_reads=1","slow_reads=2")).unwrap();
        assert!(LearningReport::load_snapshot(&path).is_err());
        std::fs::write(&path,"MONKEY-LEARNING-REPORT-1\n").unwrap();
        assert!(LearningReport::load_snapshot(&path).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test] fn private_state_restore_preserves_observations_on_error(){
        let dir=std::env::temp_dir().join(format!("monkey-learning-state-check-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&dir).unwrap();
        let path=dir.join("profile");
        let mut original=Learning::new(1,100);
        original.observe([1;32],250);
        original.observe([2;32],50);
        original.save_state(&path).unwrap();
        let mut restored=Learning::open_profile(&path,1,100).unwrap();
        assert_eq!(restored.report(),original.report());
        assert_eq!(restored.tracked_entries(),1);
        assert_eq!(restored.entry_limit(),1);
        assert_eq!(restored.evidence(&[2;32]),original.evidence(&[2;32]));
        assert!(Learning::open_profile(&path,2,100).is_err());
        assert!(Learning::open_profile(&path,1,200).is_err());
        let before=restored.report();
        let mut damaged=std::fs::read(&path).unwrap();
        damaged[32]^=1;
        std::fs::write(&path,damaged).unwrap();
        assert!(restored.restore_state(&path).is_err());
        assert_eq!(restored.report(),before);
        assert_eq!(restored.evidence(&[2;32]),original.evidence(&[2;32]));
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test] fn direct_demand_survives_reopen_and_prioritizes_slow_blocks(){
        let rev=[5;32];
        let path=std::env::temp_dir().join(format!("mm-demand-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let mut l=Learning::new(8,100);
        for n in [9,7,9,7,9,7,2]{l.demand_read(rev,n);}
        assert_eq!(l.report().reads,0);
        l.save_state(&path).unwrap();
        let mut r=Learning::open_profile(&path,8,100).unwrap();
        assert!(r.problem_blocks(rev,16).is_empty());
        assert!(r.frequent_blocks([6;32]).is_empty());
        assert!(r.frequent_blocks(rev).contains(&(9,3,Some(7))));
        for _ in 0..3{
            r.observe_title_block(rev,2,true,200);
            r.observe_title_block(rev,9,false,150);
        }
        assert_eq!(r.problem_blocks(rev,1)[0].0,9);
        r.save_state(&path).unwrap();
        let restored=Learning::open_profile(&path,8,100).unwrap();
        assert_eq!(restored.frequent_blocks(rev),r.frequent_blocks(rev));
        assert_eq!(restored.problem_blocks(rev,16),r.problem_blocks(rev,16));
        std::fs::remove_file(path).unwrap();
    }
    #[test] fn source_specific_block_evidence_persists_without_duplicate_reads(){
        let dir=std::env::temp_dir().join(format!("monkey-block-learning-{}-{}",
            std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&dir).unwrap();let path=dir.join("profile");
        let mut l=Learning::new(2,100);let revision=[7;32];
        for _ in 0..3{
            l.observe([1;32],150);l.observe_title_block(revision,42,true,150);
        }
        l.observe_title_block(revision,42,false,2);
        assert_eq!(l.report().reads,3);
        assert_eq!(l.problem_blocks(revision,16)[0].1.lan.slow_count(),3);
        assert!(l.problem_blocks([8;32],16).is_empty());
        l.save_state(&path).unwrap();
        let mut r=Learning::open_profile(&path,2,100).unwrap();
        assert_eq!(r.problem_blocks(revision,16),l.problem_blocks(revision,16));
        assert_eq!(r.report(),l.report());
        let before=r.problem_blocks(revision,16);
        let changes=r.block_changes();
        let mut bytes=std::fs::read(&path).unwrap();bytes[40]^=1;std::fs::write(&path,bytes).unwrap();
        assert!(r.restore_state(&path).is_err());assert_eq!(r.problem_blocks(revision,16),before);
        for _ in 0..8{r.observe_title_block(revision,42,true,5);}
        assert!(r.block_changes()>changes);
        assert!(r.problem_blocks(revision,16).is_empty());
        r.save_state(&path).unwrap();
        assert_eq!(&std::fs::read(&path).unwrap()[..8],b"MLRN0001");
        assert_eq!(Learning::open_profile(&path,2,100).unwrap().report(),l.report());
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test] fn admission_order_survives_checkpoint(){
        let dir=std::env::temp_dir().join(format!("monkey-learning-order-{}-{}",
            std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&dir).unwrap();
        let path=dir.join("profile");
        let mut l=Learning::new(2,10);
        l.observe([9;32],20);l.observe([1;32],30);l.observe([9;32],40);
        l.save_state(&path).unwrap();
        let mut r=Learning::open_profile(&path,2,10).unwrap();
        r.observe([5;32],50);
        assert!(r.evidence(&[9;32]).is_none());
        assert!(r.evidence(&[1;32]).is_some());
        assert!(r.evidence(&[5;32]).is_some());
        assert_eq!(r.report().reads,2);
        assert_eq!(r.report().total_wait_us,80);
        assert_eq!(r.report().dropped_observations,2);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test] fn repeated_observations_only(){
        let mut l=Learning::new(1,100);let k=[1;32];
        l.observe(k,20);l.observe(k,100);l.observe(k,100);
        assert!(!l.repeated_wait(&k));l.observe(k,100);
        assert!(l.repeated_wait(&k));assert_eq!(l.evidence(&k).unwrap().reads,4);
        l.observe([2;32],200);assert!(l.evidence(&k).is_none());
        assert_eq!(l.evidence(&[2;32]).unwrap().reads,1);
        assert_eq!(l.report(),LearningReport{tracked_entries:1,reads:1,slow_reads:1,total_wait_us:200,slow_threshold_us:100,dropped_observations:4});
        l.clear();assert!(!l.repeated_wait(&k));
        assert_eq!(l.report().reads,0);assert_eq!(l.report().dropped_observations,0);
    }
}

#[cfg(test)]
mod aggregate_tests{
    use super::*;
    #[test]
    fn aggregate_counters_follow_retained_observations(){
        let mut l=Learning::new(1,10);
        l.observe([1;32],2);l.observe([1;32],10);l.observe([2;32],50);
        assert_eq!(l.report(),LearningReport{tracked_entries:1,reads:1,slow_reads:1,
            total_wait_us:50,slow_threshold_us:10,dropped_observations:2});
        l.clear();
        assert_eq!(l.report(),LearningReport{slow_threshold_us:10,..LearningReport::default()});
    }
}

#[cfg(test)]
mod revision_profile_tests{
    #[test]
    fn revision_profiles_are_source_independent_and_distinct(){
        let root=std::path::Path::new("private");
        let a=super::revision_profile_path(root,&[0x12;32]);
        let b=super::revision_profile_path(root,&[0x13;32]);
        assert_eq!(a,root.join(format!("learning-{}.v1","12".repeat(32))));
        assert_ne!(a,b);
    }
}
