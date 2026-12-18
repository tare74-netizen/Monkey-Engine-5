// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only BNP2 adapter for explicitly selected ordinary immutable LAN files.
//! Explicit catalogue requests and bounded reads; no discovery, writes or platform hooks.
//! BNP2 has no transport authentication: use a trusted isolated LAN only.
//! Identity must come from independently trusted content digests.
use crate::{disk_cache::Key,storage::ReadSource};
use std::{io::{self,Read,Write},net::{Shutdown,SocketAddr,SocketAddrV4,TcpStream},time::{Duration,Instant}};

const MAX_READ:usize=4*1024*1024;
const ADVICE_BIT:u64=1<<63;
pub const MAX_ADVISED_READ:usize=256*1024;
const TIMEOUT:Duration=Duration::from_secs(5);
const REQUEST_TIMEOUT:Duration=Duration::from_secs(10);

/// Per-endpoint transport policy, copied to all persistent lanes and reopenings.
/// A policy change never creates a new physical source identity.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Bnp2Options{
    idle_timeout:Duration,
    request_timeout:Duration,
    reconnect:bool,
}
impl Default for Bnp2Options{
    fn default()->Self{Self{idle_timeout:TIMEOUT,request_timeout:REQUEST_TIMEOUT,reconnect:true}}
}
impl Bnp2Options{
    /// RC8 network settings use a bounded timeout in seconds.
    pub fn new(timeout_sec:u64,reconnect:bool)->io::Result<Self>{
        if !(1..=60).contains(&timeout_sec){return Err(invalid("BNP2 timeout bounds"));}
        let timeout=Duration::from_secs(timeout_sec);
        Ok(Self{idle_timeout:timeout,request_timeout:timeout,reconnect})
    }
}

fn timed_out()->io::Error{io::Error::new(io::ErrorKind::TimedOut,"BNP2 request deadline")}
fn remaining(deadline:Instant,idle:Duration)->io::Result<Duration>{
    deadline.checked_duration_since(Instant::now()).filter(|t|!t.is_zero())
        .map(|t|t.min(idle)).ok_or_else(timed_out)
}
fn deadline_error(e:io::Error)->io::Error{
    if matches!(e.kind(),io::ErrorKind::WouldBlock|io::ErrorKind::TimedOut){timed_out()}else{e}
}
fn read_until(stream:&mut TcpStream,mut out:&mut[u8],deadline:Instant,idle:Duration)->io::Result<()>{
    while !out.is_empty(){
        stream.set_read_timeout(Some(remaining(deadline,idle)?))?;
        match stream.read(out){
            Ok(0)=>return Err(io::Error::new(io::ErrorKind::UnexpectedEof,"incomplete BNP2 response")),
            Ok(n)=>out=&mut out[n..],
            Err(e) if e.kind()==io::ErrorKind::Interrupted=>{},
            Err(e)=>return Err(deadline_error(e)),
        }
    }
    remaining(deadline,idle).map(|_|())
}
fn write_until(stream:&mut TcpStream,mut bytes:&[u8],deadline:Instant,idle:Duration)->io::Result<()>{
    while !bytes.is_empty(){
        stream.set_write_timeout(Some(remaining(deadline,idle)?))?;
        match stream.write(bytes){
            Ok(0)=>return Err(io::Error::new(io::ErrorKind::WriteZero,"incomplete BNP2 request")),
            Ok(n)=>bytes=&bytes[n..],
            Err(e) if e.kind()==io::ErrorKind::Interrupted=>{},
            Err(e)=>return Err(deadline_error(e)),
        }
    }
    remaining(deadline,idle).map(|_|())
}

fn invalid(message:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidInput,message)}
fn protocol(message:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidData,message)}

