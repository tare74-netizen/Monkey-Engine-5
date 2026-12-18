// SPDX-License-Identifier: GPL-3.0-or-later
//! Optional local adapter for cooperating title readers. No LAN listener.
//! One client, one generation per connection, one bounded operation per poll.
use super::{NativeApplication,read_activity::Activity};
use monkey_engine_core::{application_data::MAX_READ,controller::Controller,
    home_lifecycle::HomeService,offline_archive::ArchiveSession,platform::ActivityProvider,
    monkey_vfs::{MonkeyVfs,Node}};
use serde_json::{json,Value};
use std::{fs,io::{self,Read,Write},os::unix::{fs::{FileTypeExt,MetadataExt,PermissionsExt},
    net::{UnixListener,UnixStream}},path::{Path,PathBuf},time::{Duration,Instant}};

const MAX_REQUEST:usize=8192;
const TIMEOUT:Duration=Duration::from_secs(10);

// One active peer. Count only payload frames fully written to that peer.
// Status, listing, heartbeat, error and zero-byte EOF replies do not count.
#[derive(Default)]
pub(super) struct Delivery{
    generation:u64,connected:bool,reads:u64,bytes:u64,blocks:Activity,
}
impl Delivery{
    pub(super) fn status(&self,generation:u64)->Value{
        if self.generation!=generation{return Value::Null;}
        json!({"connected":self.connected,"reads":self.reads,"bytes":self.bytes.to_string(),"blocks":self.blocks.json()})
    }
    fn sent(&mut self,generation:u64,size:usize,activity:Activity){
        if generation!=self.generation{*self=Self{generation,..Default::default()};}
        self.connected=true;
        if size!=0{
            self.blocks.add(activity);
            self.reads=self.reads.saturating_add(1);
            self.bytes=self.bytes.saturating_add(size as u64);
        }
    }
}

pub struct ReaderSocket{
    listener:UnixListener,
    path:PathBuf,
    identity:(u64,u64),
    peer:Option<Peer>,
}
pub(crate) struct Peer{
    stream:UnixStream,
    generation:u64,
    request:Vec<u8>,
    reply:Vec<u8>,
    sent:usize,
    valid_reply:bool,
    payload:usize,
    activity:Activity,
    since:Instant,
}

