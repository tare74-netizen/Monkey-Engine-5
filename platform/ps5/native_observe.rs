// SPDX-License-Identifier: GPL-3.0-or-later
//! Native FFI boundary, built outside the unsafe-free portable core.
use monkey_engine_core::{application_runtime::InstallationEvidence,guard::NativeActivity,platform::{ActivityProvider,MountEvidence,MountIdentity}};
use std::io;
use monkey_engine_core::{application_runtime::ApplicationRuntime,home_lifecycle::HomeService,platform::{self,RemovalPreparation,USB_SLOTS}};

/// Only console observations count. A host test must never advertise its
/// own filesystem support as a console capability.
pub(crate) fn mount_environment()->serde_json::Value{
    #[cfg(target_os="freebsd")]
    let (mask,device)={
        use std::os::unix::fs::FileTypeExt;
        extern "C" { fn monkey_ps5_vfs_families()->i32; }
        // SAFETY: no parameters or borrowed memory, only a bounded bitmask.
        let mask=unsafe{monkey_ps5_vfs_families()};
        let device=match std::fs::symlink_metadata("/dev/fuse"){
            Ok(m)=>Some(m.file_type().is_char_device()),
            Err(e) if e.kind()==io::ErrorKind::NotFound=>Some(false),
            Err(_)=>None,
        };
        (mask,device)
    };
    #[cfg(not(target_os="freebsd"))]
    let (mask,device)=(-1,None::<bool>);
    let seen=|flag:i32|(0..=15).contains(&mask).then_some(mask&flag!=0);
    serde_json::json!({"fuse_device":device,"fuse":seen(1),"nfs":seen(2),
        "nullfs":seen(4),"unionfs":seen(8)})
}

extern "C" {
    fn monkey_ps5_foreground_app_id() -> i32;
    fn monkey_ps5_foreground_title(app_id:i32,title:*mut u8,size:u32)->i32;
    fn monkey_ps5_install_evidence(title:*const u8,size:u32,progress:*mut i32)->i32;
    fn monkey_ps5_usb_mount_identity(slot:u32,id:*mut u8,size:u32,source:*mut u8,capacity:u32) -> i32;
}

/// A process-local numeric app ID is observation only, never a title ID
/// or evidence of installed ownership.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum ForegroundEvidence{Running(u32),Unknown}
pub fn foreground_evidence()->io::Result<ForegroundEvidence>{
    // SAFETY: C implementation takes no arguments and returns a scalar.
    match unsafe {monkey_ps5_foreground_app_id()}{
        0=>Ok(ForegroundEvidence::Unknown),
        id if id>0=>Ok(ForegroundEvidence::Running(id as u32)),
        _=>Err(io::Error::other("unexpected native foreground evidence")),
    }
}

/// Optional title metadata for the exact observed app ID. No positive
/// title claim is made when the native query fails or the app changes.
pub fn foreground_title(id:u32)->io::Result<Option<String>>{
    let id=i32::try_from(id).map_err(io::Error::other)?;
    if id<=0{return Err(io::Error::new(io::ErrorKind::InvalidInput,"invalid app ID"));}
    let mut title=[0u8;10];
    // SAFETY: the C adapter receives a checked scalar and ten writable
    // initialized bytes; it does not retain the pointer.
    match unsafe{monkey_ps5_foreground_title(id,title.as_mut_ptr(),10)}{
        0=>Ok(None),
        1 if title[9]==0 && title[..9].iter().all(|c|c.is_ascii_uppercase()||c.is_ascii_digit())=>
            Ok(Some(std::str::from_utf8(&title[..9]).map_err(io::Error::other)?.to_owned())),
        _=>Err(io::Error::other("unexpected native title evidence")),
    }
}