#[derive(Debug,Clone)]
pub struct Bnp2Location{
    address:SocketAddrV4,
    path:String,
    options:Bnp2Options,
}
impl PartialEq for Bnp2Location{
    fn eq(&self,other:&Self)->bool{self.address==other.address&&self.path==other.path}
}
impl Eq for Bnp2Location{}
impl Bnp2Location{
    /// An explicit private/link-local/loopback IPv4 server and relative path.
    pub fn new(address:SocketAddrV4,path:String)->io::Result<Self>{
        let ip=address.ip();
        if address.port()==0||!(ip.is_private()||ip.is_loopback()||ip.is_link_local()){
            return Err(invalid("BNP2 requires an explicit trusted LAN address"));
        }
        if path.len()>4096||path.split('/').any(|p|p.is_empty()||p=="."||p==".."||
            p.chars().any(|c|c=='\\'||c==':'||c.is_control())){
            return Err(invalid("invalid BNP2 relative path"));
        }
        Ok(Self{address,path,options:Bnp2Options::default()})
    }
    pub fn with_options(mut self,options:Bnp2Options)->Self{self.options=options;self}
}
fn connect(address:SocketAddrV4,options:Bnp2Options)->io::Result<TcpStream>{
    Bnp2Location::new(address,"catalogue".into())?;
    let stream=TcpStream::connect_timeout(&SocketAddr::V4(address),options.idle_timeout)?;
    stream.set_read_timeout(Some(options.idle_timeout))?;
    stream.set_write_timeout(Some(options.idle_timeout))?;
    stream.set_nodelay(true)?;
    Ok(stream)
}
/// Fetch the server's advertised read-only manifest. JSON interpretation
/// belongs to the application adapter. No host discovery or implicit refresh.
pub fn catalogue(address:SocketAddrV4)->io::Result<Vec<u8>>{
    catalogue_with_options(address,Bnp2Options::default())
}
pub fn catalogue_with_options(address:SocketAddrV4,options:Bnp2Options)->io::Result<Vec<u8>>{
    control_query(address,options,1,MAX_READ)
}
/// RC8 BNP2 operation 4: read-only server health and cache statistics.
/// No server state is changed and no new transport is introduced.
pub fn server_stats(address:SocketAddrV4,options:Bnp2Options)->io::Result<Vec<u8>>{
    let bytes=control_query(address,options,4,65536)?;
    if !serde_json::from_slice::<serde_json::Value>(&bytes).is_ok_and(|v|v.is_object()){
        return Err(protocol("BNP2 statistics JSON"));
    }
    Ok(bytes)
}
/// BNP2 operation 7 is metadata only. Call after package_catalogue_v1.
pub(crate) fn package_catalogue(address:SocketAddrV4,options:Bnp2Options)->io::Result<Vec<u8>>{
    control_query(address,options,7,MAX_READ)
}
fn control_query(address:SocketAddrV4,options:Bnp2Options,op:u32,cap:usize)->io::Result<Vec<u8>>{
    control_path(address,options,op,cap,"")
}
pub fn mirror_plan(address:SocketAddrV4,path:&str)->io::Result<Vec<(String,u64,usize)>>{
    Bnp2Location::new(address,path.to_owned())?;
    let bytes=control_path(address,Bnp2Options::new(1,false)?,6,256*1024,path)?;
    let bad=||protocol("invalid BNP2 mirror plan");
    let value:serde_json::Value=serde_json::from_slice(&bytes).map_err(|_|bad())?;
    let rows=value.as_array().filter(|a|a.len()<=64).ok_or_else(bad)?;
    rows.iter().map(|r|{
        let name=r["file"].as_str().ok_or_else(bad)?;
        Bnp2Location::new(address,name.to_owned())?;
        let offset=r["offset"].as_u64().ok_or_else(bad)?;
        let len=r["length"].as_u64().filter(|n|(1..=MAX_ADVISED_READ as u64).contains(n)).ok_or_else(bad)?;
        offset.checked_add(len).ok_or_else(bad)?;
        Ok((name.to_owned(),offset,len as usize))
    }).collect()
}
fn control_path(address:SocketAddrV4,options:Bnp2Options,op:u32,cap:usize,path:&str)->io::Result<Vec<u8>>{
    let mut stream=connect(address,options)?;
    let mut request=[0u8;28];
    request[..4].copy_from_slice(b"BNP2");
    request[4..8].copy_from_slice(&op.to_be_bytes());
    request[8..12].copy_from_slice(&1u32.to_be_bytes());
    let deadline=Instant::now()+options.request_timeout;
    request[20..24].copy_from_slice(&(path.len() as u32).to_be_bytes());
    write_until(&mut stream,&request,deadline,options.idle_timeout)?;
    if !path.is_empty(){write_until(&mut stream,path.as_bytes(),deadline,options.idle_timeout)?;}
    let mut response=[0u8;24];read_until(&mut stream,&mut response,deadline,options.idle_timeout)?;
    if &response[..4]!=b"BNP2"||response[8..12]!=1u32.to_be_bytes()||
        response[4..8]!=[0;4]||response[12..20]!=[0;8]{
        return Err(protocol("BNP2 catalogue response"));
    }
    let count=u32::from_be_bytes(response[20..24].try_into().unwrap())as usize;
    if !(2..=cap).contains(&count){return Err(protocol("BNP2 control response size"));}
    let mut bytes=vec![0;count];read_until(&mut stream,&mut bytes,deadline,options.idle_timeout)?;
    Ok(bytes)
}
/// Read-only advertised candidate, not an admission proof.
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct CatalogueFile{
    pub path:String,
    pub size:u64,
    pub revision:Option<String>,
}
pub fn parse_catalogue(address:SocketAddrV4,bytes:&[u8])->io::Result<Vec<CatalogueFile>>{
    if !(2..=MAX_READ).contains(&bytes.len()){return Err(protocol("BNP2 catalogue bounds"));}
    let value:serde_json::Value=serde_json::from_slice(bytes).map_err(|_|protocol("BNP2 catalogue JSON"))?;
    let rows=value.as_array().ok_or_else(||protocol("BNP2 catalogue array"))?;
    if rows.len()>100_000{return Err(protocol("BNP2 catalogue entry budget"));}
    let mut files=std::collections::BTreeMap::new();
    for row in rows{
        let path=row.get("path").and_then(|v|v.as_str()).ok_or_else(||protocol("BNP2 catalogue path"))?;
        Bnp2Location::new(address,path.to_owned())?;
        let size=row.get("size").and_then(|v|v.as_u64()).ok_or_else(||protocol("BNP2 catalogue size"))?;
        let revision=row.get("revision").and_then(|v|v.as_str()).filter(|v|!v.is_empty()&&v.len()<=256).map(str::to_owned);
        if files.insert(path.to_owned(),CatalogueFile{path:path.to_owned(),size,revision}).is_some(){
            return Err(protocol("duplicate BNP2 catalogue path"));
        }
    }
    Ok(files.into_values().collect())
}
pub fn catalogue_files(address:SocketAddrV4)->io::Result<Vec<CatalogueFile>>{
    parse_catalogue(address,&catalogue(address)?)
}
/// Direct server catalogue, no filesystem share. Source filter matches whole
/// path components, not textual prefixes. Depth is relative to that filter.
pub fn forge_candidates(files:&[CatalogueFile],scope:&str,depth:usize)->io::Result<Vec<CatalogueFile>>{
    if !(1..=10).contains(&depth){return Err(invalid("BNP2 scan depth"));}
    Ok(files.iter().filter(|f|{
        let relative=if scope.is_empty(){Some(f.path.as_str())}
            else{f.path.strip_prefix(scope).and_then(|p|p.strip_prefix('/'))};
        relative.is_some_and(|p|p.rsplit('/').next()==Some("ampr_zstd.index")
            &&p.matches('/').count()<=depth&&(128..=512*1024*1024).contains(&f.size))
    }).cloned().collect())
}
pub fn forge_catalogue(address:SocketAddrV4,scope:&str,depth:usize)->io::Result<Vec<CatalogueFile>>{
    if !scope.is_empty(){Bnp2Location::new(address,scope.to_owned())?;}
    forge_candidates(&catalogue_files(address)?,scope,depth)
}
pub struct Bnp2File{
    location:Bnp2Location,
    stream:TcpStream,
    length:u64,
    request_id:u32,
    failed:bool,
}
/// Package transport is independent of ReadSource, mirror advice and archive caching.
pub struct PackageStream(Bnp2File);
impl PackageStream{
    pub(crate) fn connect(location:Bnp2Location,length:u64)->io::Result<Self>{
        let stream=connect(location.address,location.options)?;
        Ok(Self(Bnp2File{location,stream,length,request_id:0,failed:false}))
    }
    pub fn chunk(&mut self,offset:u64,out:&mut[u8])->io::Result<()>{
        if out.is_empty()||offset.checked_add(out.len()as u64).is_none_or(|v|v>self.0.length){
            return Err(invalid("package range"));
        }
        let length=self.0.exchange(8,offset,out)?;
        if length!=self.0.length{return Err(protocol("package length changed"));}
        Ok(())
    }
}
impl Bnp2File{
    pub fn open(location:&Bnp2Location)->io::Result<Self>{
        let stream=connect(location.address,location.options)?;
        let mut file=Self{location:location.clone(),stream,length:0,request_id:0,failed:false};
        file.length=file.exchange(2,0,&mut [])?;
        Ok(file)
    }
    /// Another transport lane to the SAME admitted immutable endpoint.
    /// The caller retains the original source identity; this is not a replica.
    pub(crate) fn open_peer(&self)->io::Result<Self>{
        let peer=Self::open(&self.location)?;
        if peer.length!=self.length{return Err(protocol("BNP2 peer file length changed"));}
        Ok(peer)
    }
    /// Fingerprint once during explicit preparation, not from a status poll.
    pub fn sha256(&mut self)->io::Result<Key>{
        use sha2::{Digest,Sha256};
        let mut h=Sha256::new();
        let mut scratch=vec![0u8;1024*1024];
        let mut offset=0;
        while offset<self.length{
            let count=(self.length-offset).min(scratch.len()as u64)as usize;
            self.read_exact_at(offset,&mut scratch[..count])?;
            h.update(&scratch[..count]);
            offset+=count as u64;
        }
        Ok(h.finalize().into())
    }
    /// Use only with a server explicitly confirmed to support mirror advice.
    /// Returned hints are advisory; the caller must verify the data and enforce
    /// its own capacity, write budget and idle policy.
    pub fn read_with_advice(&mut self,offset:u64,out:&mut[u8])->io::Result<bool>{
        if out.is_empty()||out.len()>MAX_ADVISED_READ||self.length>=ADVICE_BIT||
            offset.checked_add(out.len()as u64).is_none_or(|n|n>self.length){
            return Err(invalid("BNP2 advised range bounds"));
        }
        Ok(self.exchange_admitted(5,offset,out)?&ADVICE_BIT!=0)
    }
    fn exchange(&mut self,op:u32,offset:u64,out:&mut[u8])->io::Result<u64>{
        if out.len()>MAX_READ{return Err(invalid("BNP2 read limit"));}
        if self.failed{return Err(io::Error::new(io::ErrorKind::NotConnected,"BNP2 connection requires reopening"));}
        let result=self.exchange_inner(op,offset,out);
        if result.is_err(){
            // A partial frame must never be reused as a fresh response.
            self.failed=true;
            let _=self.stream.shutdown(Shutdown::Both);
        }
        result
    }
    /// Retry an interrupted read-only exchange once on a fresh socket to the
    /// same admitted immutable endpoint. Never retry protocol or integrity errors.
    /// A partial frame is discarded; the replacement must report the same length.
    fn exchange_admitted(&mut self,op:u32,offset:u64,out:&mut[u8])->io::Result<u64>{
        match self.exchange(op,offset,out){
            Err(e) if self.location.options.reconnect&&matches!(e.kind(),io::ErrorKind::UnexpectedEof|io::ErrorKind::ConnectionReset|
                io::ErrorKind::ConnectionAborted|io::ErrorKind::BrokenPipe|io::ErrorKind::TimedOut|
                io::ErrorKind::WriteZero)=>{
                self.reopen()?;
                self.exchange(op,offset,out)
            },
            result=>result,
        }
    }
    fn exchange_inner(&mut self,op:u32,offset:u64,out:&mut[u8])->io::Result<u64>{
        let options=self.location.options;
        let deadline=Instant::now()+options.request_timeout;
        self.request_id=self.request_id.wrapping_add(1);
        let mut h=[0u8;28];
        h[..4].copy_from_slice(b"BNP2");
        h[4..8].copy_from_slice(&op.to_be_bytes());
        h[8..12].copy_from_slice(&self.request_id.to_be_bytes());
        h[12..20].copy_from_slice(&offset.to_be_bytes());
        h[20..24].copy_from_slice(&(self.location.path.len()as u32).to_be_bytes());
        h[24..28].copy_from_slice(&(out.len()as u32).to_be_bytes());
        let mut frame=Vec::with_capacity(h.len()+self.location.path.len());
        frame.extend_from_slice(&h);
        frame.extend_from_slice(self.location.path.as_bytes());
        write_until(&mut self.stream,&frame,deadline,options.idle_timeout)?;
        let mut response=[0u8;24];
        read_until(&mut self.stream,&mut response,deadline,options.idle_timeout)?;
        if &response[..4]!=b"BNP2"||response[8..12]!=self.request_id.to_be_bytes(){
            return Err(protocol("BNP2 response identity"));
        }
        let status=u32::from_be_bytes(response[4..8].try_into().unwrap());
        let length=u64::from_be_bytes(response[12..20].try_into().unwrap());
        let count=u32::from_be_bytes(response[20..24].try_into().unwrap())as usize;
        if status!=0{
            if count!=0||length!=0{return Err(protocol("invalid BNP2 error frame"));}
            let kind=match status{2=>io::ErrorKind::NotFound,3=>io::ErrorKind::InvalidInput,
                4=>io::ErrorKind::InvalidData,_=>io::ErrorKind::Other};
            return Err(io::Error::new(kind,"BNP2 server rejected read"));
        }
        if count!=out.len()||(op==3&&length!=self.length)||(op==5&&(length&!ADVICE_BIT)!=self.length){
            return Err(protocol("BNP2 length or payload mismatch"));
        }
        read_until(&mut self.stream,out,deadline,options.idle_timeout)?;
        Ok(length)
    }
}
impl ReadSource for Bnp2File{
    fn validate_length(&mut self)->io::Result<()>{
        if self.exchange_admitted(2,0,&mut [])?!=self.length{return Err(protocol("BNP2 file length changed"));}
        Ok(())
    }
    fn len(&self)->u64{self.length}
    fn read_exact_at(&mut self,offset:u64,out:&mut[u8])->io::Result<()>{
        if offset.checked_add(out.len()as u64).is_none_or(|end|end>self.length){
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof,"range outside BNP2 file"));
        }
        let mut at=offset;
        for chunk in out.chunks_mut(MAX_READ){
            self.exchange_admitted(3,at,chunk)?;
            at+=chunk.len()as u64;
        }
        Ok(())
    }
    fn reopen(&mut self)->io::Result<()>{
        let replacement=Self::open(&self.location)?;
        if replacement.length!=self.length{return Err(protocol("BNP2 file length changed"));}
        *self=replacement;
        Ok(())
    }
}