fn private(dir:&Path)->io::Result<()>{
    let m=fs::symlink_metadata(dir)?;
    if !m.is_dir()||m.permissions().mode()&0o077!=0||dir.canonicalize()?!=dir{
        return Err(io::Error::other("reader directory must be private and canonical"));
    }
    Ok(())
}
impl Drop for ReaderSocket{
    fn drop(&mut self){
        if let Ok(m)=fs::symlink_metadata(&self.path){
            if m.file_type().is_socket()&&(m.dev(),m.ino())==self.identity{
                let _=fs::remove_file(&self.path);
            }
        }
    }
}
impl ReaderSocket{
    pub fn configured(root:&Path)->io::Result<Option<Self>>{
        let dir=root.join("reader-v1");
        match fs::symlink_metadata(&dir){
            Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(None),
            other=>{other?;}
        }
        private(root)?;
        private(&dir)?;
        let path=dir.join("title.sock");
        // Never unlink an existing endpoint, even after an unclean shutdown.
        let listener=UnixListener::bind(&path)?;
        let m=fs::symlink_metadata(&path)?;
        let socket=Self{listener,path,identity:(m.dev(),m.ino()),peer:None};
        socket.listener.set_nonblocking(true)?;
        Ok(Some(socket))
    }
    pub fn poll<P:ActivityProvider,S:HomeService>(&mut self,app:&mut NativeApplication<P,ArchiveSession,S>,
        controller:&mut Controller<'_>)->io::Result<bool>{
        let generation=app.status().preview_generation;
        if self.peer.is_none(){
            let (stream,_)=match self.listener.accept(){
                Ok(pair)=>pair,Err(e) if e.kind()==io::ErrorKind::WouldBlock=>return Ok(false),Err(e)=>return Err(e)
            };
            if app.mounted_identity.is_none(){return Ok(false);}
            self.peer=Some(Peer::new(stream,generation)?);
        }
        Peer::poll(&mut self.peer,app,controller)
    }
}
impl Peer{
    pub(crate) fn new(stream:UnixStream,generation:u64)->io::Result<Self>{
        stream.set_nonblocking(true)?;
        Ok(Self{stream,generation,request:Vec::new(),reply:Vec::new(),sent:0,payload:0,activity:Activity::default(),valid_reply:false,since:Instant::now()})
    }
    pub(crate) fn poll<P:ActivityProvider,S:HomeService>(slot:&mut Option<Self>,app:&mut NativeApplication<P,ArchiveSession,S>,
        controller:&mut Controller<'_>)->io::Result<bool>{
        let Some(peer)=slot.as_mut() else{return Ok(false);};
        // Preserve a working connection during a pause, never a partial frame.
        let paused=peer.valid_reply&&peer.request.is_empty()&&peer.sent==peer.reply.len()&&
            app.mounted_run.as_ref().is_some_and(|r|r.reader==peer.generation&&r.release==super::Release::InUse)&&
            app.status().home.state==super::State::Suspended;
        if peer.generation!=app.status().preview_generation||app.mounted_identity.is_none()||(!paused&&peer.since.elapsed()>=TIMEOUT){
            app.delivery.connected=false;*slot=None;return Ok(false);
        }
        if paused{peer.since=Instant::now();}
        match peer.step(app,controller,true){
            Ok(())=>Ok(true),
            Err(e) if e.kind()==io::ErrorKind::WouldBlock=>Ok(false),
            Err(_)=>{app.delivery.connected=false;*slot=None;Ok(false)}
        }
    }
}
fn invalid()->io::Error{io::Error::new(io::ErrorKind::InvalidInput,"invalid reader request")}
fn node(n:Node)->Value{
    match n{Node::Directory=>json!({"directory":true}),Node::File{length}=>json!({"directory":false,"bytes":length})}
}
fn dispatch<P:ActivityProvider,S:HomeService>(app:&mut NativeApplication<P,ArchiveSession,S>,
    controller:&mut Controller<'_>,generation:u64,request:&[u8])->io::Result<(Value,Vec<u8>)>{
    let v:Value=serde_json::from_slice(request).map_err(|_|invalid())?;
    let fields=v.as_object().ok_or_else(invalid)?.len();
    let active=app.mounted_identity.as_ref().ok_or_else(invalid)?;
    if v["op"]=="bind"{
        if fields!=2||generation==0||generation!=app.status().preview_generation||
            v["title_id"].as_str()!=Some(active.title_id.as_str()){return Err(invalid());}
        return Ok((json!({"title_id":active.title_id,"generation":generation}),Vec::new()));
    }
    if v["generation"].as_u64()!=Some(generation)||v["title_id"].as_str()!=Some(active.title_id.as_str()){
        return Err(invalid());
    }
    let path=v["path"].as_str().ok_or_else(invalid)?;
    if path.len()>4096||path.contains(['\\','\0'])||
        (!path.is_empty()&&path.split('/').any(|p|matches!(p,""|"."|".."))){return Err(invalid());}
    let mut port=app.title_port(controller,generation)?;
    let mut data=Vec::new();
    let result=match v["op"].as_str(){
        Some("stat") if fields==4=>node(port.lookup(path)?),
        Some("list") if fields==5&&v.get("after").is_some()=>{
            let after=match &v["after"]{Value::Null=>None,Value::String(s)=>Some(s.as_str()),_=>return Err(invalid())};
            let entries=port.page(path,after)?.into_iter().map(|e|{
                let mut n=node(e.node);n["name"]=json!(e.name);n
            }).collect::<Vec<_>>();
            json!({"entries":entries})
        }
        Some("read") if fields==6=>{
            let off=v["offset"].as_u64().ok_or_else(invalid)?;
            let n=v["length"].as_u64().filter(|n|(1..=MAX_READ as u64).contains(n)).ok_or_else(invalid)?;
            let Node::File{length}=port.lookup(path)? else{return Err(invalid());};
            let count=n.min(length.saturating_sub(off)) as usize;
            if count!=0{data=port.range(path,off,count)?;}
            if data.len()!=count{return Err(io::Error::other("short title read"));}
            json!({"eof":off.saturating_add(count as u64)>=length})
        }
        _=>return Err(invalid()),
    };
    Ok((result,data))
}
impl Peer{
    fn step<P:ActivityProvider,S:HomeService>(&mut self,app:&mut NativeApplication<P,ArchiveSession,S>,
        controller:&mut Controller<'_>,record:bool)->io::Result<()>{
        if self.sent==self.reply.len(){
            let mut buf=[0;MAX_REQUEST];
            let n=self.stream.read(&mut buf)?;
            if n==0||self.request.len()+n>MAX_REQUEST{return Err(invalid());}
            if self.request.is_empty(){self.since=Instant::now();}
            self.request.extend_from_slice(&buf[..n]);
            let Some(end)=self.request.iter().position(|b|*b==b'\n') else{return Ok(());};
            if end+1!=self.request.len(){return Err(invalid());}
            let before=controller.stats();
            let (header,bytes)=match dispatch(app,controller,self.generation,&self.request){
                Ok((result,data))=>(json!({"ok":true,"result":result,"length":data.len()}),data),
                Err(e)=>(json!({"ok":false,"error":format!("{:?}",e.kind()),"length":0}),Vec::new()),
            };
            self.activity=Activity::between(before,controller.stats());
            self.payload=bytes.len();
            self.valid_reply=header["ok"]==true;
            self.request.clear();
            self.reply=serde_json::to_vec(&header)?;
            self.reply.push(b'\n');
            self.reply.extend_from_slice(&bytes);
            self.sent=0;
            self.since=Instant::now();
        }
        let n=self.stream.write(&self.reply[self.sent..])?;
        if n==0{return Err(invalid());}
        self.sent+=n;
        if self.sent==self.reply.len(){
            self.since=Instant::now();
            if record&&self.valid_reply{app.delivery.sent(self.generation,self.payload,self.activity);}
        }
        Ok(())
    }
}

