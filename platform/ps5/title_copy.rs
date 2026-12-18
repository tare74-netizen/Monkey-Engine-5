// SPDX-License-Identifier: GPL-3.0-or-later
//! Explicit, single-slot export. The private root is exclusive to this owner.
use super::{invalid,Path,PathBuf,Instant,Value,json,io};
use monkey_engine_core::{monkey_vfs::{MonkeyVfs,Node},application_data::MAX_READ};
use std::{fs,io::Write,os::unix::fs::{DirBuilderExt,PermissionsExt},collections::VecDeque};

pub(super) fn slot(root:&Path,roots:&[PathBuf])->Option<(PathBuf,u64)>{
    let out=root.join("title-export");
    let config=root.join("title-export-mib");
    let m=fs::symlink_metadata(&config).ok()?;
    let dir=fs::symlink_metadata(&out).ok()?;
    let stage=root.join("title-export.partial");
    if roots.iter().any(|r|stage.starts_with(r)||r.starts_with(&stage)||(*r!=out&&r.starts_with(&out)))||
        !matches!(fs::symlink_metadata(&stage),Err(e) if e.kind()==io::ErrorKind::NotFound)||
        !roots.contains(&out)||!dir.is_dir()||dir.permissions().mode()&0o077!=0||
        !m.is_file()||m.len()>16||out.canonicalize().ok()?!=out||
        fs::read_dir(&out).ok()?.next().is_some(){return None;}
    let mib=fs::read_to_string(config).ok()?.trim().parse::<u64>().ok()?;
    (1..=4_194_304).contains(&mib).then_some((out,mib*1024*1024))
}

struct Output{file:fs::File,path:String,length:u64,offset:u64}
pub(super) struct Export{
    pub generation:u64,pub last:Instant,pub ticket:String,pub step:u64,
    id:String,stage:PathBuf,destination:PathBuf,limit:u64,total:u64,written:u64,
    dirs:Vec<(String,Option<String>)>,files:VecDeque<(String,u64)>,current:Option<Output>,
    count:usize,path_bytes:usize,complete:bool,
}
impl Drop for Export{
    fn drop(&mut self){
        if !self.complete{
            self.current=None;
            let _=fs::remove_dir_all(&self.stage);
        }
    }
}
impl Export{
    pub fn start(out:PathBuf,limit:u64,id:&str,generation:u64)->io::Result<Self>{
        if !monkey_engine_core::title_profiles::valid_id(id){return Err(invalid("invalid export identity"));}
        let stage=out.with_file_name("title-export.partial");
        let ticket=format!("{generation}-{}",std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?.as_nanos());
        fs::DirBuilder::new().mode(0o700).create(&stage)?;
        let job=Self{generation,last:Instant::now(),ticket,step:0,id:id.into(),stage,destination:out.join(id),
            limit,total:0,written:0,dirs:vec![(String::new(),None)],files:VecDeque::new(),current:None,count:0,path_bytes:0,complete:false};
        fs::create_dir(job.stage.join(id))?;
        Ok(job)
    }
    pub fn status(&self)->Value{
        json!({"ticket":self.ticket,"step":self.step,"reader_generation":self.generation,
            "complete":self.complete,"title_id":self.id,"bytes":self.written,"size":self.total,
            "scanning":!self.dirs.is_empty(),"source_key":self.complete.then_some(&self.destination)})
    }
    pub fn advance(&mut self,view:&mut impl MonkeyVfs)->io::Result<()>{
        // Enumerate before writing payload bytes. Bound both paths and RAM.
        for _ in 0..8{
            let Some((dir,after))=self.dirs.pop() else{break;};
            let page=view.page(&dir,after.as_deref())?;
            if let Some(last)=page.last(){self.dirs.push((dir.clone(),Some(last.name.clone())));}
            for item in page{
                let name=item.name;
                if matches!(name.as_str(),""|"."|"..")||name.contains(['/','\\',':','\0'])||
                    after.as_ref().is_some_and(|a|a>=&name){return Err(invalid("unsafe export path"));}
                let path=if dir.is_empty(){name}else{format!("{dir}/{name}")};
                self.count+=1;self.path_bytes+=path.len();
                if self.path_bytes>8*1024*1024||path.len()>1023||path.split('/').count()>64||self.count>80_000{
                    return Err(invalid("export namespace limit"));
                }
                match item.node{
                    Node::Directory=>{
                        fs::create_dir(self.stage.join(&self.id).join(&path))?;
                        self.dirs.push((path,None));
                    }
                    Node::File{length}=>{
                        self.total=self.total.checked_add(length).filter(|n|*n<=self.limit)
                            .ok_or_else(||invalid("title exceeds export quota"))?;
                        self.files.push_back((path,length));
                    }
                }
            }
        }
        if self.dirs.is_empty(){
            for _ in 0..4{
                if self.current.is_none(){
                    let Some((path,length))=self.files.pop_front() else{
                        if self.written!=self.total{return Err(invalid("incomplete title"));}
                        let folder=self.stage.join(&self.id);
                        crate::native_actions::validate_directory(&folder,&self.id,true)?;
                        if fs::read_dir(self.destination.parent().unwrap())?.next().is_some(){
                            return Err(invalid("export slot occupied"));
                        }
                        fs::rename(&folder,&self.destination)?;
                        let _=fs::remove_dir(&self.stage);
                        self.complete=true;
                        break;
                    };
                    let file=fs::File::create_new(self.stage.join(&self.id).join(&path))?;
                    self.current=Some(Output{file,path,length,offset:0});
                }
                let f=self.current.as_mut().unwrap();
                let n=(f.length-f.offset).min(MAX_READ as u64) as usize;
                if n>0{
                    let data=view.range(&f.path,f.offset,n)?;
                    if data.len()!=n{return Err(invalid("short export read"));}
                    f.file.write_all(&data)?;
                    f.offset+=n as u64;
                    self.written+=n as u64;
                }
                if f.offset==f.length{f.file.sync_all()?;self.current=None;}
            }
        }
        self.step+=1;
        self.last=Instant::now();
        Ok(())
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn quota_failure_leaves_source_and_occupied_staging_untouched(){
        let root=std::env::temp_dir().join(format!("mm-export-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&root).unwrap();
        let out=root.join("title-export");
        let source=root.join("source");
        fs::DirBuilder::new().mode(0o700).create(&out).unwrap();
        fs::create_dir(&source).unwrap();
        fs::write(source.join("payload"),b"12345").unwrap();
        let mut view=monkey_engine_core::monkey_vfs::Directory::open(&source).unwrap();
        let mut job=Export::start(out.clone(),4,"PPSA12345",1).unwrap();
        assert!(job.advance(&mut view).unwrap_err().to_string().contains("quota"));
        drop(job);
        let stage=root.join("title-export.partial");
        assert!(!stage.exists());
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join("unknown"),b"keep").unwrap();
        assert!(Export::start(out.clone(),10,"PPSA12345",2).is_err());
        assert_eq!(fs::read(stage.join("unknown")).unwrap(),b"keep");
        assert_eq!(fs::read(source.join("payload")).unwrap(),b"12345");
        assert!(fs::read_dir(out).unwrap().next().is_none());
        fs::remove_dir_all(root).unwrap();
    }
}