#[cfg(test)]
mod catalogue_tests{
    use super::*;
    use std::net::{Ipv4Addr,TcpListener};
    #[test]
    fn trickled_bytes_cannot_extend_the_request_deadline(){
        let listener=TcpListener::bind((Ipv4Addr::LOCALHOST,0)).unwrap();
        let server=std::thread::spawn({
            let listener=listener.try_clone().unwrap();
            move||{
                let(mut socket,_)=listener.accept().unwrap();
                for _ in 0..50{
                    if socket.write_all(b"x").is_err(){break;}
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        });
        let mut socket=TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let mut bytes=[0;50];
        let error=read_until(&mut socket,&mut bytes,Instant::now()+Duration::from_millis(75),TIMEOUT).unwrap_err();
        assert_eq!(error.kind(),io::ErrorKind::TimedOut);
        drop(socket);server.join().unwrap();
    }
    #[test]
    fn admitted_read_reconnects_after_truncated_response(){admitted_read_recovery_case(true);}
    #[test]
    fn reconnect_disabled_returns_truncated_response_error(){admitted_read_recovery_case(false);}
    fn admitted_read_recovery_case(reconnect:bool){
        let listener=TcpListener::bind((Ipv4Addr::LOCALHOST,0)).unwrap();
        let SocketAddr::V4(address)=listener.local_addr().unwrap()else{panic!("IPv4 expected")};
        listener.set_nonblocking(true).unwrap();
        let server=std::thread::spawn(move||{
            for attempt in 0..if reconnect{2}else{1}{
                let deadline=Instant::now()+Duration::from_secs(8);
                let mut socket=loop{
                    match listener.accept(){
                        Ok((socket,_))=>break socket,
                        Err(e) if e.kind()==io::ErrorKind::WouldBlock&&Instant::now()<deadline=>
                            std::thread::sleep(Duration::from_millis(5)),
                        Err(e)=>panic!("accept failed: {e}"),
                    }
                };
                socket.set_read_timeout(Some(TIMEOUT)).unwrap();
                for op in [2u32,3]{
                    let mut request=[0;28];socket.read_exact(&mut request).unwrap();
                    assert_eq!(u32::from_be_bytes(request[4..8].try_into().unwrap()),op);
                    let mut path=vec![0;u32::from_be_bytes(request[20..24].try_into().unwrap())as usize];
                    socket.read_exact(&mut path).unwrap();assert_eq!(path,b"data");
                    let mut response=[0;24];response[..4].copy_from_slice(b"BNP2");
                    response[8..12].copy_from_slice(&request[8..12]);
                    response[12..20].copy_from_slice(&4u64.to_be_bytes());
                    let payload:&[u8]=if op==2{b""}else{b"abcd"};
                    response[20..24].copy_from_slice(&(payload.len()as u32).to_be_bytes());
                    socket.write_all(&response).unwrap();
                    if op==3&&attempt==0{socket.write_all(b"a").unwrap();break;}
                    socket.write_all(payload).unwrap();
                }
            }
        });
        let options=Bnp2Options::new(5,reconnect).unwrap();
        let mut file=Bnp2File::open(&Bnp2Location::new(address,"data".into()).unwrap().with_options(options)).unwrap();
        let mut bytes=[0;4];let result=file.read_exact_at(0,&mut bytes);
        if reconnect{result.unwrap();assert_eq!(&bytes,b"abcd");}
        else{assert_eq!(result.unwrap_err().kind(),io::ErrorKind::UnexpectedEof);}
        server.join().unwrap();
    }
    #[test]
    fn options_are_bounded_and_do_not_change_source_identity(){
        let addr=SocketAddrV4::new(Ipv4Addr::LOCALHOST,18773);
        let location=Bnp2Location::new(addr,"data".into()).unwrap();
        let options=Bnp2Options::new(60,false).unwrap();
        assert_eq!(options.request_timeout,Duration::from_secs(60));
        assert!(!options.reconnect);
        assert_eq!(location,location.clone().with_options(options));
        assert!(Bnp2Options::new(0,true).is_err());
        assert!(Bnp2Options::new(61,true).is_err());
    }
    #[test]
    fn direct_catalogue_validates_paths_sizes_and_duplicates(){
        let addr=SocketAddrV4::new(Ipv4Addr::LOCALHOST,18773);
        let files=parse_catalogue(addr,br#"[{"path":"alias/title/ampr_zstd.index","size":128,"revision":"r1"},{"path":"alias/title/ampr_zstd-000.pak","size":4096},{"path":"alias2/ampr_zstd.index","size":128}]"#).unwrap();
        assert_eq!(files.len(),3);
        assert_eq!(forge_candidates(&files,"alias",5).unwrap().len(),1);
        assert_eq!(forge_candidates(&files,"",5).unwrap().len(),2);
        for bad in [br#"[{"path":"../x","size":128}]"#.as_slice(),
            br#"[{"path":"x","size":-1}]"#,br#"[{"path":"x","size":1},{"path":"x","size":2}]"#]{
            assert!(parse_catalogue(addr,bad).is_err());
        }
    }
    #[test]
    fn server_statistics_uses_original_control_opcode(){
        let listener=TcpListener::bind((Ipv4Addr::LOCALHOST,0)).unwrap();
        let SocketAddr::V4(address)=listener.local_addr().unwrap()else{panic!("IPv4 expected")};
        let server=std::thread::spawn(move||{
            let(mut socket,_)=listener.accept().unwrap();
            socket.set_read_timeout(Some(TIMEOUT)).unwrap();
            let mut request=[0;28];socket.read_exact(&mut request).unwrap();
            assert_eq!(&request[..4],b"BNP2");assert_eq!(&request[4..8],&4u32.to_be_bytes());
            assert_eq!(&request[8..12],&1u32.to_be_bytes());assert_eq!(&request[12..],&[0;16]);
            let payload=br#"{"hits":42}"#;
            let mut response=[0u8;24];response[..4].copy_from_slice(b"BNP2");
            response[8..12].copy_from_slice(&1u32.to_be_bytes());
            response[20..24].copy_from_slice(&(payload.len()as u32).to_be_bytes());
            socket.write_all(&response).unwrap();socket.write_all(payload).unwrap();
        });
        assert_eq!(server_stats(address,Bnp2Options::default()).unwrap(),br#"{"hits":42}"#);
        server.join().unwrap();
    }
    #[test]
    fn manifest_request_and_response(){
        let listener=TcpListener::bind((Ipv4Addr::LOCALHOST,0)).unwrap();
        let SocketAddr::V4(address)=listener.local_addr().unwrap()else{panic!("IPv4 expected")};
        let server=std::thread::spawn(move||{
            let(mut socket,_)=listener.accept().unwrap();
            socket.set_read_timeout(Some(TIMEOUT)).unwrap();
            let mut request=[0;28];socket.read_exact(&mut request).unwrap();
            assert_eq!(&request[..12],b"BNP2\0\0\0\x01\0\0\0\x01");
            assert_eq!(&request[12..],&[0;16]);
            let payload=b"[]";
            let mut response=[0u8;24];response[..4].copy_from_slice(b"BNP2");
            response[8..12].copy_from_slice(&1u32.to_be_bytes());
            response[20..24].copy_from_slice(&(payload.len()as u32).to_be_bytes());
            socket.write_all(&response).unwrap();socket.write_all(payload).unwrap();
        });
        assert_eq!(catalogue(address).unwrap(),b"[]");server.join().unwrap();
        assert!(catalogue(SocketAddrV4::new(Ipv4Addr::new(8,8,8,8),18773)).is_err());
    }
}
