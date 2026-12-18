// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded generated-data diagnostics. No external files or network peers.
use crate::probe_log::ProbeLog;
use monkey_engine_core::{
    decoder::{Codec,Decoder,Limits}, disk_cache::key,
    memory_cache::MemoryCache, dual_ram::{DualRam,Tier}, learning::Learning,
    storage::{MemorySource,ReadSource}, worker_pool::{Job,PoolConfig,WorkerPool},
    settings::Settings, title_profiles::{Profile,Profiles},
};
use std::{io::{self,Write},sync::Arc,time::{Duration,Instant}};

struct Cases<'a>{log:&'a mut ProbeLog,group:&'static str,passed:usize,failed:usize}
impl<'a> Cases<'a>{
    fn new(log:&'a mut ProbeLog,group:&'static str)->Self{Self{log,group,passed:0,failed:0}}
    fn case(&mut self,name:impl std::fmt::Display,ok:bool)->io::Result<()>{
        if ok{self.passed+=1}else{self.failed+=1}
        self.log.record(format_args!("CASE {} {name} {}",self.group,if ok{"PASS"}else{"FAIL"}))
    }
    fn finish(self,result:io::Result<()>)->i32{
        if let Err(e)=result{
            if self.log.record(format_args!("CASES {} incomplete: {e}",self.group)).is_err(){return 96;}
            return 101;
        }
        if self.log.record(format_args!("CASES {} passed={} failed={}",self.group,self.passed,self.failed)).is_err(){96}
        else if self.failed!=0{100}else{0}
    }
}
fn data(n:usize,pattern:usize)->Vec<u8>{
    let mut x=0x5a17_3b29u32;
    (0..n).map(|i|match pattern{
        0=>0,1=>0x42,2=>(i%251)as u8,
        _=>{x^=x<<13;x^=x>>17;x^=x<<5;x as u8}
    }).collect()
}
const SIZES:[usize;8]=[1,3,31,255,4096,16384,65536,262144];
fn encode(codec:Codec,bytes:&[u8])->io::Result<Vec<u8>>{
    match codec{
        Codec::Raw=>Ok(bytes.to_vec()),
        Codec::Zstd=>zstd::bulk::compress(bytes,3),
        Codec::Lz4Block=>Ok(lz4_flex::block::compress(bytes)),
        Codec::Lz4Frame=>{
            let mut e=lz4_flex::frame::FrameEncoder::new(Vec::new());
            e.write_all(bytes)?;e.finish().map_err(io::Error::other)
        }
    }
}
pub fn codecs(log:&mut ProbeLog)->i32{
    let mut c=Cases::new(log,"codec-matrix");
    let result=(||->io::Result<()>{
        let mut d=Decoder::new(Limits{max_input:524288,max_output:524288})?;
        for size in SIZES{for pattern in 0..4{for codec in [Codec::Raw,Codec::Zstd,Codec::Lz4Block,Codec::Lz4Frame]{
            let raw=data(size,pattern);
            let name=format!("{codec:?}/{size}/{pattern}");
            match encode(codec,&raw){
                Ok(packed)=>{
                    c.case(format!("{name}/exact"),d.decode_owned(codec,&packed,size).is_ok_and(|v|v==raw))?;
                    c.case(format!("{name}/short"),d.decode_owned(codec,&packed,size-1).is_err())?;
                    c.case(format!("{name}/long"),d.decode_owned(codec,&packed,size+1).is_err())?;
                    c.case(format!("{name}/recovery"),d.decode_owned(codec,&packed,size).is_ok_and(|v|v==raw))?;
                }
                Err(e)=>{
                    c.log.record(format_args!("encode {name}: {e}"))?;
                    for test in ["exact","short","long","recovery"]{c.case(format!("{name}/{test}"),false)?;}
                }
            }
        }}}
        for level in [1,3,10,22]{
            let raw=data(4096,2);
            let p=zstd::bulk::compress(&raw,level)?;
            c.case(format!("zstd-level-{level}"),d.decode_owned(Codec::Zstd,&p,raw.len()).is_ok_and(|v|v==raw))?;
        }
        let mut p=zstd::bulk::compress(b"abc",1)?;p.extend(zstd::bulk::compress(b"def",1)?);
        c.case("zstd-concatenated",d.decode_owned(Codec::Zstd,&p,6).is_ok_and(|v|v==b"abcdef"))?;
        c.case("zstd-concatenated-short",d.decode_owned(Codec::Zstd,&p,3).is_err())?;
        c.case("input-limit",d.decode_owned(Codec::Raw,&vec![0;524289],1).is_err())?;
        c.case("output-limit",d.decode_owned(Codec::Raw,b"x",524289).is_err())?;
        Ok(())
    })();
    c.finish(result)
}
pub fn memory(log:&mut ProbeLog)->i32{
    let mut c=Cases::new(log,"memory-storage");
    let result=(||->io::Result<()>{
        for size in SIZES{for pattern in 0..4{
            let bytes=data(size,pattern);
            let mut source=MemorySource(&bytes);
            for (at,n) in [(0,size),(size/2,size-size/2),(size-1,1),(size,0)]{
                let mut out=vec![0;n];
                c.case(format!("{size}/{pattern}/{at}/{n}"),source.read_exact_at(at as u64,&mut out).is_ok()&&out==bytes[at..at+n])?;
            }
            c.case(format!("{size}/{pattern}/eof"),source.read_exact_at(size as u64,&mut[0]).is_err())?;
            c.case(format!("{size}/{pattern}/overflow"),source.read_exact_at(u64::MAX,&mut[0]).is_err())?;
        }}
        for n in [1,4,64,4096,65536]{
            let mut cache=MemoryCache::new(n*2,2);
            let b=Arc::new(vec![1;n]);
            c.case(format!("lru/{n}/first"),cache.insert_shared(1,Arc::clone(&b)))?;
            c.case(format!("lru/{n}/second"),cache.insert(2,vec![2;n]))?;
            c.case(format!("lru/{n}/shared"),cache.get_shared(&1).is_some_and(|v|Arc::ptr_eq(&v,&b)))?;
            c.case(format!("lru/{n}/evict"),cache.insert(3,vec![3;n])&&cache.get(&2).is_none()&&cache.get(&1).is_some()&&cache.used_bytes()==2*n)?;
            c.case(format!("lru/{n}/oversized"),!cache.insert(1,vec![0;n*2+1])&&cache.get(&1).is_some())?;
            cache.resize(0);c.case(format!("lru/{n}/resize"),cache.is_empty()&&cache.used_bytes()==0)?;
            let mut dual=DualRam::new(n,n,2);let k=key(b.as_slice());
            c.case(format!("dual/{n}/packed"),dual.store(Tier::Packed,k,Arc::clone(&b)).is_ok_and(|v|v)&&dual.get(Tier::Decoded,&k).is_none())?;
            c.case(format!("dual/{n}/decoded"),dual.store(Tier::Decoded,k,Arc::clone(&b)).is_ok_and(|v|v)&&dual.used()==(n,n))?;
            c.case(format!("dual/{n}/digest-reject"),dual.store(Tier::Decoded,[0;32],Arc::clone(&b)).is_err())?;
            dual.clear();c.case(format!("dual/{n}/clear"),dual.used()==(0,0))?;
        }
        Ok(())
    })();
    c.finish(result)
}
pub fn workers(log:&mut ProbeLog)->i32{
    let mut c=Cases::new(log,"worker-matrix");
    let result=(||->io::Result<()>{
        let mut pool=WorkerPool::new(PoolConfig{max_workers:4,max_jobs:16,
            max_input_bytes:2*1024*1024,max_output_bytes:2*1024*1024,
            decoder:Limits{max_input:131072,max_output:131072}}).map_err(io::Error::other)?;
        for size in [4096,65536]{for active in [1,2,4]{for count in [1,4,16]{
            let raw:Vec<_>=(0..count).map(|i|data(size,i%4)).collect();
            let jobs:Vec<_>=raw.iter().enumerate().map(|(i,b)|{
                let codec=[Codec::Raw,Codec::Zstd,Codec::Lz4Block,Codec::Lz4Frame][i%4];
                Ok(Job{codec,packed:Arc::new(encode(codec,b)?),decoded_len:b.len()})
            }).collect::<io::Result<_>>()?;
            let start=Instant::now();
            let result=pool.execute(jobs.clone(),active);
            let us=start.elapsed().as_micros();
            c.case(format!("{size}/{active}/{count}/ordered/{us}us"),result.is_ok_and(|v|v.len()==raw.len()&&v.iter().zip(&raw).all(|(a,b)|a.as_slice()==b.as_slice())))?;
            let invalid=Job{codec:Codec::Raw,packed:Arc::new(vec![0;3]),decoded_len:2};
            c.case(format!("{size}/{active}/{count}/reject"),pool.execute(vec![invalid],active).is_err())?;
            c.case(format!("{size}/{active}/{count}/reuse"),pool.execute(jobs,active).is_ok_and(|v|v.len()==raw.len()&&v.iter().zip(&raw).all(|(a,b)|a.as_slice()==b.as_slice())))?;
        }}}
        Ok(())
    })();
    c.finish(result)
}
pub fn preferences(log:&mut ProbeLog)->i32{
    let mut c=Cases::new(log,"settings-learning");
    let result=(||->io::Result<()>{
        for bits in 0..128u8{
            let profile=Profile(std::array::from_fn(|i|bits&(1<<i)!=0));
            let mut profiles=Profiles::default();
            let ok=Profile::parse(&profile.encode()).ok()==Some(profile)&&
                profiles.set("PPSA12345",profile).is_ok()&&profiles.get("PPSA12345").ok()==Some(Some(profile))&&
                profiles.get("PPSA12346").ok()==Some(None)&&profiles.playgo("PPSA12345").ok()==Some(true)&&
                profiles.set_playgo("PPSA12345",false).is_ok()&&profiles.playgo("PPSA12345").ok()==Some(false)&&
                profiles.playgo("PPSA12346").ok()==Some(true);
            c.case(format!("profile/{bits}"),ok)?;
        }
        for workers in [0,1,2,4,8,64,65]{
            let s=Settings{max_workers:workers,initial_workers:1,..Settings::default()};
            c.case(format!("workers/{workers}"),s.validate().is_ok()==(1..=64).contains(&workers))?;
        }
        for cap in [1,4,16,64]{
            let mut l=Learning::new(cap,100);let k=key(b"sample");
            for i in 1..=4{
                l.observe(k,200);
                c.case(format!("learning/{cap}/{i}"),l.evidence(&k).is_some_and(|e|e.reads==i&&e.slow_reads==i)&&l.repeated_wait(&k)==(i>=3))?;
            }
            for i in 0..cap+1{l.observe(key(&i.to_le_bytes()),1);}
            c.case(format!("learning/{cap}/budget"),l.tracked_entries()==cap&&l.evidence(&k).is_none())?;
            l.clear();c.case(format!("learning/{cap}/clear"),l.tracked_entries()==0)?;
        }
        Ok(())
    })();
    c.finish(result)
}