/// Partial observation provider: intentionally never declares system idle.
/// The numeric identity is accessible to the owner, but not used to infer
/// title identity, Home ownership or permission to operate on an app.
#[derive(Default)]
pub struct ForegroundOnly{
    last:Option<ForegroundEvidence>,
    last_title:Option<String>,
}
impl ForegroundOnly{
    pub fn last(&self)->Option<ForegroundEvidence>{self.last}
    pub fn last_title(&self)->Option<&str>{self.last_title.as_deref()}
}
impl ActivityProvider for ForegroundOnly {
    fn complete_activity(&mut self)->io::Result<NativeActivity>{
        self.last=None;
        self.last_title=None;
        let evidence=foreground_evidence()?;
        if let ForegroundEvidence::Running(id)=evidence{
            self.last_title=foreground_title(id).ok().flatten();
        }
        self.last=Some(evidence);
        Ok(match evidence{
            ForegroundEvidence::Running(_)=>NativeActivity::Running,
            ForegroundEvidence::Unknown=>NativeActivity::Unknown,
        })
    }
}

/// Read-only game inventory based on the RC8 process observation contract.
/// The foreground service and the inventory must agree before declaring
/// Idle. A still-visible nonforeground game is protected as Suspended
/// (the process may also be executing in the background).
const MAX_GAMES:usize=256;
const IDLE_CONFIRMATION:std::time::Duration=std::time::Duration::from_millis(250);
extern "C" {
    fn monkey_ps5_game_inventory(previous:*const i32,previous_count:u32,
        games:*mut i32,capacity:u32,found:*mut u32)->i32;
}

#[derive(Default)]
pub struct ProcessActivity {
    previous:Vec<i32>,
    idle_since:Option<std::time::Instant>,
    last_clean:Option<std::time::Instant>,
}
impl ProcessActivity {
    fn reset_idle(&mut self){self.idle_since=None;self.last_clean=None;}
    fn assess(&mut self, before:ForegroundEvidence, after:ForegroundEvidence,
        inventory:i32, now:std::time::Instant)->NativeActivity {
        if matches!(before,ForegroundEvidence::Running(_)) ||
            matches!(after,ForegroundEvidence::Running(_)) {
            self.reset_idle();
            return NativeActivity::Running;
        }
        match inventory {
            1=>{self.reset_idle();NativeActivity::Suspended}
            0=>{
                if self.last_clean.is_none_or(|last|now.saturating_duration_since(last)>std::time::Duration::from_secs(2)){
                    self.idle_since=Some(now);
                }
                self.last_clean=Some(now);
                let since=*self.idle_since.get_or_insert(now);
                if now.saturating_duration_since(since)>=IDLE_CONFIRMATION{
                    NativeActivity::Idle
                }else{NativeActivity::Unknown}
            }
            _=>{self.reset_idle();NativeActivity::Unknown}
        }
    }
}
impl ActivityProvider for ProcessActivity {
    fn complete_activity(&mut self)->io::Result<NativeActivity>{
        // A fresh inventory on every explicit poll. Failed snapshots retain
        // previously identified PIDs, but never refresh an idle observation.
        let before=match foreground_evidence(){
            Ok(value)=>value,
            Err(e)=>{self.reset_idle();return Err(e);}
        };
        let mut games=[0i32;MAX_GAMES];
        let mut found=0u32;
        // SAFETY: bounded initialized arrays, valid scalar output, no
        // pointer retained by the synchronous C adapter.
        let mut status=unsafe{monkey_ps5_game_inventory(self.previous.as_ptr(),
            self.previous.len() as u32,games.as_mut_ptr(),MAX_GAMES as u32,&mut found)};
        if matches!(status,0..=2) && (found as usize)<=MAX_GAMES &&
            (status==1)==(found>0) && games[..found as usize].iter().all(|&pid|pid>0) {
            self.previous.clear();
            self.previous.extend_from_slice(&games[..found as usize]);
        }else{status = -1;}
        let after=match foreground_evidence(){
            Ok(value)=>value,
            Err(e)=>{self.reset_idle();return Err(e);}
        };
        Ok(self.assess(before,after,status,std::time::Instant::now()))
    }
}

