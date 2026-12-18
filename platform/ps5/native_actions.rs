// SPDX-License-Identifier: GPL-3.0-or-later
//! OS-managed installation, launch and eject requests for the application owner.
use monkey_engine_core::{
    application_runtime::{ApplicationRuntime,InstallationRequestError,InstallationStatus,LaunchRequestError},
    controller::Controller,home_lifecycle::{ApplicationId,HomeService},
    library_manager::{Library,PackageCandidate},
    platform::{self,MountIdentity,EjectSubmission,EjectObservation},
};
use std::{ffi::{c_char,CString},io};

extern "C" {
    fn monkey_ps5_request_standard_install(path:*const c_char,title:*const u8,size:u32,attempted:*mut i32)->i32;
    fn monkey_ps5_request_standard_launch(title:*const u8,size:u32,attempted:*mut i32)->i32;
    fn monkey_ps5_request_standard_eject(slot:u32,id:*const u8,source:*const u8,length:u32)->i32;
}
fn title_bytes(title:&ApplicationId)->io::Result<[u8;10]>{
    let s=title.as_str().as_bytes();
    if s.len()!=9||!s.iter().all(|c|c.is_ascii_uppercase()||c.is_ascii_digit()){
        return Err(io::Error::new(io::ErrorKind::InvalidInput,"invalid native title ID"));
    }
    let mut out=[0u8;10];out[..9].copy_from_slice(s);Ok(out)
}
fn accepted(rc:i32)->io::Result<()>{
    if rc==0{Ok(())}else{Err(io::Error::other(format!("native service returned 0x{:08x}",rc as u32)))}
}
pub fn request_package<S:HomeService,T>(runtime:&mut ApplicationRuntime<S,T>,
    controller:&mut Controller<'_>,library:&Library,generation:u64,candidate:&PackageCandidate)->io::Result<u64>{
    if !runtime.install_recovery_enabled(){
        return Err(io::Error::other("private installation recovery must be configured first"));
    }
    runtime.request_selected_installation(controller,library,generation,candidate,|path,title|{
        let path=CString::new(path.as_os_str().as_encoded_bytes()).map_err(|e|InstallationRequestError::Rejected(io::Error::other(e)))?;
        let title=title_bytes(title).map_err(InstallationRequestError::Rejected)?;
        let mut attempted=0i32;
        // SAFETY: two initialized, NUL-terminated inputs live for the
        // synchronous service call; the C adapter owns initialization.
        let rc=unsafe{monkey_ps5_request_standard_install(path.as_ptr(),title.as_ptr(),10,&mut attempted)};
        accepted(rc).map_err(|e|if attempted==0{InstallationRequestError::Rejected(e)}else{InstallationRequestError::Uncertain(e)})
    })
}
pub fn poll_package<S:HomeService,T>(runtime:&mut ApplicationRuntime<S,T>,
    controller:&mut Controller<'_>,generation:u64)->io::Result<InstallationStatus>{
    runtime.poll_installation(controller,generation,|title|crate::native_observe::installation_evidence(title.as_str()))
}
/// Explicit OS-managed eject; no forced unmount, no automatic retry.
/// Caller owns all device resources and the checkpoint.
pub fn request_usb_eject<S:HomeService,T,F:FnOnce()->io::Result<()>>(
    runtime:&mut ApplicationRuntime<S,T>,controller:&mut Controller<'_>,
    expected:&MountIdentity,checkpoint:F)->io::Result<EjectSubmission>{
    platform::request_device_eject(runtime,controller,expected,crate::native_observe::usb_presence,checkpoint,|id|{
        if id.source.is_empty()||id.source.len()>=1024||id.source.contains(&0){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"invalid mount source"));
        }
        // SAFETY: fixed eight-byte ID, bounded initialized source buffer,
        // synchronous C call with a final mount identity check.
        accepted(unsafe{monkey_ps5_request_standard_eject(id.slot,id.filesystem_id.as_ptr(),id.source.as_ptr(),id.source.len()as u32)})
    })
}
pub fn observe_usb_eject(expected:&MountIdentity)->EjectObservation{
    platform::observe_eject(expected,crate::native_observe::usb_presence)
}
pub fn request_installed_launch<S:HomeService,T>(runtime:&mut ApplicationRuntime<S,T>,
    controller:&mut Controller<'_>,title:&ApplicationId)->io::Result<()>{
    runtime.request_observed_installed_launch(controller,title,
        |title|crate::native_observe::installation_evidence(title.as_str()),
        Ps5HomeService::launch_installed)
}

#[path = "ps5_home_service.rs"]
mod ps5_home_service;
pub use self::ps5_home_service::Ps5HomeService;

extern "C" {
    fn monkey_ps5_title_dir_available()->i32;
    pub(crate) fn monkey_ps5_register_title_dir(parent:*const c_char,title:*const u8,size:u32,attempted:*mut i32)->i32;
}
pub fn title_dir_available()->bool{
    // SAFETY: checks whether the SDK symbol resolved, no side effects.
    unsafe{monkey_ps5_title_dir_available()==1}
}
pub fn validate_title_dir(folder:&std::path::Path,id:&str)->io::Result<CString>{
    validate_directory(folder,id,false)
}
pub(super) fn validate_directory(folder:&std::path::Path,id:&str,read_boot:bool)->io::Result<CString>{
    use monkey_engine_core::monkey_vfs::{self,Directory,MonkeyVfs,Node};
    use std::fs;
    let invalid=||io::Error::other("expected an extracted local folder named after its title ID");
    if !monkey_engine_core::title_profiles::valid_id(id)||!folder.is_absolute()||
        folder.file_name().and_then(|n|n.to_str())!=Some(id)||folder.canonicalize()?!=folder||
        !fs::symlink_metadata(folder)?.is_dir(){return Err(invalid());}
    for path in ["ampr_zstd.index","ampr_assets.index"]{
        match fs::symlink_metadata(folder.join(path)){
            Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
            _=>return Err(invalid()),
        }
    }
    let mut view=Directory::open(folder)?;
    if read_boot{
        monkey_vfs::check_home(&mut view,id)?;
    }else{
        if !matches!(view.lookup("eboot.bin")?,Node::File{length} if length>0){return Err(invalid());}
        monkey_vfs::check_metadata(&mut view,id)?;
    }
    let parent=folder.parent().and_then(|p|p.to_str()).filter(|p|*p!="/"&&p.len()<1023).ok_or_else(invalid)?;
    CString::new(format!("{parent}/")).map_err(io::Error::other)
}
pub fn register_title_dir<S:HomeService,T>(runtime:&mut ApplicationRuntime<S,T>,
    controller:&mut Controller<'_>,folder:&std::path::Path,title:ApplicationId)->io::Result<u64>{
    if !title_dir_available(){return Err(io::Error::new(io::ErrorKind::Unsupported,"native directory registration unavailable"));}
    let mut service=Ps5HomeService::for_directory(folder,&title)?;
    runtime.register_local_directory(controller,title,|id|service.submit_directory(id))
}