pub fn network(log:&mut ProbeLog)->i32{
    use std::net::{Ipv4Addr,TcpListener,TcpStream,UdpSocket};
    use std::io::Read;
    let mut c=Cases::new(log,"loopback-network");
    let result=(||->io::Result<()>{
        let timeout=Duration::from_secs(3);
        // Connect before accept: no blocking accept on a failed connection.
        for n in [1,31,4096,16384]{
            let attempt=(||->io::Result<bool>{
                let listener=TcpListener::bind((Ipv4Addr::LOCALHOST,0))?;
                let mut client=TcpStream::connect_timeout(&listener.local_addr()?,timeout)?;
                listener.set_nonblocking(true)?;
                let deadline=Instant::now()+timeout;
                let mut server=loop{match listener.accept(){
                    Ok((socket,_))=>break socket,
                    Err(e) if e.kind()==io::ErrorKind::WouldBlock&&Instant::now()<deadline=>std::thread::sleep(Duration::from_millis(5)),
                    Err(e)=>return Err(e),
                }};
                // The listener is nonblocking, but connected peers use bounded
                // blocking IO, as in the passing BananaPipe fixture.
                let at=|stage:&str,e:io::Error|io::Error::new(e.kind(),format!("{stage}: {e}"));
                for (name,socket) in [("client",&client),("server",&server)]{
                    socket.set_nonblocking(false).map_err(|e|at(name,e))?;
                    socket.set_read_timeout(Some(timeout)).map_err(|e|at("read timeout",e))?;
                    socket.set_write_timeout(Some(timeout)).map_err(|e|at("write timeout",e))?;
                    socket.set_nodelay(true).map_err(|e|at("nodelay",e))?;
                }
                let raw=data(n,3);let mut out=vec![0;n];
                client.write_all(&raw).map_err(|e|at("client write",e))?;
                server.read_exact(&mut out).map_err(|e|at("server read",e))?;
                if out!=raw{return Ok(false);}
                server.write_all(&out).map_err(|e|at("server write",e))?;
                out.fill(0);client.read_exact(&mut out).map_err(|e|at("client read",e))?;
                Ok(out==raw)
            })();
            if let Err(ref e)=attempt{c.log.record(format_args!("TCP {n}: {e}"))?;}
            c.case(format!("tcp/{n}"),attempt.is_ok_and(|v|v))?;
        }
        for n in [1,31,512,1024]{
            let attempt=(||->io::Result<bool>{
                let a=UdpSocket::bind((Ipv4Addr::LOCALHOST,0))?;
                let b=UdpSocket::bind((Ipv4Addr::LOCALHOST,0))?;
                b.set_read_timeout(Some(timeout))?;a.set_write_timeout(Some(timeout))?;
                let raw=data(n,2);let mut out=vec![0;n+1];
                if a.send_to(&raw,b.local_addr()?)?!=n{return Ok(false);}
                let (read,peer)=b.recv_from(&mut out)?;
                Ok(read==n&&out[..read]==raw&&peer==a.local_addr()?)
            })();
            if let Err(ref e)=attempt{c.log.record(format_args!("UDP {n}: {e}"))?;}
            c.case(format!("udp/{n}"),attempt.is_ok_and(|v|v))?;
        }
        Ok(())
    })();
    c.finish(result)
}

