// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only ordinary title namespace and native attachment contract.
//! No platform system paths, module substitution, or second decoder.
use crate::{application_runtime::ApplicationRuntime,controller::Controller,
    home_lifecycle::{ApplicationId,HomeService},offline_archive::ArchiveSession,title_cache::Title};
use std::io;

pub const MAX_DIRECTORY_PAGE:usize=256;

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum Node{Directory,File{length:u64}}
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct DirectoryEntry{pub name:String,pub node:Node}

/// Exact process-local generation, immutable archive identity and resolved
/// installed application. A provider must never infer an attachment from an
/// equal title ID alone, or retain it after the owner has gone away.
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct Attachment{
    pub application:ApplicationId,
    pub reader_generation:u64,
    pub title:Title,
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum Presence{Absent,Exact,Foreign}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum AttachmentState{Confirmed,Uncertain}
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct AttachmentStatus{pub binding:Attachment,pub state:AttachmentState}

/// Actual read-only view over the active owner. The exclusive scope prevents
/// concurrent source replacement or close. A native adapter must route its
/// serialized filesystem operations back to this same owner; it cannot use
/// the scope as a process-global pointer or expose arbitrary host paths.
pub struct TitlePort<'a,'s,S:HomeService>{
    runtime:&'a mut ApplicationRuntime<S,ArchiveSession>,
    controller:&'a mut Controller<'s>,
    generation:u64,
}
impl<'a,'s,S:HomeService> TitlePort<'a,'s,S>{
    pub fn open(runtime:&'a mut ApplicationRuntime<S,ArchiveSession>,controller:&'a mut Controller<'s>,
        generation:u64)->io::Result<Self>{
        if runtime.status().preview_generation!=generation||
            runtime.preview().and_then(ArchiveSession::mounted_title_files).is_none(){
            return Err(io::Error::other("stale or absent whole-title reader"));
        }
        Ok(Self{runtime,controller,generation})
    }
    pub fn generation(&self)->u64{self.generation}
    pub fn stat(&self,path:&str)->io::Result<Node>{
        self.runtime.preview().ok_or_else(||io::Error::other("title reader closed"))?.mounted_title_stat(path)
    }
    pub fn directory(&self,path:&str,after:Option<&str>,limit:usize)->io::Result<Vec<DirectoryEntry>>{
        self.runtime.preview().ok_or_else(||io::Error::other("title reader closed"))?.mounted_title_directory(path,after,limit)
    }
    pub fn read(&mut self,path:&str,offset:u64,length:usize,pressure:bool)->io::Result<Vec<u8>>{
        self.runtime.sync_guard(self.controller);
        self.controller.set_observation_generation(self.generation);
        self.runtime.preview_mut().ok_or_else(||io::Error::other("title reader closed"))?
            .read_mounted_file(self.controller,path,offset,length,pressure)
    }
}
