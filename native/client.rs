// SPDX-License-Identifier: GPL-3.0-or-later
//! Optional consumer library. See monkey_vfs.h for the FFI ownership contract.
#![cfg(unix)]
#![deny(unsafe_op_in_unsafe_fn)]
use monkey_engine_core::{application_data::MAX_READ, monkey_vfs::{SocketTitle,MonkeyVfs,Node}};
use std::{net::Shutdown,sync::{Arc,mpsc},thread,time::Duration};
use std::{collections::BTreeMap,ffi::{c_char,CStr},io::{self,ErrorKind},os::{fd::BorrowedFd,unix::net::UnixStream},
    panic::{catch_unwind,AssertUnwindSafe},path::Path,ptr,sync::{Mutex,atomic::{AtomicU64,Ordering}}};

struct Client{view:SocketTitle,files:BTreeMap<u64,(String,u64)>}
struct Session{
    client:Arc<Mutex<Client>>,
    socket:UnixStream,
    stop:mpsc::Sender<()>,
    worker:thread::JoinHandle<()>,
}
static NEXT:AtomicU64=AtomicU64::new(1);

#[repr(C)]
struct Entry{bytes:u64,directory:u32,name:[u8;1024]}

fn run(f:impl FnOnce()->io::Result<i32>)->i32{
    match catch_unwind(AssertUnwindSafe(f)){
        Ok(Ok(n))=>n,
        Ok(Err(e))=>match e.kind(){
            ErrorKind::InvalidInput=>-1,ErrorKind::NotFound=>-2,
            ErrorKind::NotConnected|ErrorKind::UnexpectedEof|ErrorKind::BrokenPipe|
            ErrorKind::ConnectionReset|ErrorKind::TimedOut|ErrorKind::WouldBlock=>-3,
            ErrorKind::IsADirectory=>-4,_=>-5,
        },
        Err(_)=>-5,
    }
}
fn invalid()->io::Error{ErrorKind::InvalidInput.into()}
// All pointer accesses below rely on the caller's lifetime and size guarantees
// in monkey_vfs.h. No borrowed C strings or output buffers are retained.
unsafe fn string(p:*const c_char)->io::Result<String>{
    if p.is_null(){return Err(invalid());}
    let bytes=unsafe{CStr::from_ptr(p)}.to_bytes();
    if bytes.len()>4096{return Err(invalid());}
    Ok(std::str::from_utf8(bytes).map_err(|_|invalid())?.to_owned())
}
unsafe fn session<'a>(s:*const Session)->io::Result<std::sync::MutexGuard<'a,Client>>{
    unsafe{s.as_ref()}.ok_or_else(invalid)?.client.lock().map_err(|_|io::Error::other("client interrupted"))
}
// Keep the existing ten-second server deadline for other clients and partial
// requests. The heartbeat uses the same generation and mutex as actual reads.
fn start(socket:UnixStream,generation:u64,id:&str)->io::Result<*mut Session>{
    let mut view=SocketTitle::from_stream(socket.try_clone()?,generation,id)?;
    view.check_home()?;
    let client=Arc::new(Mutex::new(Client{view,files:BTreeMap::new()}));
    let idle=Arc::clone(&client);
    let (stop,rx)=mpsc::channel();
    let worker=thread::Builder::new().name("mmv-idle".into()).spawn(move||{
        while let Err(mpsc::RecvTimeoutError::Timeout)=rx.recv_timeout(Duration::from_secs(4)){
            let Ok(mut c)=idle.lock() else{break;};
            if !matches!(c.view.lookup(""),Ok(Node::Directory)){break;}
        }
    })?;
    Ok(Box::into_raw(Box::new(Session{client,socket,stop,worker})))
}
// A cooperating client knows its own title, but may start after the
// reader was opened. Negotiate once on the very stream used for data.
fn active(socket:UnixStream,id:&str)->io::Result<*mut Session>{
    use std::io::{BufRead,BufReader,Read,Write};
    if !monkey_engine_core::title_profiles::valid_id(id){return Err(invalid());}
    let timeout=Some(Duration::from_secs(10));
    socket.set_read_timeout(timeout)?;
    socket.set_write_timeout(timeout)?;
    let mut stream=BufReader::new(socket.try_clone()?);
    let request=serde_json::json!({"op":"bind","title_id":id});
    writeln!(stream.get_mut(),"{request}")?;
    let mut frame=Vec::new();
    (&mut stream).take(1024).read_until(b'\n',&mut frame)?;
    if frame.last()!=Some(&b'\n')||!stream.buffer().is_empty(){return Err(invalid());}
    let reply:serde_json::Value=serde_json::from_slice(&frame).map_err(|_|invalid())?;
    if reply["ok"]!=true||reply["length"].as_u64()!=Some(0)||reply["result"]["title_id"].as_str()!=Some(id){
        return Err(invalid());
    }
    let generation=reply["result"]["generation"].as_u64().filter(|n|*n!=0).ok_or_else(invalid)?;
    drop(stream);
    start(socket,generation,id)
}
#[no_mangle]
unsafe extern "C" fn mmv_connect_active(socket:*const c_char,id:*const c_char)->*mut Session{
    catch_unwind(||{
        let path=unsafe{string(socket)}?;
        let title=unsafe{string(id)}?;
        active(UnixStream::connect(Path::new(&path))?,&title)
    }).ok().and_then(Result::ok).unwrap_or(ptr::null_mut())
}
#[no_mangle]
unsafe extern "C" fn mmv_connect(socket:*const c_char,generation:u64,id:*const c_char)->*mut Session{
    catch_unwind(||{
        let path=unsafe{string(socket)}?;
        start(UnixStream::connect(Path::new(&path))?,generation,&unsafe{string(id)}?)
    }).ok().and_then(Result::ok).unwrap_or(ptr::null_mut())
}
#[no_mangle]
unsafe extern "C" fn mmv_connect_fd(fd:i32,generation:u64,id:*const c_char)->*mut Session{
    if fd<0{return ptr::null_mut();}
    catch_unwind(||{
        let stream=UnixStream::from(unsafe{BorrowedFd::borrow_raw(fd)}.try_clone_to_owned()?);
        start(stream,generation,&unsafe{string(id)}?)
    }).ok().and_then(Result::ok).unwrap_or(ptr::null_mut())
}
#[no_mangle]
unsafe extern "C" fn mmv_disconnect(s:*mut Session){
    if s.is_null(){return;}
    let Session{client:_,socket,stop,worker}=*unsafe{Box::from_raw(s)};
    let _=stop.send(());
    // Interrupt a heartbeat blocked on a dead owner before joining it.
    let _=socket.shutdown(Shutdown::Both);
    let _=worker.join();
}
fn entry(name:&str,node:Node)->io::Result<Entry>{
    if name.len()>=1024{return Err(invalid());}
    let (bytes,directory)=match node{Node::Directory=>(0,1),Node::File{length}=>(length,0)};
    let mut e=Entry{bytes,directory,name:[0;1024]};
    e.name[..name.len()].copy_from_slice(name.as_bytes());Ok(e)
}
#[no_mangle]
unsafe extern "C" fn mmv_stat(s:*const Session,path:*const c_char,out:*mut Entry)->i32{
    run(||{
        if out.is_null(){return Err(invalid());}
        let node=unsafe{session(s)}?.view.lookup(&unsafe{string(path)}?)?;
        unsafe{out.write(entry("",node)?)};Ok(0)
    })
}
#[no_mangle]
unsafe extern "C" fn mmv_list(s:*const Session,path:*const c_char,after:*const c_char,out:*mut Entry)->i32{
    run(||{
        if out.is_null(){return Err(invalid());}
        let after=if after.is_null(){None}else{Some(unsafe{string(after)}?)};
        let page=unsafe{session(s)}?.view.page(&unsafe{string(path)}?,after.as_deref())?;
        if page.len()>32{return Err(invalid());}
        let rows=page.iter().map(|e|entry(&e.name,e.node)).collect::<io::Result<Vec<_>>>()?;
        for (i,row) in rows.into_iter().enumerate(){unsafe{out.add(i).write(row)};}
        Ok(page.len() as i32)
    })
}
#[no_mangle]
unsafe extern "C" fn mmv_open(s:*const Session,path:*const c_char,out:*mut u64)->i32{
    run(||{
        if out.is_null(){return Err(invalid());}
        let mut c=unsafe{session(s)}?;
        if c.files.len()>=256{return Ok(-6);}
        let path=unsafe{string(path)}?;
        let Node::File{length}=c.view.lookup(&path)? else{return Err(ErrorKind::IsADirectory.into());};
        let h=NEXT.try_update(Ordering::Relaxed,Ordering::Relaxed,|n|n.checked_add(1)).map_err(|_|invalid())?;
        c.files.insert(h,(path,length));unsafe{out.write(h)};Ok(0)
    })
}
#[no_mangle]
unsafe extern "C" fn mmv_pread(s:*const Session,h:u64,offset:u64,out:*mut u8,len:usize)->i32{
    run(||{
        if len>MAX_READ||(len!=0&&out.is_null()){return Err(invalid());}
        let mut lock=unsafe{session(s)}?;
        let Client{view,files}=&mut *lock;
        let (path,length)=files.get(&h).ok_or_else(invalid)?;
        let size=length.saturating_sub(offset).min(len as u64) as usize;
        if size==0{return Ok(0);}
        let data=view.range(path,offset,size)?;
        if data.len()!=size{return Err(ErrorKind::UnexpectedEof.into());}
        unsafe{ptr::copy_nonoverlapping(data.as_ptr(),out,size)};
        Ok(size as i32)
    })
}
#[no_mangle]
unsafe extern "C" fn mmv_close(s:*const Session,h:u64)->i32{
    run(||{unsafe{session(s)}?.files.remove(&h).ok_or_else(invalid)?;Ok(0)})
}