pub fn bnp2(log:&mut ProbeLog)->i32{
    use monkey_engine_core::bananapipe::{self,Bnp2Location,Bnp2File};
    use std::{io::Read,net::{Ipv4Addr,SocketAddr,TcpListener}};
    let mut c=Cases::new(log,"bananapipe-loopback");
    let result=(||->io::Result<()>{
        let listener=TcpListener::bind((Ipv4Addr::LOCALHOST,0))?;
        let SocketAddr::V4(address)=listener.local_addr()? else{return Err(io::Error::other("IPv4 expected"));};
        let raw=data(65536,3);
        let served=raw.clone();
        listener.set_nonblocking(true)?;
        // Private generated-data peer. Bounded connections, requests and
        // deadlines; never open a path from the incoming request.
        let peer=std::thread::Builder::new().spawn(move||->io::Result<()>{
            let deadline=Instant::now()+Duration::from_secs(30);
            for _ in 0..2{
                let mut socket=loop{match listener.accept(){
                    Ok((socket,_))=>break socket,
                    Err(e) if e.kind()==io::ErrorKind::WouldBlock&&Instant::now()<deadline=>std::thread::sleep(Duration::from_millis(5)),
                    Err(e)=>return Err(e),
                }};
                socket.set_nonblocking(false)?;
                socket.set_read_timeout(Some(Duration::from_secs(3)))?;
                socket.set_write_timeout(Some(Duration::from_secs(3)))?;
                for _ in 0..16{
                    if Instant::now()>=deadline{return Err(io::Error::other("fixture peer deadline"));}
                    let mut h=[0u8;28];
                    match socket.read_exact(&mut h){
                        Ok(())=>{},
                        Err(e) if e.kind()==io::ErrorKind::UnexpectedEof=>break,
                        Err(e)=>return Err(e),
                    }
                    if &h[..4]!=b"BNP2"{return Err(io::Error::other("fixture magic"));}
                    let op=u32::from_be_bytes([h[4],h[5],h[6],h[7]]);
                    let offset=u64::from_be_bytes([h[12],h[13],h[14],h[15],h[16],h[17],h[18],h[19]]);
                    let path_len=u32::from_be_bytes([h[20],h[21],h[22],h[23]])as usize;
                    let count=u32::from_be_bytes([h[24],h[25],h[26],h[27]])as usize;
                    if path_len>64||count>served.len(){return Err(io::Error::other("fixture bounds"));}
                    let mut path=vec![0;path_len];socket.read_exact(&mut path)?;
                    let (length,payload)=match op{
                        1 if path.is_empty()&&count==0=>(0,&b"[]"[..]),
                        2 if path==b"fixture.bin"&&count==0=>(served.len()as u64,&[][..]),
                        3|5 if path==b"fixture.bin"=>{
                            let start=usize::try_from(offset).map_err(io::Error::other)?;
                            let end=start.checked_add(count).filter(|&v|v<=served.len()).ok_or_else(||io::Error::other("fixture range"))?;
                            let length=served.len()as u64|if op==5{1u64<<63}else{0};
                            (length,&served[start..end])
                        }
                        _=>return Err(io::Error::other("fixture operation")),
                    };
                    let mut response=[0u8;24];response[..4].copy_from_slice(b"BNP2");
                    response[8..12].copy_from_slice(&h[8..12]);
                    response[12..20].copy_from_slice(&length.to_be_bytes());
                    response[20..24].copy_from_slice(&(payload.len()as u32).to_be_bytes());
                    socket.write_all(&response)?;socket.write_all(payload)?;
                    if op==1{break;}
                }
            }
            Ok(())
        })?;
        let client_result=(||->io::Result<()>{
            let cat=bananapipe::catalogue(address);
            if let Err(ref e)=cat{c.log.record(format_args!("BNP2 catalogue: {e}"))?;}
            c.case("catalogue",cat.is_ok_and(|v|v==b"[]"))?;
            let location=Bnp2Location::new(address,"fixture.bin".into())?;
            let mut file=Bnp2File::open(&location)?;
            c.case("length",file.len()==raw.len()as u64)?;
            for (at,n) in [(0,1),(1,31),(4095,2),(4096,4096),(32768,8192),(65535,1)]{
                let mut out=vec![0;n];
                c.case(format!("range/{at}/{n}"),file.read_exact_at(at as u64,&mut out).is_ok()&&out==raw[at..at+n])?;
            }
            let mut advised=[0u8;32];
            c.case("advice",file.read_with_advice(64,&mut advised).is_ok_and(|v|v)&&advised==raw[64..96])?;
            c.case("digest",file.sha256().is_ok_and(|v|v==key(&raw)))?;
            c.case("length-recheck",file.validate_length().is_ok())?;
            c.case("out-of-range",file.read_exact_at(raw.len()as u64,&mut[0]).is_err())?;
            c.case("reject-parent",Bnp2Location::new(address,"../fixture.bin".into()).is_err())?;
            Ok(())
        })();
        // The socket closes before the join, including the error path.
        let peer_result=peer.join().map_err(|_|io::Error::other("fixture peer panic"))?;
        if let Err(ref e)=peer_result{c.log.record(format_args!("BNP2 fixture peer: {e}"))?;}
        c.case("peer-completed",peer_result.is_ok())?;
        client_result
    })();
    c.finish(result)
}

