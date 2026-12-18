// SPDX-License-Identifier: GPL-3.0-or-later
//! Portable per-title preferences; independent of browser, archive revision,
//! cache budget and platform launch services. One private writer at a time.
use std::{collections::{BTreeMap,BTreeSet},fs::{self,File,OpenOptions},io::{self,Read,Write},path::Path,
    sync::atomic::{AtomicU64,Ordering}};
const HEADER:&str="MONKEY-TITLE-PROFILES-1";
const HEADER_V2:&str="MONKEY-TITLE-PROFILES-2";
const HEADER_V3:&str="MONKEY-TITLE-PROFILES-3";
const MAX_IDS:usize=4096;
const MAX_FILE:u64=256*1024;
static NEXT:AtomicU64=AtomicU64::new(0);
fn invalid()->io::Error{io::Error::new(io::ErrorKind::InvalidData,"invalid title profiles")}
pub fn valid_id(id:&str)->bool{
    id.len()==9&&(id.starts_with("PPSA")||id.starts_with("CUSA"))&&id.as_bytes()[4..].iter().all(u8::is_ascii_digit)
}
/// automatic, reconnect, dual RAM, learning, manual assistance, local
/// baseline and server assistance in that order. No write permission bit.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct Profile(pub [bool;7]);
impl Default for Profile{
    fn default()->Self{Self([true,true,true,true,false,false,false])}
}
impl Profile{
    pub fn parse(s:&str)->io::Result<Self>{
        if s.len()!=7||!s.bytes().all(|b|matches!(b,b'0'|b'1')){return Err(invalid());}
        let mut flags=[false;7];
        for (f,b) in flags.iter_mut().zip(s.bytes()){*f=b==b'1';}
        Ok(Self(flags))
    }
    pub fn encode(self)->String{self.0.iter().map(|&f|if f{'1'}else{'0'}).collect()}
}
#[derive(Clone,Default)]
pub struct Profiles{entries:BTreeMap<String,Profile>,playgo_off:BTreeSet<String>,ssd_learning:BTreeSet<String>}
impl Profiles{
    pub fn get(&self,id:&str)->io::Result<Option<Profile>>{
        if !valid_id(id){return Err(invalid());}
        Ok(self.entries.get(id).copied())
    }
    pub fn set(&mut self,id:&str,p:Profile)->io::Result<()>{
        if !valid_id(id)||(!self.entries.contains_key(id)&&self.entries.len()>=MAX_IDS){return Err(invalid());}
        self.entries.insert(id.to_owned(),p);Ok(())
    }
    /// Desired PlayGo preference, not evidence that the OS applied it.
    /// Default ON; only explicit OFF overrides are persisted.
    pub fn playgo(&self,id:&str)->io::Result<bool>{
        if !valid_id(id){return Err(invalid());}
        Ok(!self.playgo_off.contains(id))
    }
    pub fn set_playgo(&mut self,id:&str,enabled:bool)->io::Result<()>{
        if !valid_id(id){return Err(invalid());}
        if enabled{self.playgo_off.remove(id);}
        else{
            if !self.playgo_off.contains(id)&&self.playgo_off.len()>=MAX_IDS{return Err(invalid());}
            self.playgo_off.insert(id.to_owned());
        }
        Ok(())
    }
    pub fn ssd_learning(&self,id:&str)->io::Result<bool>{
        if !valid_id(id){return Err(invalid());}
        Ok(self.ssd_learning.contains(id))
    }
    pub fn set_ssd_learning(&mut self,id:&str,enabled:bool)->io::Result<()>{
        if !valid_id(id){return Err(invalid());}
        if enabled{
            if !self.ssd_learning.contains(id)&&self.ssd_learning.len()>=MAX_IDS{return Err(invalid());}
            self.ssd_learning.insert(id.to_owned());
        }else{self.ssd_learning.remove(id);}
        Ok(())
    }
    pub fn load(path:&Path)->io::Result<Self>{
        let metadata=match fs::symlink_metadata(path){
            Ok(m) if m.is_file()&&m.len()<=MAX_FILE=>m,
            Ok(_)=>return Err(invalid()),
            Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(Self::default()),
            Err(e)=>return Err(e),
        };
        let f=File::open(path)?;
        if !f.metadata()?.is_file()||f.metadata()?.len()!=metadata.len(){return Err(invalid());}
        let mut input=String::new();(&f).take(MAX_FILE+1).read_to_string(&mut input)?;
        if input.len()as u64!=metadata.len()||f.metadata()?.len()!=metadata.len()||!input.ends_with('\n'){return Err(invalid());}
        let mut lines=input.lines();
        let version=match lines.next(){Some(HEADER)=>1,Some(HEADER_V2)=>2,Some(HEADER_V3)=>3,_=>return Err(invalid())};
        let mut out=Self::default();
        for row in lines{
            if version==3{
                if let Some(id)=row.strip_prefix("ssd-learning "){
                    if out.ssd_learning(id)?{return Err(invalid());}
                    out.set_ssd_learning(id,true)?;
                    continue;
                }
            }
            if version>=2{
                if let Some(id)=row.strip_prefix("playgo-off "){
                    if !out.playgo(id)?{return Err(invalid());}
                    out.set_playgo(id,false)?;
                    continue;
                }
            }
            let (id,flags)=row.split_once(' ').ok_or_else(invalid)?;
            if out.get(id)?.is_some(){return Err(invalid());}
            out.set(id,Profile::parse(flags)?)?;
        }
        Ok(out)
    }
    pub fn save(&self,path:&Path)->io::Result<()>{
        let parent=path.parent().ok_or_else(invalid)?;
        if !fs::symlink_metadata(parent)?.is_dir(){return Err(invalid());}
        match fs::symlink_metadata(path){
            Ok(m) if !m.is_file()=>return Err(invalid()),
            Ok(_)=>{},
            Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
            Err(e)=>return Err(e),
        }
        let name=path.file_name().and_then(|n|n.to_str()).ok_or_else(invalid)?;
        let tmp=path.with_file_name(format!(".{name}-{}-{}.pending",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
        let mut options=OpenOptions::new();options.create_new(true).write(true);
        #[cfg(unix)]{use std::os::unix::fs::OpenOptionsExt;options.mode(0o600);}
        let mut f=options.open(&tmp)?;
        let result=(||->io::Result<()>{
            writeln!(f,"{}",if self.ssd_learning.is_empty(){HEADER_V2}else{HEADER_V3})?;
            for id in &self.ssd_learning{writeln!(f,"ssd-learning {id}")?;}
            for (id,p) in &self.entries{writeln!(f,"{id} {}",p.encode())?;}
            for id in &self.playgo_off{writeln!(f,"playgo-off {id}")?;}
            f.sync_all()?;drop(f);fs::rename(&tmp,path)?;
            File::open(parent)?.sync_all()
        })();
        if result.is_err(){let _=fs::remove_file(tmp);}result
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn playgo_defaults_on_and_migrates_without_changing_engine_profiles(){
        let dir=std::env::temp_dir().join(format!("title-playgo-{}-{}",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
        fs::create_dir(&dir).unwrap();let path=dir.join("title-profiles");
        fs::write(&path,format!("{HEADER}\nPPSA12345 1010101\n")).unwrap();
        let mut p=Profiles::load(&path).unwrap();
        assert!(p.playgo("PPSA12345").unwrap());
        p.set_playgo("PPSA12345",false).unwrap();
        p.set_playgo("CUSA12345",false).unwrap();
        assert!(p.set_playgo("../bad",false).is_err());
        p.save(&path).unwrap();
        let mut p=Profiles::load(&path).unwrap();
        assert!(!p.playgo("PPSA12345").unwrap());
        assert_eq!(p.get("PPSA12345").unwrap(),Some(Profile::parse("1010101").unwrap()));
        assert_eq!(p.get("CUSA12345").unwrap(),None);
        assert!(!p.ssd_learning("PPSA12345").unwrap());
        p.set_ssd_learning("PPSA12345",true).unwrap();
        p.save(&path).unwrap();
        let mut p=Profiles::load(&path).unwrap();
        assert!(p.ssd_learning("PPSA12345").unwrap());
        assert!(!p.ssd_learning("CUSA12345").unwrap());
        p.set_ssd_learning("PPSA12345",false).unwrap();
        p.set("PPSA12345",Profile::default()).unwrap();
        assert!(!p.playgo("PPSA12345").unwrap());
        p.set_playgo("PPSA12345",true).unwrap();p.save(&path).unwrap();
        let p=Profiles::load(&path).unwrap();
        assert!(p.playgo("PPSA12345").unwrap());
        assert!(!p.playgo("CUSA12345").unwrap());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]fn persisted_profiles_are_distinct_and_invalid_input_fails(){
        let dir=std::env::temp_dir().join(format!("title-profiles-{}-{}",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
        fs::create_dir(&dir).unwrap();let path=dir.join("title-profiles");
        let mut p=Profiles::load(&path).unwrap();
        assert_eq!(p.get("PPSA12345").unwrap(),None);
        let value=Profile::parse("1010101").unwrap();
        p.set("PPSA12345",value).unwrap();p.set("CUSA12345",Profile::default()).unwrap();
        assert!(p.set("../source",value).is_err());p.save(&path).unwrap();
        let p=Profiles::load(&path).unwrap();
        assert_eq!(p.get("PPSA12345").unwrap(),Some(value));
        assert_eq!(p.get("CUSA12345").unwrap(),Some(Profile::default()));
        assert!(Profile::parse("1010201").is_err());
        fs::write(&path,format!("{HEADER}\nPPSA12345 1010101\nPPSA12345 0000000\n")).unwrap();
        assert!(Profiles::load(&path).is_err());fs::remove_dir_all(dir).unwrap();
    }
}