#[cfg(test)]
mod activity_tests {
    use super::*;
    #[test]
    fn native_inventory_requires_repeat_idle_and_holds_nonforeground_games(){
        use ForegroundEvidence::{Running,Unknown};
        let now=std::time::Instant::now();
        let later=now+IDLE_CONFIRMATION;
        let mut p=ProcessActivity::default();
        assert_eq!(p.assess(Unknown,Unknown,0,now),NativeActivity::Unknown);
        assert_eq!(p.assess(Unknown,Unknown,0,later),NativeActivity::Idle);
        assert_eq!(p.assess(Unknown,Unknown,1,later),NativeActivity::Suspended);
        assert_eq!(p.assess(Running(42),Unknown,-1,later),NativeActivity::Running);
        assert_eq!(p.assess(Unknown,Unknown,0,later),NativeActivity::Unknown);
        assert_eq!(p.assess(Unknown,Unknown,2,later+IDLE_CONFIRMATION),NativeActivity::Unknown);
        assert_eq!(p.assess(Unknown,Unknown,0,later+IDLE_CONFIRMATION),NativeActivity::Unknown);
        assert_eq!(p.assess(Unknown,Unknown,-1,later+IDLE_CONFIRMATION),NativeActivity::Unknown);
        assert_eq!(p.assess(Unknown,Unknown,0,later+IDLE_CONFIRMATION),NativeActivity::Unknown);
        assert_eq!(p.assess(Unknown,Unknown,0,later+IDLE_CONFIRMATION*2),NativeActivity::Idle);
        assert_eq!(p.assess(Unknown,Unknown,0,later+std::time::Duration::from_secs(3)),NativeActivity::Unknown);
    }
}

/// Query a selected title; neither a global install inventory nor proof
/// that all PlayGo content is ready.
pub fn installation_evidence(title:&str)->io::Result<InstallationEvidence>{
    if title.len()!=9 || !title.bytes().all(|c|c.is_ascii_uppercase()||c.is_ascii_digit()){
        return Err(io::Error::new(io::ErrorKind::InvalidInput,"invalid title ID"));
    }
    let mut id=[0u8;10];
    id[..9].copy_from_slice(title.as_bytes());
    let mut progress=-1i32;
    // SAFETY: checked fixed title buffer, writable scalar output. The
    // synchronous C query owns the service lifecycle.
    match unsafe{monkey_ps5_install_evidence(id.as_ptr(),10,&mut progress)}{
        2=>Ok(InstallationEvidence::Installing{raw_progress:u32::try_from(progress).ok()}),
        1=>Ok(InstallationEvidence::NotInstallingPresent),
        0=>Ok(InstallationEvidence::NotInstallingAbsent),
        -1=>Ok(InstallationEvidence::Unknown),
        _=>Err(io::Error::other("unexpected installation evidence")),
    }
}

/// Selected-title diagnostic, independent of the original package path.
/// Reports foreground identity independently of content readiness.
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct TitleObservation{
    pub installation:InstallationEvidence,
    pub foreground_match:Option<bool>,
}
pub fn observe_title(title:&str)->io::Result<TitleObservation>{
    let installation=installation_evidence(title)?;
    let foreground_match=match foreground_evidence()?{
        ForegroundEvidence::Running(id)=>foreground_title(id)?.map(|current|current==title),
        ForegroundEvidence::Unknown=>None,
    };
    Ok(TitleObservation{installation,foreground_match})
}

pub fn usb_inventory()->[MountEvidence;USB_SLOTS]{platform::mount_inventory(usb_presence)}

/// Explicit reader release only; never issues a physical eject or unmount.
/// The application owner must checkpoint its own data and use the OS for removal.
pub fn prepare_usb_removal<S:HomeService,T,F:FnOnce()->io::Result<()>>(runtime:&mut ApplicationRuntime<S,T>,
    expected:&MountIdentity,checkpoint:F)->io::Result<RemovalPreparation>{
    platform::prepare_device_removal(runtime,expected,usb_presence,checkpoint)
}

pub fn usb_presence(slot:u32)->io::Result<MountEvidence>{
    if slot>7{return Err(io::Error::new(io::ErrorKind::InvalidInput,"USB slot outside supported observation range"));}
    let mut id=[0u8;8];
    let mut source=[0u8;1024];
    // SAFETY: both initialized buffers have the exact C-side capacity,
    // are disjoint, and live until the function returns.
    match unsafe {monkey_ps5_usb_mount_identity(slot,id.as_mut_ptr(),8,source.as_mut_ptr(),1024)}{
        1=>{
            let Some(end)=source.iter().position(|&b|b==0)else{return Ok(MountEvidence::Unknown);};
            if end==0{return Ok(MountEvidence::Unknown);}
            Ok(MountEvidence::Present(MountIdentity{slot,filesystem_id:id,source:source[..end].to_vec()}))
        },
        0=>Ok(MountEvidence::Absent),
        -1=>Ok(MountEvidence::Unknown),
        _=>Err(io::Error::other("unexpected native USB evidence")),
    }
}

