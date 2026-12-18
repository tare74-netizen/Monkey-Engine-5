// SPDX-License-Identifier: GPL-3.0-or-later
//! Linux development loader for the trusted, fixed-path optional module.
//! Not a PS5 loader. No symbols or pointers escape the owning object.
use monkey_engine_core::runtime_observation::{Observation,Report,RuntimeObserver,MAX_REPORTS};
use std::{ffi::{c_char,c_int,c_void,CStr,CString},io,os::unix::ffi::OsStrExt,path::{Path,PathBuf},ptr::NonNull};
#[link(name="dl")]
unsafe extern "C"{
    fn dlopen(name:*const c_char,flags:c_int)->*mut c_void;
    fn dlsym(handle:*mut c_void,name:*const c_char)->*mut c_void;
    fn dlclose(handle:*mut c_void)->c_int;
    fn dlerror()->*const c_char;
}
fn loader_error()->io::Error{
    // dlerror is thread-local and the string is copied before another call.
    let p=unsafe{dlerror()};
    if p.is_null(){io::Error::other("diagnostics loader failed")}
    else{io::Error::other(unsafe{CStr::from_ptr(p)}.to_string_lossy().into_owned())}
}
struct Library(NonNull<c_void>);
impl Drop for Library{
    fn drop(&mut self){unsafe{dlclose(self.0.as_ptr());}}
}
impl Library{
    fn open(path:&Path)->io::Result<Self>{
        if !std::fs::symlink_metadata(path)?.is_file(){return Err(io::Error::other("module must be a regular file"));}
        let path=CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
        // RTLD_NOW | RTLD_LOCAL on Linux; fixed local module, not a user URL.
        NonNull::new(unsafe{dlopen(path.as_ptr(),2)}).map(Self).ok_or_else(loader_error)
    }
    fn symbol(&self,name:&CStr)->io::Result<NonNull<c_void>>{
        NonNull::new(unsafe{dlsym(self.0.as_ptr(),name.as_ptr())}).ok_or_else(loader_error)
    }
}
type Destroy=unsafe extern "C" fn(*mut c_void);
type Record=unsafe extern "C" fn(*mut c_void,*const Observation);
type Reports=unsafe extern "C" fn(*const c_void,*mut Report,usize)->usize;
pub struct Module{
    // Dropped only after the C state has been destroyed.
    _library:Library,
    state:NonNull<c_void>,
    destroy:Destroy,
    record:Record,
    reports:Reports,
    reset:Destroy,
    bytes:usize,
}
// SAFETY: the module's C state is exclusively owned, has no TLS or worker
// threads, and all callbacks are serialized by the mutable Rust owner.
// No symbol is used after the handle is closed.
unsafe impl Send for Module{}
impl Drop for Module{
    fn drop(&mut self){unsafe{(self.destroy)(self.state.as_ptr());}}
}
pub fn module_path()->io::Result<PathBuf>{
    let exe=std::env::current_exe()?;
    let release=exe.parent().and_then(Path::parent).ok_or_else(||io::Error::other("module build directory"))?;
    Ok(release.join("monkey-diagnostics.so"))
}
pub fn available()->bool{
    module_path().ok().and_then(|p|std::fs::symlink_metadata(p).ok()).is_some_and(|m|m.is_file())
}
impl Module{
    pub fn load()->io::Result<Self>{
        let library=Library::open(&module_path()?)?;
        // These are the versioned functions of our locally built module.
        macro_rules! function{($name:literal,$ty:ty)=>{
            unsafe{std::mem::transmute::<*mut c_void,$ty>(library.symbol($name)?.as_ptr())}
        }}
        let abi=function!(c"monkey_diag_abi",unsafe extern "C" fn()->u32);
        if unsafe{abi()}!=1||std::mem::size_of::<Observation>()!=64||std::mem::size_of::<Report>()!=1160{
            return Err(io::Error::other("diagnostics ABI mismatch"));
        }
        let create=function!(c"monkey_diag_create",unsafe extern "C" fn()->*mut c_void);
        let destroy=function!(c"monkey_diag_destroy",Destroy);
        let record=function!(c"monkey_diag_record",Record);
        let reports=function!(c"monkey_diag_reports",Reports);
        let reset=function!(c"monkey_diag_reset",Destroy);
        let allocation=function!(c"monkey_diag_bytes",unsafe extern "C" fn()->usize);
        let bytes=unsafe{allocation()};
        if bytes==0||bytes>64*1024{return Err(io::Error::other("module allocation bound"));}
        let state=NonNull::new(unsafe{create()}).ok_or_else(||io::Error::other("module allocation failed"))?;
        Ok(Self{_library:library,state,destroy,record,reports,reset,bytes})
    }
}
impl RuntimeObserver for Module{
    fn record(&mut self,event:Observation){unsafe{(self.record)(self.state.as_ptr(),&event);}}
    fn reports(&self)->Vec<Report>{
        let mut out=vec![Report::default();MAX_REPORTS];
        let n=unsafe{(self.reports)(self.state.as_ptr(),out.as_mut_ptr(),out.len())};
        out.truncate(n.min(MAX_REPORTS));out
    }
    fn allocated_bytes(&self)->usize{self.bytes}
    fn reset(&mut self){unsafe{(self.reset)(self.state.as_ptr());}}
}