/* Performance samples use generated data only. Log and validation outside the
 * timed section. Report delivered logical MiB/s, not physical storage speed. */
fn perf_data(n:usize, seed:u32, mixed:bool)->Vec<u8>{
    let mut x=seed;
    (0..n).map(|i|{
        x^=x<<13;x^=x>>17;x^=x<<5;
        if mixed && i%4096<3072{((i+seed as usize)%251)as u8}else{x as u8}
    }).collect()
}
pub(crate) fn perf_report(log:&mut ProbeLog,name:&str,bytes:usize,times:&mut[f64])->io::Result<()>{
    if times.is_empty() || times.iter().any(|t|!t.is_finite()||*t<=0.0){
        return Err(io::Error::other("invalid benchmark timer"));
    }
    times.sort_by(f64::total_cmp);
    let median=times[times.len()/2];
    let p95=times[(times.len()*95).div_ceil(100)-1];
    let mib=bytes as f64/1048576.0;
    log.record(format_args!("PERF {name} samples={} bytes_per_sample={bytes} median_ms={:.3} p95_ms={:.3} median_MiB_s={:.2} min_MiB_s={:.2}",
        times.len(),median*1000.0,p95*1000.0,mib/median,mib/p95))
}
pub fn performance(log:&mut ProbeLog)->i32{
    use std::hint::black_box;
    let result=(||->io::Result<()>{
        log.record(format_args!("PERF scope=synthetic release build; no logging during timing; output checks outside timing"))?;
        for size in [65536,262144,1048576]{
            for mixed in [true,false]{
                let raw=perf_data(size,0x5a17_3b29,mixed);
                for codec in [Codec::Raw,Codec::Zstd,Codec::Lz4Block,Codec::Lz4Frame]{
                    let packed=encode(codec,&raw)?;
                    let mut d=Decoder::new(Limits{max_input:packed.len(),max_output:size})?;
                    let mut out=vec![0;size];
                    d.decode_into(codec,&packed,&mut out)?;
                    if out!=raw{return Err(io::Error::other("decoder warmup mismatch"));}
                    let rounds=16*1024*1024/size;
                    let mut samples=[0.0;7];
                    for t in &mut samples{
                        let start=Instant::now();
                        for _ in 0..rounds{
                            d.decode_into(codec,black_box(&packed),black_box(&mut out))?;
                            black_box(&out);
                        }
                        *t=start.elapsed().as_secs_f64();
                        if out!=raw{return Err(io::Error::other("decoder output mismatch"));}
                    }
                    perf_report(log,&format!("decoder/{codec:?}/block={size}/mixed={mixed}/packed={}",packed.len()),size*rounds,&mut samples)?;
                }
            }
        }
        let size=262144;
        let blocks=16;
        let raw:Vec<_>=(0..blocks).map(|i|perf_data(size,0x5a17_3b29+i as u32,true)).collect();
        let mut pool=WorkerPool::new(PoolConfig{max_workers:8,max_jobs:blocks,
            max_input_bytes:8*1024*1024,max_output_bytes:8*1024*1024,
            decoder:Limits{max_input:524288,max_output:size}}).map_err(io::Error::other)?;
        for codec in [Codec::Zstd,Codec::Lz4Block]{
            let jobs:Vec<_>=raw.iter().map(|b|Ok(Job{codec,packed:Arc::new(encode(codec,b)?),decoded_len:size})).collect::<io::Result<_>>()?;
            for active in [1,2,4,8]{
                let check=|v:&[Arc<Vec<u8>>]|v.len()==raw.len()&&v.iter().zip(&raw).all(|(a,b)|a.as_slice()==b.as_slice());
                let warm=pool.execute(jobs.clone(),active).map_err(io::Error::other)?;
                if !check(&warm){return Err(io::Error::other("pool warmup mismatch"));}
                let mut samples=[0.0;7];
                for t in &mut samples{
                    let mut elapsed=0.0;
                    for _ in 0..4{
                        let start=Instant::now();
                        let out=pool.execute(jobs.clone(),active).map_err(io::Error::other)?;
                        elapsed+=start.elapsed().as_secs_f64();
                        if !check(&out){return Err(io::Error::other("pool output mismatch"));}
                        black_box(&out);
                    }
                    *t=elapsed;
                }
                perf_report(log,&format!("worker/{codec:?}/workers={active}/block={size}/jobs={blocks}"),size*blocks*4,&mut samples)?;
            }
        }
        for entries in [16usize,256,1024,4096]{
            let mut cache=MemoryCache::new(entries*1024,entries);
            for i in 0..entries{if !cache.insert(i,vec![42;1024]){return Err(io::Error::other("cache insertion"));}}
            let queries=100000;
            let mut samples=[0.0;7];
            let mut sum=0u64;
            for t in &mut samples{
                let start=Instant::now();
                for i in 0..queries{
                    let value=cache.get(&black_box((i*17)%entries)).ok_or_else(||io::Error::other("cache miss"))?;
                    sum+=u64::from(black_box(value[0]));
                }
                *t=start.elapsed().as_secs_f64()*1e9/queries as f64;
            }
            if sum!=42*queries as u64*7{return Err(io::Error::other("cache output mismatch"));}
            samples.sort_by(f64::total_cmp);
            log.record(format_args!("PERF cache/entries={entries} samples=7 queries_per_sample={queries} median_ns_hit={:.1} p95_sample_mean_ns_hit={:.1}",samples[3],samples[6]))?;
        }
        Ok(())
    })();
    match result{
        Ok(())=>0,
        Err(e)=>if log.record(format_args!("PERF incomplete: {e}")).is_err(){96}else{103},
    }
}