/// Track standard OS launch requests only. A matching foreground identity
/// confirms that the requested title is running. It never proves archive
/// attachment, Home ownership or the success of a package installation.
#[derive(Default)]
pub struct InstalledLaunchMonitor {
    running:Option<(u64,String,u32)>,
}
impl InstalledLaunchMonitor {
    pub fn poll<S:HomeService,T>(&mut self,runtime:&mut ApplicationRuntime<S,T>,
        controller:&mut monkey_engine_core::controller::Controller<'_>)->io::Result<()>{
        if !runtime.launch_pending(){self.running=None;return Ok(());}
        let status=runtime.status();
        let Some(job)=status.external_launch else{return Ok(());};
        let Some(snapshot)=status.native_activity else{return Ok(());};
        let foreground=if snapshot.activity==NativeActivity::Running{
            match foreground_evidence()?{
                ForegroundEvidence::Running(id)=>foreground_title(id)?.map(|title|(id,title)),
                ForegroundEvidence::Unknown=>None,
            }
        }else{None};
        let Some(next)=self.transition(&job,snapshot.activity,foreground.as_ref().map(|(id,title)|(*id,title.as_str()))) else{return Ok(());};
        runtime.reconcile_external_launch(controller,&job.title,job.generation,next)?;
        if let Some((id,_))=foreground{
            self.running=Some((job.generation,job.title.as_str().to_owned(),id));
        }else{self.running=None;}
        Ok(())
    }

    fn transition(&self,job:&monkey_engine_core::application_runtime::ExternalLaunchStatus,
        activity:NativeActivity,foreground:Option<(u32,&str)>)
        ->Option<monkey_engine_core::application_runtime::LaunchOutcome>{
        use monkey_engine_core::application_runtime::LaunchOutcome::*;
        match (job.outcome,activity,foreground){
            (Accepted|Uncertain,NativeActivity::Running,Some((id,title)))
                if id>0&&title==job.title.as_str()=>Some(Started),
            // ProcessActivity emits Idle only after repeated clean inventory
            // snapshots. Suspended, unknown, and unrelated foreground apps
            // leave the hold intact. Never settle an unobserved request.
            (Started,NativeActivity::Idle,None) if self.running.as_ref().is_some_and(|(generation,title,id)|
                *generation==job.generation&&title==job.title.as_str()&&*id>0)=>Some(Finished),
            _=>None,
        }
    }
}

#[cfg(test)]
mod installed_launch_tests {
    use super::*;
    use monkey_engine_core::{application_runtime::{ExternalLaunchStatus,LaunchOutcome::*},home_lifecycle::ApplicationId};
    #[test]
    fn only_observed_title_and_matching_generation_can_finish(){
        let mut monitor=InstalledLaunchMonitor::default();
        let mut job=ExternalLaunchStatus{generation:7,title:ApplicationId::new("PPSA12345").unwrap(),outcome:Accepted};
        assert_eq!(monitor.transition(&job,NativeActivity::Idle,None),None);
        assert_eq!(monitor.transition(&job,NativeActivity::Running,Some((42,"PPSA99999"))),None);
        assert_eq!(monitor.transition(&job,NativeActivity::Running,Some((42,"PPSA12345"))),Some(Started));
        job.outcome=Started;
        assert_eq!(monitor.transition(&job,NativeActivity::Idle,None),None);
        monitor.running=Some((7,"PPSA12345".to_owned(),42));
        for activity in [NativeActivity::Unknown,NativeActivity::Running,NativeActivity::Suspended]{
            assert_eq!(monitor.transition(&job,activity,None),None);
        }
        assert_eq!(monitor.transition(&job,NativeActivity::Idle,None),Some(Finished));
        job.generation+=1;
        assert_eq!(monitor.transition(&job,NativeActivity::Idle,None),None);
    }
}
