// SPDX-License-Identifier: GPL-3.0-or-later
//! Idle USB assistance. Server coordinates select existing manifest records only.
use super::ArchiveSession;
use crate::{bananapipe::MAX_ADVISED_READ,cache_policy::{FillSource,Mode,Policy,Proposal},
    controller::Controller,disk_cache::Key,layered_cache::Store,sparse_mirror::Location,
    storage::{FileSource,ReadSource,read_bounded},title_cache::Block};
use std::{collections::{BTreeMap,VecDeque},io,path::{Path,PathBuf},sync::Arc,thread::JoinHandle};

struct Job { path:PathBuf, block:Block, key:Key, len:usize }
pub struct UsbFill {
    pending:VecDeque<Job>,
    reader:Option<JoinHandle<io::Result<Vec<u8>>>>,
    written:usize,
    stopped:bool,
}
impl ArchiveSession {
    pub fn usb_fill(&self,index:&Path,plan:&[(String,u64,usize)])->io::Result<UsbFill>{
        let bad=||io::Error::other("USB index or read map mismatch");
        let title=self.title.ok_or_else(bad)?;
        let map=&self.mounted_title.as_ref().ok_or_else(bad)?.map;
        let catalogue=self.catalogue.as_ref().ok_or_else(bad)?;
        if plan.len()>64 || map.blocks.len()!=catalogue.blocks.len() ||
            index.canonicalize()?!=index || !index.symlink_metadata()?.is_file(){return Err(bad());}
        let mut file=FileSource::open(index)?;
        if file.len()>512*1024*1024 || file.sha256()?!=title.index{return Err(bad());}
        let root=index.parent().ok_or_else(bad)?;
        let mut wanted=BTreeMap::new();
        for v in &map.volumes {
            let path=&catalogue.volumes.get(&v.id).ok_or_else(bad)?.path;
            let name=path.strip_prefix(&self.source_root).map_err(|_|bad())?;
            if !name.components().all(|c|matches!(c,std::path::Component::Normal(_))){return Err(bad());}
            for (rank,(target,offset,len)) in plan.iter().enumerate(){
                if name.to_str()==Some(target.as_str()) && (1..=MAX_ADVISED_READ).contains(len){
                    wanted.entry((v.id,*offset,*len)).or_insert((rank,v,root.join(name)));
                }
            }
        }
        let mut jobs=BTreeMap::new();
        for (b,physical) in map.blocks.iter().zip(&catalogue.blocks){
            if wanted.is_empty(){break;}
            let r=&b.request;
            let Some((rank,v,path))=wanted.remove(&(b.volume,r.offset,r.packed_len)) else{continue};
            let location=Location{volume:v.sha256,volume_len:v.length,offset:r.offset};
            let block=Block{title,ordinal:u32::try_from(physical.ordinal).map_err(|_|bad())?,location};
            jobs.insert(rank,Job{path,block,key:r.packed_sha256,len:r.packed_len});
        }
        Ok(UsbFill{pending:jobs.into_values().collect(),reader:None,written:0,stopped:false})
    }
}
impl UsbFill {
    pub fn status(&self)->serde_json::Value{
        serde_json::json!({"pending":self.pending.len(),"written":self.written,"stopped":self.stopped})
    }
    pub fn step(&mut self,c:&mut Controller<'_>){
        if self.stopped || c.maintenance_blocked() || !c.current_settings().local_writes_allowed ||
            !c.server_learning_enabled() || !c.server_assistance_enabled(){return;}
        if self.advance(c).is_err(){self.stopped=true;}
    }
    fn advance(&mut self,c:&mut Controller<'_>)->io::Result<()>{
        let Some(job)=self.pending.front() else{return Ok(())};
        let bad=||io::Error::other("USB fill unavailable");
        let size=job.len as u64;
        if !c.cache_snapshot().is_some_and(|s|s.remaining_write_budget>=size&&s.remaining_capacity>=size){return Ok(());}
        if let Some(reader)=&self.reader {
            if !reader.is_finished(){return Ok(());}
            let bytes=self.reader.take().ok_or_else(bad)?.join().map_err(|_|bad())??;
            let policy=Policy{mode:Mode::Automatic,local_writes_allowed:true,paused:false,
                foreground_active:false,foreground_pressure:false,allow_local_background:false,
                allow_network_idle:false,source_available:true,remaining_write_budget:u64::MAX,remaining_capacity:u64::MAX};
            let proposal=Proposal{source:FillSource::LocalRemovable,bytes:size,already_ready:false,
                repeated_io_wait:true,manually_approved:false};
            match c.store_title_block(job.block,job.key,Arc::new(bytes),policy,proposal).map_err(|_|bad())?{
                Store::Written=>self.written+=1,
                Store::Existing=>{},
                _=>return Err(bad()),
            }
            self.pending.pop_front();
        }else if c.maintenance_cache().ok_or_else(bad)?.forge_available(job.block,job.len)?{
            self.pending.pop_front();
        }else{
            // A detached read after close cannot touch the cache or the session.
            let (path,loc,len)=(job.path.clone(),job.block.location,job.len);
            self.reader=Some(std::thread::Builder::new().spawn(move||{
                if path.canonicalize()?!=path || !path.symlink_metadata()?.is_file(){return Err(bad());}
                let mut file=FileSource::open(&path)?;
                if file.len()!=loc.volume_len{return Err(bad());}
                let bytes=read_bounded(&mut file,loc.offset,len,MAX_ADVISED_READ)?;
                file.validate_length()?;
                Ok(bytes)
            })?);
        }
        Ok(())
    }
}