/// Check a separate client against the live generation, without displacing
/// the normal reader or reporting diagnostic traffic as game delivery.
pub(super) fn check_ranges<P:ActivityProvider,S:HomeService>(
    app:&mut NativeApplication<P,ArchiveSession,S>,controller:&mut Controller<'_>,
    generation:u64,path:&str,length:u64,windows:&[(u64,u64)],
)->io::Result<u64>{
    use monkey_engine_core::monkey_vfs::SocketTitle;
    let title=app.mounted_identity.as_ref().ok_or_else(invalid)?.title_id.clone();
    let (client,server)=UnixStream::pair()?;
    let mut peer=Peer::new(server,generation)?;
    std::thread::scope(|scope|{
        let worker=std::thread::Builder::new().name("mmv-check".into()).spawn_scoped(scope,move||{
            let mut view=SocketTitle::from_stream(client,generation,&title)?;
            if view.lookup(path)?!=(Node::File{length}){return Err(invalid());}
            let mut total=0;
            for &(offset,count) in windows{
                let bytes=view.range(path,offset,count as usize)?;
                if bytes.len()!=count as usize{return Err(io::Error::other("short socket read"));}
                total+=count;
            }
            Ok(total)
        })?;
        let start=Instant::now();
        while !worker.is_finished(){
            if start.elapsed()>=TIMEOUT{
                drop(peer);
                let _=worker.join();
                return Err(io::Error::new(io::ErrorKind::TimedOut,"reader check timed out"));
            }
            match peer.step(app,controller,false){
                Ok(())=>{},
                Err(e) if e.kind()==io::ErrorKind::WouldBlock=>std::thread::sleep(Duration::from_millis(1)),
                Err(_)=>break,
            }
        }
        drop(peer);
        worker.join().map_err(|_|io::Error::other("reader check stopped"))?
    })
}
