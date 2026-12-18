// SPDX-License-Identifier: GPL-3.0-or-later
//! Explicit source for archive volumes. A remote index is staged separately;
//! its volume paths are logical names, never local payload placeholders.
use crate::{bananapipe::{Bnp2Location,Bnp2Options},storage::{CopyEndpoint,CopyHandle}};
use std::{io,net::SocketAddrV4,path::{Path,PathBuf}};
#[derive(Clone,Debug,Default)]
pub(crate) enum ArchiveOrigin{
    #[default] Local,
    Network{address:SocketAddrV4,root:String,index_name:PathBuf,staged_root:PathBuf,options:Bnp2Options},
}
impl ArchiveOrigin{
    pub(crate) fn network(address:SocketAddrV4,path:&str,staged_root:PathBuf)->io::Result<Self>{
        Bnp2Location::new(address,path.to_owned())?;
        let (root,name)=path.rsplit_once('/').unwrap_or(("",path));
        Ok(Self::Network{address,root:root.to_owned(),index_name:PathBuf::from(name),staged_root,options:Bnp2Options::default()})
    }
    pub(crate) fn with_network_options(mut self,policy:Bnp2Options)->Self{
        if let Self::Network{options,..}=&mut self{*options=policy;}
        self
    }
    pub(crate) fn is_network(&self)->bool{matches!(self,Self::Network{..})}
    pub(crate) fn endpoint(&self,path:&Path)->io::Result<CopyEndpoint>{
        match self{
            Self::Local=>Ok(CopyEndpoint::Local(path.to_path_buf())),
            Self::Network{address,root,staged_root,options,..}=>{
                let name=path.strip_prefix(staged_root).ok().and_then(Path::to_str)
                    .ok_or_else(||io::Error::other("volume outside staged index root"))?;
                let name=if root.is_empty(){name.to_owned()}else{format!("{root}/{name}")};
                Ok(CopyEndpoint::BananaPipe(Bnp2Location::new(*address,name)?.with_options(*options)))
            }
        }
    }
    pub(crate) fn open(&self,path:&Path)->io::Result<CopyHandle>{CopyHandle::open(&self.endpoint(path)?)}
    pub(crate) fn index_name<'a>(&'a self,index:&'a Path)->io::Result<&'a Path>{
        match self{
            Self::Local=>index.file_name().map(Path::new).ok_or_else(||io::Error::other("invalid index name")),
            Self::Network{index_name,..}=>Ok(index_name),
        }
    }
}
