// SPDX-License-Identifier: GPL-3.0-or-later
//! Ordinary synthetic file + loopback BNP2 peer, independent reference digests.
use monkey_engine_core::{bananapipe::{Bnp2Location},controller::Request,
    decoder::Codec,disk_cache::key,engine_registry::{EngineRegistry,RuntimeInitConfig},
    prepared_file::FileManifest,storage::{CopyEndpoint,CopyMode}};
use std::{fs,io::{Read,Write},net::{Ipv4Addr,SocketAddrV4,TcpListener},sync::{Arc,atomic::{AtomicUsize,Ordering}}};

#[test]
fn explicit_local_and_bnp2_share_controller(){
    let bytes:Vec<u8>=(0..32768).map(|i|(i%251)as u8).collect();
    let data=bytes.clone();
    let listener=TcpListener::bind((Ipv4Addr::LOCALHOST,0)).unwrap();
    let address=match listener.local_addr().unwrap(){std::net::SocketAddr::V4(a)=>a,_=>unreachable!()};
    let reads=Arc::new(AtomicUsize::new(0));
    let observed=reads.clone();
    let peer=std::thread::spawn(move||{
        let (mut stream,_)=listener.accept().unwrap();
        stream.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
        loop{
            let mut h=[0;28];
            if stream.read_exact(&mut h).is_err(){break;}
            assert_eq!(&h[..4],b"BNP2");
            let op=u32::from_be_bytes(h[4..8].try_into().unwrap());
            let off=u64::from_be_bytes(h[12..20].try_into().unwrap())as usize;
            let path_len=u32::from_be_bytes(h[20..24].try_into().unwrap())as usize;
            let n=u32::from_be_bytes(h[24..28].try_into().unwrap())as usize;
            assert_eq!(path_len,12);
            let mut path=[0;12];stream.read_exact(&mut path).unwrap();
            assert_eq!(&path,b"data/raw.bin");
            assert!(op==2||op==3);
            assert!(off+n<=data.len());
            let payload=if op==3{observed.fetch_add(1,Ordering::Relaxed);&data[off..off+n]}else{&[]};
            let mut res=[0;24];
            res[..4].copy_from_slice(b"BNP2");res[8..12].copy_from_slice(&h[8..12]);
            res[12..20].copy_from_slice(&(data.len()as u64).to_be_bytes());
            res[20..24].copy_from_slice(&(payload.len()as u32).to_be_bytes());
            if stream.write_all(&res).and_then(|_|stream.write_all(payload)).is_err(){break;}
        }
    });
    let dir=std::env::temp_dir().join(format!("bnp2-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&dir).unwrap();
    let file=dir.join("raw.bin");fs::write(&file,&bytes).unwrap();
    let manifest=FileManifest{packed_length:bytes.len()as u64,packed_sha256:key(&bytes),
        logical_length:bytes.len()as u64,blocks:bytes.chunks(4096).enumerate().map(|(i,b)|Request{
            offset:(i*4096)as u64,packed_len:b.len(),decoded_len:b.len(),codec:Codec::Raw,
            packed_sha256:key(b),decoded_sha256:key(b),
        }).collect()};
    let endpoints=[CopyEndpoint::Local(file.clone()),CopyEndpoint::BananaPipe(
        Bnp2Location::new(address,"data/raw.bin".into()).unwrap())];
    let mut registry=EngineRegistry::initialize(RuntimeInitConfig::default()).unwrap();
    registry.register_prepared_copies("fixture",&endpoints,manifest,16).unwrap();
    let mut engine=registry.build_controller().unwrap();
    assert_eq!(engine.prepared_status("fixture").unwrap().mode,CopyMode::Dual);
    assert_eq!(reads.load(Ordering::Relaxed),1);
    // Drop the local file length before an uncached read; the remote peer
    // must supply the original bytes regardless of worker assignment.
    fs::write(&file,[]).unwrap();
    assert_eq!(engine.read_prepared("fixture",0,bytes.len(),false).unwrap(),bytes);
    assert!(reads.load(Ordering::Relaxed)>1);
    drop(engine);peer.join().unwrap();fs::remove_dir_all(dir).unwrap();
}

#[test]
fn bnp2_rejects_non_lan_and_bad_path(){
    let address=SocketAddrV4::new(Ipv4Addr::LOCALHOST,18773);
    for path in ["","../a","a//b","a\\b","/a"]{
        assert!(Bnp2Location::new(address,path.into()).is_err());
    }
    assert!(Bnp2Location::new(SocketAddrV4::new(Ipv4Addr::new(8,8,8,8),18773),"a".into()).is_err());
}

#[test]
fn explicit_mirror_advice_preserves_ordinary_reads(){
    use monkey_engine_core::{bananapipe::Bnp2File,storage::ReadSource};
    let listener=TcpListener::bind((Ipv4Addr::LOCALHOST,0)).unwrap();
    let std::net::SocketAddr::V4(address)=listener.local_addr().unwrap()else{panic!("IPv4 expected")};
    let peer=std::thread::spawn(move||{
        let(mut socket,_)=listener.accept().unwrap();
        socket.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        for expected in [2u32,3,5]{
            let mut h=[0;28];socket.read_exact(&mut h).unwrap();
            assert_eq!(u32::from_be_bytes(h[4..8].try_into().unwrap()),expected);
            let mut path=vec![0;u32::from_be_bytes(h[20..24].try_into().unwrap())as usize];
            socket.read_exact(&mut path).unwrap();assert_eq!(path,b"data");
            let payload:&[u8]=if expected==2{b""}else{b"abcd"};
            let mut r=[0;24];r[..4].copy_from_slice(b"BNP2");r[8..12].copy_from_slice(&h[8..12]);
            let size=4u64|if expected==5{1u64<<63}else{0};
            r[12..20].copy_from_slice(&size.to_be_bytes());
            r[20..24].copy_from_slice(&(payload.len()as u32).to_be_bytes());
            socket.write_all(&r).unwrap();socket.write_all(payload).unwrap();
        }
    });
    let mut f=Bnp2File::open(&Bnp2Location::new(address,"data".into()).unwrap()).unwrap();
    let mut bytes=[0;4];f.read_exact_at(0,&mut bytes).unwrap();assert_eq!(&bytes,b"abcd");
    assert!(f.read_with_advice(0,&mut bytes).unwrap());assert_eq!(&bytes,b"abcd");
    assert!(f.read_with_advice(2,&mut bytes).is_err());
    peer.join().unwrap();
}

#[test]
fn package_header_inspection_uses_existing_network_adapter(){
    use monkey_engine_core::{bananapipe::Bnp2File,package_metadata::{self,Container}};
    let mut bytes=vec![0u8;0x164+1024];
    bytes[..4].copy_from_slice(b"\x7fFIH");
    bytes[0x58..0x60].copy_from_slice(&0x100u64.to_le_bytes());
    bytes[0x100..0x104].copy_from_slice(b"\x7fCNT");
    let content=b"EP0000-PPSA12345_00-TEST000000000000";
    bytes[0x140..0x140+content.len()].copy_from_slice(content);
    let listener=TcpListener::bind((Ipv4Addr::LOCALHOST,0)).unwrap();
    let std::net::SocketAddr::V4(address)=listener.local_addr().unwrap()else{panic!("IPv4 expected")};
    let peer=std::thread::spawn(move||{
        let(mut socket,_)=listener.accept().unwrap();
        socket.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        for (op,offset,n) in [(2u32,0usize,0usize),(2,0,0),(3,0,4),(3,0x58,8),(3,0x100,0x64),(2,0,0)]{
            let mut h=[0;28];socket.read_exact(&mut h).unwrap();
            assert_eq!(&h[..4],b"BNP2");
            assert_eq!(u32::from_be_bytes(h[4..8].try_into().unwrap()),op);
            assert_eq!(u64::from_be_bytes(h[12..20].try_into().unwrap()),offset as u64);
            assert_eq!(u32::from_be_bytes(h[24..28].try_into().unwrap()),n as u32);
            let mut path=vec![0;u32::from_be_bytes(h[20..24].try_into().unwrap())as usize];
            socket.read_exact(&mut path).unwrap();assert_eq!(path,b"data/sample.pkg");
            let payload=&bytes[offset..offset+n];
            let mut res=[0;24];res[..4].copy_from_slice(b"BNP2");
            res[8..12].copy_from_slice(&h[8..12]);
            res[12..20].copy_from_slice(&(bytes.len()as u64).to_be_bytes());
            res[20..24].copy_from_slice(&(payload.len()as u32).to_be_bytes());
            socket.write_all(&res).unwrap();socket.write_all(payload).unwrap();
        }
    });
    let mut source=Bnp2File::open(&Bnp2Location::new(address,"data/sample.pkg".into()).unwrap()).unwrap();
    let metadata=package_metadata::inspect_source(&mut source).unwrap();
    assert_eq!(metadata.container,Container::Ps5Full);
    assert_eq!(metadata.title_id.as_deref(),Some("PPSA12345"));
    assert_eq!(metadata.bytes,0x164+1024);
    drop(source);peer.join().unwrap();
}

#[test]
fn legacy_servers_do_not_enable_advised_reads(){
    use monkey_engine_core::application_network::ServerLearning;
    for raw in [r#"{}"#,r#"{"mirror_read_v1":true}"#,r#"{"learning":{"mode":"learn"},"mirror_read_v1":true,"mirror_active":true}"#,"bad"]{
        assert_eq!(ServerLearning::from_stats(raw.as_bytes()),ServerLearning::default());
    }
    let old=ServerLearning::from_stats(br#"{"learning":{"mode":"active"}}"#);
    assert!(old.active&&!old.mirror);
    let current=ServerLearning::from_stats(br#"{"learning":{"mode":"active"},"mirror_read_v1":true,"mirror_active":true}"#);
    assert!(current.active&&current.mirror);
}

/// Optional integration with the actual Go server, using only a synthetic loopback fixture.
#[test]
fn go_server_advice_roundtrip(){
    use monkey_engine_core::{application_network::ServerLearning,bananapipe::{server_stats,Bnp2File,Bnp2Options},storage::ReadSource};
    let Ok(port)=std::env::var("MONKEY_GO_FIXTURE_PORT")else{return;};
    let address=SocketAddrV4::new(Ipv4Addr::LOCALHOST,port.parse().unwrap());
    let stats=server_stats(address,Bnp2Options::default()).unwrap();
    let policy=ServerLearning::from_stats(&stats);
    assert!(policy.active&&policy.mirror&&policy.plan);
    let mut f=Bnp2File::open(&Bnp2Location::new(address,"Fixture/data.pak".into()).unwrap()).unwrap();
    let mut bytes=[0;4];
    f.read_exact_at(64,&mut bytes).unwrap();
    assert_eq!(&bytes,b"abcd");
    assert!(!f.read_with_advice(64,&mut bytes).unwrap());
    assert!(f.read_with_advice(64,&mut bytes).unwrap());
    assert_eq!(&bytes,b"abcd");
    for i in 0..50{
        let plan=monkey_engine_core::bananapipe::mirror_plan(address,"Fixture/ampr_zstd.index").unwrap();
        if plan==[("data.pak".to_owned(),64,4)]{break;}
        assert!(i<49,"missing learned range: {plan:?}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    f.read_exact_at(64,&mut bytes).unwrap();
    assert_eq!(&bytes,b"abcd");
}

/// Optional real-server check. Both fixtures contain an archive and a sibling
/// standalone package. Only the server advertising operation 7 may list it.
#[test]
fn legacy_and_v5_package_catalogues(){
    use monkey_engine_core::application_network::{NetworkConfig,NetworkCatalogue};
    for (name,available) in [("MONKEY_V1_PORT",false),("MONKEY_V5_PORT",true)]{
        let Ok(port)=std::env::var(name) else{continue};
        let mut cat=NetworkCatalogue::default();
        cat.configure(NetworkConfig{enabled:true,host:"127.0.0.1".into(),port:port.parse().unwrap(),..Default::default()}).unwrap();
        cat.scan().unwrap();
        let data=cat.browse_json().unwrap();
        assert_eq!(cat.count(),1);
        assert_eq!(data["games"][0]["ordinal"],0);
        assert_eq!(data["games"][0]["title_id"],"PPSA12345");
        assert_eq!(data["games"].as_array().unwrap().len(),if available{2}else{1});
        if available{
            let package=&data["games"][1];
            assert_eq!(package["format"],"Package");
            assert_eq!(package["title_id"],"PPSA54321");
            assert_eq!(package["metadata_only"],true);
            assert!(package.get("ordinal").is_none());
            cat.recheck_package(cat.generation(),package).unwrap();
            let mut changed=package.clone();
            changed["bytes"]=serde_json::json!(0);
            assert!(cat.recheck_package(cat.generation(),&changed).is_err());
            assert!(cat.recheck_package(cat.generation()+1,package).is_err());
        }else{assert_eq!(data["package_catalogue"],"unsupported");}
    }
}
