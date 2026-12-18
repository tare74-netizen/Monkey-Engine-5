// SPDX-License-Identifier: GPL-3.0-or-later
//! Generic ordinary multi-volume byte reader. Uses the existing Controller;
//! no platform lifecycle or executable preparation. Explicit trusted maps only.
use crate::{
    controller::{Controller,Error,Request},multivolume_manifest::{MultiVolumeManifest,VolumeBlock},
    settings::Settings,storage::{CopyEndpoint,CopyMode,CopyRejection,CopyRefresh,FileCopySet},
};
use std::{collections::BTreeMap,io,ops::Range};
pub const MAX_ENDPOINTS:usize=512;
pub struct PreparedVolumes{
    volumes:BTreeMap<u32,FileCopySet>,
    blocks:Vec<VolumeBlock>,
    ends:Vec<u64>,
    length:u64,
    settings:Settings,
    rejected:BTreeMap<u32,Vec<CopyRejection>>,
    cursor:Option<u32>,
    title:Option<(crate::title_cache::Title,Vec<u64>)>,
    forge_runtime:bool,
}
impl PreparedVolumes{
    /// Stage all required volumes before publishing the dataset.
    pub fn prepare(endpoints:&BTreeMap<u32,Vec<CopyEndpoint>>,manifest:MultiVolumeManifest,
        settings:Settings,record_budget:usize)->Result<Self,Error>{
        Self::prepare_reusing(endpoints,manifest,settings,record_budget,&mut BTreeMap::new())
    }
    /// Retain verified source handles only within the same explicitly selected archive session.
    pub(crate) fn prepare_reusing(endpoints:&BTreeMap<u32,Vec<CopyEndpoint>>,manifest:MultiVolumeManifest,
        settings:Settings,record_budget:usize,retained:&mut BTreeMap<u32,FileCopySet>)->Result<Self,Error>{
        let settings=settings.validate()?;
        manifest.validate(settings,record_budget)?;
        if endpoints.len()!=manifest.volumes.len(){return Err(Error::Integrity);}
        let mut count=0usize;
        for v in &manifest.volumes{
            let copies=endpoints.get(&v.id).ok_or(Error::Integrity)?;
            if !(1..=16).contains(&copies.len()){return Err(Error::Budget);}
            count=count.checked_add(copies.len()).ok_or(Error::Budget)?;
            if count>MAX_ENDPOINTS{return Err(Error::Budget);}
        }
        let mut volumes=BTreeMap::new();
        let mut rejected=BTreeMap::new();
        for v in &manifest.volumes{
            let (copies,errors)=match retained.remove(&v.id){
                Some(copies) if copies.matches_identity(v.length,v.sha256)=>(copies,Vec::new()),
                _=>FileCopySet::prepare_mixed_verified(endpoints.get(&v.id).ok_or(Error::Integrity)?,v.length,v.sha256)?,
            };
            volumes.insert(v.id,copies);
            rejected.insert(v.id,errors);
        }
        let mut ends=Vec::with_capacity(manifest.blocks.len());
        let mut logical=0u64;
        for b in &manifest.blocks{
            logical=logical.checked_add(b.request.decoded_len as u64).ok_or(Error::Budget)?;
            ends.push(logical);
        }
        // Keep the combined session endpoint count bounded, including dormant volumes.
        let active=volumes.values().map(|s|s.endpoints().len()+s.pending_count()).sum::<usize>();
        let mut occupied=active;
        retained.retain(|_,s|{let n=s.endpoints().len()+s.pending_count();
            if occupied.saturating_add(n)>MAX_ENDPOINTS{false}else{occupied+=n;true}});
        if active>MAX_ENDPOINTS{return Err(Error::Budget);}
        Ok(Self{volumes,blocks:manifest.blocks,ends,length:manifest.logical_length,settings,rejected,cursor:None,title:None,forge_runtime:false})
    }
    pub(crate) fn bind_title(&mut self,title:crate::title_cache::Title,ordinals:Vec<u64>)->Result<(),Error>{
        if ordinals.len()!=self.blocks.len()||ordinals.iter().any(|&n|n>=u64::from(title.blocks)){return Err(Error::Integrity);}
        self.title=Some((title,ordinals));Ok(())
    }
    pub(crate) fn enable_forge_runtime(&mut self)->Result<(),Error>{
        if self.title.is_none()||self.mode()==CopyMode::Unavailable{return Err(Error::Integrity);}
        self.forge_runtime=true;Ok(())
    }
    pub(crate) fn into_sources(self)->BTreeMap<u32,FileCopySet>{self.volumes}
    pub fn len(&self)->u64{self.length}
    pub fn is_empty(&self)->bool{self.length==0}
    pub fn block_count(&self)->usize{self.blocks.len()}
    pub fn volume_count(&self)->usize{self.volumes.len()}
    pub fn rejected_count(&self)->usize{self.rejected.values().map(Vec::len).sum()}
    pub fn pending_count(&self)->usize{self.volumes.values().map(FileCopySet::pending_count).sum()}
    /// Minimum available replica count across required volumes. Does not
    /// establish that the copies reside on distinct physical devices.
    pub fn mode(&self)->CopyMode{
        let min=self.volumes.values().map(|v|match v.mode(){
            CopyMode::Unavailable=>0,CopyMode::Single=>1,CopyMode::Dual=>2,CopyMode::MultiSource=>3,
        }).min().unwrap_or(0);
        match min{0=>CopyMode::Unavailable,1=>CopyMode::Single,2=>CopyMode::Dual,_=>CopyMode::MultiSource}
    }
    /// Admit candidates incrementally; verification remains in refresh_step.
    pub fn queue_replica(&mut self,volume:u32,endpoint:CopyEndpoint)->io::Result<bool>{
        let occupied=self.volumes.values().map(|set|set.endpoints().len()+set.pending_count()).sum::<usize>();
        if occupied>=MAX_ENDPOINTS{return Err(io::Error::other("replica endpoint budget"));}
        self.volumes.get_mut(&volume).ok_or_else(||io::Error::other("unknown volume"))?.queue_candidate(endpoint)
    }
    pub fn copy_statistics(&self)->Vec<(u32,usize,bool,bool,crate::storage::CopyStatistics)>{
        let mut rows=Vec::new();
        for (&volume,set) in &self.volumes{
            let available=set.available();
            for (i,(endpoint,stats)) in set.endpoints().iter().zip(set.statistics()).enumerate(){
                rows.push((volume,i,available[i],matches!(endpoint,CopyEndpoint::BananaPipe(_)),*stats));
            }
        }
        rows
    }
    /// Explicit idle cache fill of a bounded logical range. Packed ranges
    /// retain the same independent digests as ordinary foreground reads.
    pub fn assist(&mut self,controller:&mut Controller<'_>,offset:u64,length:usize)
        ->Result<(usize,usize,usize),Error>{
        use crate::{cache_policy::{Policy,Mode,FillSource,Proposal},layered_cache::Store,storage::VerifiedFileRange};
        let status=controller.status();
        if status.foreground_busy||status.resource_pressure||status.maintenance_paused||status.cache.is_none(){
            return Err(Error::Io(io::Error::other("SSD assistance unavailable or paused")));
        }
        let range=self.range(offset,length)?;
        let policy=Policy{mode:Mode::Manual,local_writes_allowed:true,paused:false,
            foreground_active:false,foreground_pressure:false,allow_local_background:false,
            allow_network_idle:true,source_available:true,remaining_write_budget:u64::MAX,remaining_capacity:u64::MAX};
        let mut counts=(0,0,0);
        for i in range{
            let b=&self.blocks[i];
            let r=&b.request;
            let set=self.volumes.get_mut(&b.volume).ok_or(Error::Integrity)?;
            let ranges=[VerifiedFileRange{offset:r.offset,length:r.packed_len,expected:r.packed_sha256}];
            let mut verified=set.read_batch(&ranges,self.settings.max_block_bytes)?;
            let bytes=verified.pop().ok_or(Error::Integrity)?;
            // Conservatively treat every mixed read as network-origin.
            let proposal=Proposal{source:FillSource::Network,bytes:0,already_ready:false,
                repeated_io_wait:false,manually_approved:true};
            let bytes=std::sync::Arc::new(bytes);
            let result=if let (Some((title,numbers)),Some(location))=(&self.title,set.mirror_location(r.offset)){
                controller.store_title_block(crate::title_cache::Block{title:*title,ordinal:numbers[i]as u32,location},r.packed_sha256,bytes,policy,proposal)?
            }else{controller.store(r.packed_sha256,bytes,policy,proposal)?};
            match result{
                Store::Written=>counts.0+=1,Store::Existing=>counts.1+=1,
                Store::Denied|Store::Review=>counts.2+=1,
            }
        }
        Ok(counts)
    }
    pub(crate) fn cancel_candidates(&mut self)->usize{
        self.volumes.values_mut().map(FileCopySet::cancel_candidates).sum()
    }
    pub(crate) fn source_sets(&self)->impl Iterator<Item=(&u32,&FileCopySet)>{
        self.volumes.iter()
    }
    pub(crate) fn refresh_volume(&mut self,id:u32)->Option<CopyRefresh>{
        self.volumes.get_mut(&id).map(FileCopySet::refresh_step)
    }
    pub fn volume_modes(&self)->Vec<(u32,CopyMode)>{
        self.volumes.iter().map(|(&id,v)|(id,v.mode())).collect()
    }
    /// One explicitly scheduled replica verification step.
    pub fn refresh_step(&mut self)->CopyRefresh{
        use std::ops::Bound::{Excluded,Unbounded};
        let id=self.cursor.and_then(|id|self.volumes.range((Excluded(id),Unbounded)).next())
            .or_else(||self.volumes.first_key_value()).map(|(&id,_)|id);
        let Some(id)=id else{return CopyRefresh::Idle;};
        self.cursor=Some(id);
        self.volumes.get_mut(&id).expect("existing volume").refresh_step()
    }
    fn range(&self,offset:u64,length:usize)->Result<Range<usize>,Error>{
        let end=offset.checked_add(length as u64).filter(|e|*e<=self.length).ok_or(Error::Budget)?;
        if length>self.settings.max_batch_bytes{return Err(Error::Budget);}
        let first=self.ends.partition_point(|&v|v<=offset);
        if length==0{return Ok(first..first);}
        let last=self.ends.partition_point(|&v|v<end)+1;
        if last-first>self.settings.max_jobs{return Err(Error::Budget);}
        let (mut packed,mut decoded)=(0usize,0usize);
        for b in &self.blocks[first..last]{
            packed=packed.checked_add(b.request.packed_len).ok_or(Error::Budget)?;
            decoded=decoded.checked_add(b.request.decoded_len).ok_or(Error::Budget)?;
        }
        if packed>self.settings.max_batch_bytes.min(64*1024*1024)||decoded>self.settings.max_batch_bytes{
            return Err(Error::Budget);
        }
        Ok(first..last)
    }
    /// Dispatch by physical volume through the existing verified Controller.
    /// Batches within a volume share its replica scheduler; output is
    /// assembled in logical order. No partial output is returned on failure.
    pub fn read(&mut self,controller:&mut Controller<'_>,offset:u64,length:usize,pressure:bool)
        ->Result<Vec<u8>,Error>{
        let range=self.range(offset,length)?;
        if range.is_empty(){return Ok(Vec::new());}
        let before=controller.stats();
        let mut groups:BTreeMap<u32,Vec<(usize,Request)>>=BTreeMap::new();
        for (i,b) in self.blocks[range.clone()].iter().enumerate(){
            groups.entry(b.volume).or_default().push((i,b.request.clone()));
        }
        let mut output=vec![None;range.len()];
        for (volume,entries) in groups{
            let requests:Vec<_>=entries.iter().map(|(_,r)|r.clone()).collect();
            let copies=self.volumes.get_mut(&volume).ok_or(Error::Integrity)?;
            let results=if let Some((title,ordinals))=&self.title{
                let numbers:Vec<u32>=entries.iter().map(|(i,_)|ordinals[range.start+*i]as u32).collect();
                if self.forge_runtime{controller.read_forge_title_copies(copies,&requests,*title,&numbers,pressure)?}
                else{controller.read_title_copies(copies,&requests,*title,&numbers,pressure)?}
            }else{controller.read_file_copies(copies,&requests,pressure)?};
            if results.len()!=entries.len(){return Err(Error::Integrity);}
            for ((i,_),bytes) in entries.into_iter().zip(results){output[i]=Some(bytes);}
        }
        let end=offset+length as u64;
        let mut result=Vec::with_capacity(length);
        for (i,bytes) in output.into_iter().enumerate(){
            let bytes=bytes.ok_or(Error::Integrity)?;
            let ordinal=range.start+i;
            let base=if ordinal==0{0}else{self.ends[ordinal-1]};
            let block_end=self.ends[ordinal];
            if bytes.len() as u64!=block_end-base{return Err(Error::Integrity);}
            result.extend_from_slice(&bytes[(offset.max(base)-base)as usize..(end.min(block_end)-base)as usize]);
        }
        if result.len()!=length{return Err(Error::Io(io::Error::other("incomplete multi-volume read")));}
        if self.forge_runtime{controller.record_forge_request(before);}
        Ok(result)
    }
}
