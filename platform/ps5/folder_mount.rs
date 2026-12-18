// SPDX-License-Identifier: GPL-3.0-or-later
//! One explicit read-only view of a validated local folder. Never a Home provider.
use std::{io,path::Path};
use serde_json::Value;
#[cfg(target_os="freebsd")]
use serde_json::json;

#[cfg(any(test,target_os="freebsd"))]
fn source_allowed(root:&Path,source:&Path,title:&str)->bool{
    !root.starts_with(source)&&(!source.starts_with(root)||
        (source.parent()==Some(root.join("title-export").as_path())&&
         source.file_name().and_then(|v|v.to_str())==Some(title)))
}

#[cfg(target_os="freebsd")]
mod native{
    use super::*;
    use std::{ffi::{CString,c_char},fs,os::unix::{ffi::OsStrExt,fs::{DirBuilderExt,MetadataExt}},path::PathBuf};
    extern "C"{
        fn monkey_folder_identity(src:*const c_char,dst:*const c_char,id:*mut u8)->i32;
        fn monkey_folder_mount(src:*const c_char,dst:*const c_char)->i32;
        fn monkey_folder_unmount(src:*const c_char,dst:*const c_char,id:*const u8)->i32;
    }
    pub struct Mount{
        src:CString,dst:CString,path:PathBuf,title:String,verified:bool,token:u128,fsid:Option<[u8;8]>,under:(u64,u64),
    }
    fn error(n:i32)->io::Error{io::Error::from_raw_os_error(-n)}
    impl Mount{
        fn identity(&self)->io::Result<Option<([u8;8],bool)>>{
            let mut id=[0;8];
            // SAFETY: both C strings live through the call and id holds eight bytes.
            match unsafe{monkey_folder_identity(self.src.as_ptr(),self.dst.as_ptr(),id.as_mut_ptr())}{
                0=>Ok(None),1=>Ok(Some((id,true))),2=>Ok(Some((id,false))),e=>Err(error(e)),
            }
        }
        pub fn ticket(&self)->String{format!("{}-{}-{}",self.title,self.under.1,self.token)}
        pub fn status(&self)->Value{
            let exact=self.verified&&matches!(self.identity(),Ok(Some((id,true))) if self.fsid==Some(id));
            json!({"ticket":self.ticket(),"title_id":self.title,"target":self.path,"confirmed":exact,"read_only":exact})
        }
        pub fn attach(slot:&mut Option<Self>,root:&Path,source:&Path,title:&str)->io::Result<Value>{
            if slot.is_some()||!source_allowed(root,source,title)||
                root.canonicalize()?!=root||fs::symlink_metadata(root)?.mode()&0o077!=0{
                return Err(io::Error::other("private mount location unavailable"));
            }
            crate::native_actions::validate_directory(source,title,true)?;
            let path=root.join("folder-view-v1");
            let src=CString::new(source.as_os_str().as_bytes()).map_err(io::Error::other)?;
            let dst=CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
            fs::DirBuilder::new().mode(0o700).create(&path)?;
            let meta=fs::symlink_metadata(&path)?;
            let token=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
            let m=Self{src,dst,path,title:title.into(),verified:false,token,fsid:None,under:(meta.dev(),meta.ino())};
            // SAFETY: canonical, validated source and freshly created private target.
            let rc=unsafe{monkey_folder_mount(m.src.as_ptr(),m.dst.as_ptr())};
            if rc!=0{
                if matches!(m.identity(),Ok(None)){let _=fs::remove_dir(&m.path);}
                return Err(error(rc));
            }
            let m=slot.insert(m);
            let (id,flags)=m.identity()?.ok_or_else(||io::Error::other("mount not visible"))?;
            m.fsid=Some(id);
            if !flags{
                Self::detach(slot)?;
                return Err(io::Error::other("required mount flags missing"));
            }
            use monkey_engine_core::monkey_vfs::{Directory,check_home};
            if let Err(e)=Directory::open(&m.path).and_then(|mut view|check_home(&mut view,title)){
                Self::detach(slot)?;
                return Err(e);
            }
            m.verified=true;
            let status=m.status();
            if status["confirmed"]!=true{return Err(io::Error::other("mount changed"));}
            Ok(status)
        }
        pub fn detach(slot:&mut Option<Self>)->io::Result<()>{
            let m=slot.as_ref().ok_or_else(||io::Error::other("no folder mount"))?;
            if let Some((id,_))=m.identity()?{
                if m.fsid!=Some(id){return Err(io::Error::other("mount ownership unconfirmed"));}
                // SAFETY: C checks both names and the original filesystem ID again.
                let rc=unsafe{monkey_folder_unmount(m.src.as_ptr(),m.dst.as_ptr(),id.as_ptr())};
                if rc!=0{return Err(error(rc));}
            }
            let meta=fs::symlink_metadata(&m.path)?;
            if m.identity()?.is_some()||(meta.dev(),meta.ino())!=m.under{
                return Err(io::Error::other("private mount location changed"));
            }
            fs::remove_dir(&m.path)?;
            *slot=None;
            Ok(())
        }
    }
}
#[cfg(target_os="freebsd")]
pub use native::Mount;
#[cfg(not(target_os="freebsd"))]
pub struct Mount;
#[cfg(not(target_os="freebsd"))]
impl Mount{
    pub fn ticket(&self)->String{String::new()}
    pub fn status(&self)->Value{Value::Null}
    pub fn attach(_: &mut Option<Self>,_:&Path,_:&Path,_:&str)->io::Result<Value>{
        Err(io::ErrorKind::Unsupported.into())
    }
    pub fn detach(_: &mut Option<Self>)->io::Result<()>{Err(io::ErrorKind::Unsupported.into())}
}

#[test]
fn only_exact_export_is_allowed_inside_management_storage(){
    let root=Path::new("/data/manager");
    let allowed=|path:&str|source_allowed(root,Path::new(path),"PPSA12345");
    assert!(allowed("/data/manager/title-export/PPSA12345"));
    assert!(allowed("/mnt/usb0/PPSA12345"));
    for path in ["/data","/data/manager","/data/manager/title-export/PPSA99999",
        "/data/manager/title-export.partial/PPSA12345","/data/manager/reader-v1/PPSA12345",
        "/data/manager/title-export/sub/PPSA12345"]{
        assert!(!allowed(path));
    }
}
