// SPDX-License-Identifier: GPL-3.0-or-later
//! Small explicit network-settings HTTP transport. The existing application
//! owner polls at most one connection per idle event-loop iteration.
//! No second Controller, worker, scheduler or native launch service.
use super::{NativeApplication,network_web::NetworkWeb};
use monkey_engine_core::{controller::Controller,home_lifecycle::HomeService,
    offline_archive::ArchiveSession,platform::ActivityProvider,persistent_index::NetworkGenerations};
use std::{io::{self,Read,Write},net::{Ipv4Addr,SocketAddrV4,TcpListener,TcpStream},time::{Duration,Instant}};
const PAGE:&str=include_str!("network_page.html");
const SCRIPT:&str=include_str!("network_page.js");
const MAX_HEADER:usize=8192;
const MAX_BODY:usize=16384;
const IO_LIMIT:Duration=Duration::from_secs(2);
pub struct NetworkHttp{listener:TcpListener}
fn invalid()->io::Error{io::Error::new(io::ErrorKind::InvalidData,"invalid HTTP request")}
struct Request{method:String,path:String,foreign_origin:bool,body:Vec<u8>}
fn local_ip(ip:Ipv4Addr)->bool{ip.is_loopback()||ip.is_private()||ip.is_link_local()}
// Numeric LAN/loopback hosts avoid DNS rebinding without requiring a credential.
fn local_host(host:&str)->bool{
    let (name,port)=match host.split_once(':'){Some((n,p))=>(n,Some(p)),None=>(host,None)};
    port.is_none_or(|p|p.parse::<u16>().is_ok_and(|v|v!=0))&&
        (name.eq_ignore_ascii_case("localhost")||name.parse::<Ipv4Addr>().is_ok_and(local_ip))
}
impl NetworkHttp{
    /// Explicit private interface only. No user login or access token.
    /// HTTP is cleartext and unauthenticated: the LAN/firewall controls access.
    pub fn bind(address:SocketAddrV4)->io::Result<Self>{
        Self::bind_with(address,TcpListener::bind)
    }
    fn bind_with(address:SocketAddrV4,mut bind:impl FnMut(SocketAddrV4)->io::Result<TcpListener>)->io::Result<Self>{
        if !local_ip(*address.ip()){return Err(invalid());}
        // Preserve the configured port and narrow access to loopback if the
        // LAN interface is down. Never fall back to a wildcard address.
        let listener=match bind(address){
            Err(e) if e.kind()==io::ErrorKind::AddrNotAvailable&&!address.ip().is_loopback()=>
                bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST,address.port()))?,
            other=>other?,
        };
        listener.set_nonblocking(true)?;
        Ok(Self{listener})
    }
    pub fn local_addr(&self)->io::Result<std::net::SocketAddr>{self.listener.local_addr()}
    pub fn poll<P:ActivityProvider,S:HomeService>(&self,web:&mut NetworkWeb,
        app:&mut NativeApplication<P,ArchiveSession,S>,controller:&mut Controller<'_>,maps:&NetworkGenerations)->io::Result<bool>{
        let (mut stream,_)=match self.listener.accept(){
            Ok(v)=>v,Err(e) if e.kind()==io::ErrorKind::WouldBlock=>return Ok(false),Err(e)=>return Err(e),
        };
        stream.set_nonblocking(false)?;
        stream.set_write_timeout(Some(IO_LIMIT))?;
        let req=match read_request(&mut stream){
            Ok(r)=>r,Err(_)=>{let _=reply(&mut stream,400,"application/json",b"{\"error\":\"invalid request\"}");return Ok(true);}
        };
        let (code,kind,body)=if req.method=="GET"&&req.path=="/"{
            (200,"text/html; charset=utf-8",PAGE.replace("__MONKEY_MOUNT_VERSION__",monkey_engine_core::product_version()).into_bytes())
        }else if req.method=="GET"&&req.path=="/network-page.js"{
            (200,"application/javascript; charset=utf-8",SCRIPT.as_bytes().to_vec())
        }else if req.foreign_origin{
            (403,"application/json",b"{\"error\":\"cross-origin API request rejected\"}".to_vec())
        }else if req.method=="GET"&&req.path.starts_with("/api/banana-network/title-icon/"){
            let image=req.path.strip_prefix("/api/banana-network/title-icon/")
                .and_then(|v|v.parse::<u64>().ok()).and_then(|seq|app.preview_icon(seq));
            match image{
                Some(bytes)=>(200,"image/png",bytes.to_vec()),
                None=>(404,"application/json",b"{}".to_vec()),
            }
        }else if let Some((code,data))=web.dispatch(app,controller,maps,&req.method,&req.path,&req.body){
            (code,"application/json",serde_json::to_vec(&data).map_err(io::Error::other)?)
        }else{(404,"application/json",b"{\"error\":\"not found\"}".to_vec())};
        // A disconnected browser must not tear down the application owner.
        let _=reply(&mut stream,code,kind,&body);Ok(true)
    }
}
fn read_request(s:&mut TcpStream)->io::Result<Request>{
    let deadline=Instant::now()+IO_LIMIT;
    let mut bytes=Vec::new();let mut buf=[0u8;1024];
    let end=loop{
        if let Some(i)=bytes.windows(4).position(|w|w==b"\r\n\r\n"){break i+4;}
        if bytes.len()>=MAX_HEADER{return Err(invalid());}
        s.set_read_timeout(Some(deadline.checked_duration_since(Instant::now()).filter(|d|!d.is_zero()).ok_or_else(invalid)?))?;
        let n=s.read(&mut buf)?;if n==0{return Err(invalid());}bytes.extend_from_slice(&buf[..n]);
    };
    if end>MAX_HEADER{return Err(invalid());}
    let header=std::str::from_utf8(&bytes[..end-4]).map_err(io::Error::other)?;
    let mut lines=header.split("\r\n");let mut first=lines.next().ok_or_else(invalid)?.split(' ');
    let method=first.next().filter(|m|matches!(*m,"GET"|"POST")).ok_or_else(invalid)?.to_owned();
    let path=first.next().filter(|p|p.starts_with('/')&&p.len()<=256&&p.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'/'|b'-'|b'.'))).ok_or_else(invalid)?.to_owned();
    if first.next()!=Some("HTTP/1.1")||first.next().is_some(){return Err(invalid());}
    let mut length=None;let mut host=None;let mut origin=None;let mut fetch_site=None;let mut json=false;
    for line in lines{
        let (k,v)=line.split_once(':').ok_or_else(invalid)?;let v=v.trim();
        if k.eq_ignore_ascii_case("content-length"){
            if length.is_some(){return Err(invalid());}length=Some(v.parse::<usize>().map_err(io::Error::other)?);
        }else if k.eq_ignore_ascii_case("transfer-encoding"){return Err(invalid());}
        else if k.eq_ignore_ascii_case("host"){if host.replace(v).is_some(){return Err(invalid());}}
        else if k.eq_ignore_ascii_case("content-type"){json=v=="application/json";}
        else if k.eq_ignore_ascii_case("origin"){if origin.replace(v).is_some(){return Err(invalid());}}
        else if k.eq_ignore_ascii_case("sec-fetch-site") && fetch_site.replace(v).is_some(){return Err(invalid());}
    }
    let host=host.filter(|h|local_host(h)).ok_or_else(invalid)?;
    let expected_origin=format!("http://{host}");
    let foreign_origin=origin.is_some_and(|v|v!=expected_origin.as_str())||
        fetch_site.is_some_and(|v|v=="cross-site");
    let len=length.unwrap_or(0);
    if len>MAX_BODY||(method=="GET"&&len!=0)||(method=="POST"&&(!json||length.is_none())){return Err(invalid());}
    if bytes.len()>end+len{return Err(invalid());}
    while bytes.len()<end+len{
        s.set_read_timeout(Some(deadline.checked_duration_since(Instant::now()).filter(|d|!d.is_zero()).ok_or_else(invalid)?))?;
        let remaining=(end+len-bytes.len()).min(buf.len());let n=s.read(&mut buf[..remaining])?;
        if n==0{return Err(invalid());}bytes.extend_from_slice(&buf[..n]);
    }
    Ok(Request{method,path,foreign_origin,body:bytes.split_off(end)})
}
fn reply(s:&mut TcpStream,code:u16,kind:&str,body:&[u8])->io::Result<()>{
    let status=match code{200=>"OK",400=>"Bad Request",403=>"Forbidden",404=>"Not Found",409=>"Conflict",501=>"Not Implemented",_=>"Error"};
    write!(s,"HTTP/1.1 {code} {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'\r\n\r\n",body.len())?;
    s.write_all(body)
}

#[test]
fn disconnected_lan_uses_loopback_only_and_does_not_mask_port_conflicts(){
    let lan:SocketAddrV4="192.168.1.10:9876".parse().unwrap();
    let mut attempts=Vec::new();
    let http=NetworkHttp::bind_with(lan,|addr|{
        attempts.push(addr);
        if attempts.len()==1{return Err(io::ErrorKind::AddrNotAvailable.into());}
        TcpListener::bind((Ipv4Addr::LOCALHOST,0))
    }).unwrap();
    assert_eq!(attempts,[lan,SocketAddrV4::new(Ipv4Addr::LOCALHOST,lan.port())]);
    assert!(http.local_addr().unwrap().ip().is_loopback());
    let err=NetworkHttp::bind_with(lan,|addr|{
        assert_eq!(addr,lan);
        Err(io::ErrorKind::AddrInUse.into())
    }).err().unwrap();
    assert_eq!(err.kind(),io::ErrorKind::AddrInUse);
}
