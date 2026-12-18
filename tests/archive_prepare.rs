// SPDX-License-Identifier: GPL-3.0-or-later
//! Synthetic archive -> block layout -> persistent map -> registry -> dual-copy read.
use monkey_engine_core::{disk_cache::key,engine_registry::{EngineRegistry,RuntimeInitConfig},
    offline_archive::PreparedArchive,prepared_file::FileManifest,settings::Settings,
    storage::CopyMode};
use std::{fs,path::{Path,PathBuf}};

#[path="support/zstd_fixture.rs"]
mod fixture;
use fixture::{BLOCK,put32,put64,fnv,zstd_fixture};
fn lz4_fixture(dir:&Path)->(PathBuf,Vec<u8>){
    let original=vec![42u8;8192];
    let logical=b"/app0/o.bin\0";let pack=b"vol.bin\0";
    let mut v=vec![0u8;12288];
    v[..8].copy_from_slice(b"AMPRDAT3");put32(&mut v,8,3);put32(&mut v,12,64);put32(&mut v,20,2);
    put64(&mut v,40,4096);put64(&mut v,48,8192);
    let crc=crc32fast::hash(&v[..64]);put32(&mut v,56,crc);
    v[4096..].copy_from_slice(&original);
    fs::write(dir.join("vol.bin"),&v).unwrap();

    let mut body=vec![0u8;48];
    put64(&mut body,0,fnv(&logical[..logical.len()-1]));put64(&mut body,8,8192);
    put32(&mut body,28,1);put32(&mut body,36,(logical.len()-1)as u32);put32(&mut body,40,1);body[44]=14;
    body.extend_from_slice(&4096u64.to_le_bytes());body.extend_from_slice(&(8191u32|(8<<22)).to_le_bytes());
    for n in [8192u64,12288]{body.extend_from_slice(&n.to_le_bytes());}
    for n in [logical.len()as u32,(pack.len()-1)as u32,2,4096]{body.extend_from_slice(&n.to_le_bytes());}
    body.extend_from_slice(logical);body.extend_from_slice(pack);
    let mut h=vec![0u8;128];
    h[..8].copy_from_slice(b"AMPRPAK4");
    for (at,n) in [(8,4),(12,128),(20,0x0102_0304),(56,1),(60,48),(64,12),(68,32)]{put32(&mut h,at,n);}
    for (at,n) in [(40,1),(48,1),(72,128),(80,176),(88,188),(96,220),(104,(logical.len()+pack.len())as u64)]{
        put64(&mut h,at,n);
    }
    put32(&mut h,112,crc32fast::hash(&body));
    let crc=crc32fast::hash(&h);put32(&mut h,116,crc);
    h.extend_from_slice(&body);
    let index=dir.join("manifest");
    fs::write(&index,h).unwrap();
    (index,original)
}
fn run(tag:&str,member:&str,fixture:fn(&Path)->(PathBuf,Vec<u8>)){
    let dir=std::env::temp_dir().join(format!("prep-{tag}-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&dir).unwrap();
    let (index,original)=fixture(&dir);
    let reference=dir.join("original");fs::write(&reference,&original).unwrap();
    let settings=Settings::default();

    let mut archive=PreparedArchive::open(&index).unwrap();
    assert!(archive.member_layout(member,0).is_err(),"record budget must apply");
    assert!(archive.member_layout("missing",16).is_err());
    let (volume,layout)=archive.member_layout(member,16).unwrap();
    let packed=fs::read(&volume).unwrap();
    let manifest=FileManifest::from_reference(&volume,&reference,key(&packed),&layout,settings,16).unwrap();
    let map=dir.join("map");
    let digest=manifest.create(&map,settings,16).unwrap();

    let copy=dir.join("copy");fs::copy(&volume,&copy).unwrap();
    let mut registry=EngineRegistry::initialize(RuntimeInitConfig::default()).unwrap();
    let loaded=FileManifest::load(&map,digest,settings,16).unwrap();
    registry.register_prepared_file("member",&[volume,copy],loaded,16).unwrap();
    let mut engine=registry.build_controller().unwrap();
    assert_eq!(engine.prepared_status("member").unwrap().mode,CopyMode::Dual);
    let all=engine.read_prepared("member",0,original.len(),false).unwrap();
    assert!(all==original,"prepared read differs");
    let at=original.len()-100;
    assert!(engine.read_prepared("member",at as u64,100,false).unwrap()==original[at..]);
    drop(engine);
    fs::remove_dir_all(dir).unwrap();
}
#[test]fn zstd_member_to_registry(){run("zstd","a/b.bin",zstd_fixture)}
#[test]fn lz4_member_to_registry(){run("lz4","o.bin",lz4_fixture)}

#[test]
fn native_catalogue_and_archive_replica_modes(){
    use monkey_engine_core::{controller::Controller,library_manager::Library,
        library_inventory::Limits,offline_archive::{ArchiveSession,Format},
        source_catalog::SourceCatalog,storage::CopyEndpoint};
    use std::collections::BTreeMap;
    let root=std::env::temp_dir().join(format!("archive-catalogue-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let zdir=root.join("zstd");let ldir=root.join("lz4");
    fs::create_dir(&zdir).unwrap();fs::create_dir(&ldir).unwrap();
    let (zindex,zbytes)=zstd_fixture(&zdir);
    let (lindex,lbytes)=lz4_fixture(&ldir);
    fs::write(root.join("standalone.zst"),b"ordinary file").unwrap();
    fs::write(root.join("candidate.pkg"),b"AMPRZPK1").unwrap();
    let library=Library::open(vec![root.clone()],Limits{max_depth:3,max_entries:64}).unwrap();
    let archives=library.packed_archives(8).unwrap();
    assert_eq!(archives.len(),2);
    assert!(archives.iter().any(|e|e.index==zindex&&e.format==Format::Zstd));
    assert!(archives.iter().any(|e|e.index==lindex&&e.format==Format::Lz4));
    assert!(library.packed_archives(1).is_err());
    for (index,original) in [(zindex,zbytes),(lindex,lbytes)]{
        let mut session=ArchiveSession::open(&index).unwrap();
        let summary=session.prepare_catalogue(64,64).unwrap();
        assert_eq!(summary.mapped_files,1);
        assert_eq!(session.page(0,16).unwrap().len(),1);
        let selected=session.select(0,64).unwrap();
        let volume=selected.layout.as_ref().unwrap().volumes[0].clone();
        let packed=fs::read(&volume.path).unwrap();
        let expected=BTreeMap::from([(volume.id,key(&packed))]);
        let a=volume.path.with_extension("copy-a");
        let b=volume.path.with_extension("copy-b");
        fs::write(&a,&packed).unwrap();fs::write(&b,&packed).unwrap();
        let copies=[CopyEndpoint::Local(a.clone()),CopyEndpoint::Local(b.clone())];
        let settings=Settings::default();
        for (n,mode) in [(0,CopyMode::Single),(1,CopyMode::Dual),(2,CopyMode::MultiSource)]{
            session.select(0,64).unwrap();
            let extra=BTreeMap::from([(volume.id,copies[..n].to_vec())]);
            assert_eq!(session.initialize_selected(&expected,&extra,settings,64).unwrap(),mode);
            assert_eq!(session.prepared_mode(),Some(mode));
            // New controller for each mode: neither a previous mode's RAM
            // contents nor another archive can satisfy the first read.
            let mut controller=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
            controller.enable_ram_tiers(2*1024*1024,2*1024*1024).unwrap();
            controller.enable_learning(64,1000).unwrap();
            assert!(session.read_selected(&mut controller,0,original.len(),false).unwrap()==original);
            assert!(controller.stats().source_reads>0);
            assert!(controller.learning_report().unwrap().reads>0);
            let before=controller.stats().decoded_ram_hits;
            assert!(session.read_selected(&mut controller,0,original.len(),false).unwrap()==original);
            assert!(controller.stats().decoded_ram_hits>before);
            let start=original.len()-100;
            assert!(session.read_selected(&mut controller,start as u64,100,true).unwrap()==original[start..]);
            assert_eq!(session.prepared_mode(),Some(mode));
        }
        // Same immutable title: preserve verified copy handles and observations
        // when changing the selected member through the retained-session API.
        let before=session.selected_copy_statistics();
        session.select_retaining_sources(0,64).unwrap();
        let extra=BTreeMap::from([(volume.id,copies.to_vec())]);
        assert_eq!(session.initialize_selected_reusing(&expected,&extra,settings,64).unwrap(),CopyMode::MultiSource);
        assert_eq!(session.selected_copy_statistics().iter().map(|r|r.4.completed_ranges).sum::<u64>(),
            before.iter().map(|r|r.4.completed_ranges).sum::<u64>());
        // Force actual source loss, not a read satisfied by the RAM cache.
        let paths=[volume.path.clone(),a,b];
        for p in &paths{fs::write(p,b"").unwrap();}
        let mut controller=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
        assert!(session.read_selected(&mut controller,0,original.len(),false).is_err());
        assert_eq!(session.prepared_mode(),Some(CopyMode::Unavailable));
        for p in &paths{fs::write(p,&packed).unwrap();}
        let mut recovered=Vec::new();
        let mut last=CopyMode::Unavailable;
        for _ in 0..16{
            session.refresh_selected().unwrap();
            let mode=session.prepared_mode().unwrap();
            if mode!=last{recovered.push(mode);last=mode;}
            if mode==CopyMode::MultiSource{break;}
        }
        assert_eq!(recovered,vec![CopyMode::Single,CopyMode::Dual,CopyMode::MultiSource]);
        assert!(session.read_selected(&mut controller,0,original.len(),false).unwrap()==original);
        let previous=session.prepared_member_identity();
        let statistics=session.selected_copy_statistics();
        assert!(session.select(99,64).is_err());
        assert_eq!(session.prepared_mode(),Some(CopyMode::MultiSource));
        assert_eq!(session.prepared_member_identity(),previous);
        assert_eq!(session.selected_copy_statistics(),statistics);
        // Verify retained source handles with a cold controller, not cached bytes.
        let mut fresh=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
        assert_eq!(session.read_selected(&mut fresh,0,original.len(),false).unwrap(),original);
        assert!(fresh.stats().source_reads>0);
        assert_eq!(fs::read(&volume.path).unwrap(),packed);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn fixed_storage_title_index_reuse(){
    use monkey_engine_core::offline_archive::ArchiveSession;
    let root=std::env::temp_dir().join(format!("persistent-index-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let maps=root.join("maps");fs::create_dir(&maps).unwrap();
    type ArchiveFixture=fn(&Path)->(PathBuf,Vec<u8>);
    let fixtures:[ArchiveFixture;2]=[zstd_fixture,lz4_fixture];
    for (i,fixture) in fixtures.into_iter().enumerate(){
        let a=root.join(format!("source-{i}"));let b=root.join(format!("copy-{i}"));
        fs::create_dir(&a).unwrap();fs::create_dir(&b).unwrap();
        let (index,_)=fixture(&a);
        let mut reference=ArchiveSession::open(&index).unwrap();
        let summary=reference.prepare_catalogue(64,64).unwrap();
        let selection=reference.select(0,64).unwrap().clone();
        let mut disk=ArchiveSession::open(&index).unwrap();
        assert_eq!(disk.prepare_disk_catalogue(&maps,64,64).unwrap(),summary);
        let info=disk.disk_index().unwrap().clone();
        assert!(!info.reused);
        assert_eq!(fs::read(&info.path).unwrap(),fs::read(&index).unwrap());
        assert_eq!(disk.select(0,64).unwrap(),&selection);
        let layout=disk.title_layout(&index).unwrap();
        for entry in fs::read_dir(&a).unwrap(){
            let entry=entry.unwrap();fs::copy(entry.path(),b.join(entry.file_name())).unwrap();
        }
        assert!(layout.compare_local(&b).unwrap());
        let index_copy=b.join(index.file_name().unwrap());
        let mut reopened=ArchiveSession::open(&index_copy).unwrap();
        assert_eq!(reopened.prepare_disk_catalogue(&maps,64,64).unwrap(),summary);
        assert!(reopened.disk_index().unwrap().reused);
        assert_eq!(reopened.disk_index().unwrap().path,info.path);
        let volume=&selection.layout.as_ref().unwrap().volumes[0];
        let copy=b.join(volume.path.file_name().unwrap());
        let mut bytes=fs::read(&copy).unwrap();bytes[0]^=1;fs::write(&copy,bytes).unwrap();
        assert!(!layout.compare_local(&b).unwrap());
        drop(reopened);drop(disk);
        // A corrupt saved index must not be silently accepted or overwritten.
        let mut bytes=fs::read(&info.path).unwrap();bytes[0]^=1;fs::write(&info.path,&bytes).unwrap();
        let mut rejected=ArchiveSession::open(&index).unwrap();
        assert!(rejected.prepare_disk_catalogue(&maps,64,64).is_err());
        assert_eq!(fs::read(&info.path).unwrap(),bytes);
        assert!(rejected.disk_index().is_none());
    }
    assert_eq!(fs::read_dir(&maps).unwrap().count(),2);
    fs::remove_dir_all(root).unwrap();
}


#[test]
fn title_session_retains_dormant_volumes_and_reports_complete_coverage(){
    use monkey_engine_core::{controller::Controller,offline_archive::ArchiveSession,
        source_catalog::SourceCatalog,storage::CopyEndpoint};
    use std::collections::BTreeMap;
    let root=std::env::temp_dir().join(format!("title-session-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let map=root.join("map");fs::create_dir(&map).unwrap();
    let id=[9u8;16];let mut names=[b"a.bin",b"b.bin"];names.sort_by_key(|name|fnv(*name));
    let mut body=Vec::new();let mut strings=Vec::new();let mut chunks=Vec::new();
    let mut sizes=Vec::new();let mut expected=BTreeMap::new();let mut extra=BTreeMap::new();
    let mut volumes=Vec::new();
    for (i,name) in names.into_iter().enumerate(){
        let payload=vec![42+i as u8;4096];let mut data=vec![0u8;64];
        data[..8].copy_from_slice(b"AMPRZDT1");
        put32(&mut data,8,1);put32(&mut data,12,64);put32(&mut data,16,i as u32);put32(&mut data,20,2);
        data[24..40].copy_from_slice(&id);put64(&mut data,40,payload.len()as u64);
        let crc=crc32fast::hash(&data);put32(&mut data,60,crc);data.extend_from_slice(&payload);
        let primary=root.join(format!("ampr_zstd-{i:03}.pak"));let copy=root.join(format!("copy-{i}"));
        fs::write(&primary,&data).unwrap();fs::write(&copy,&data).unwrap();
        expected.insert(i as u32,key(&data));extra.insert(i as u32,vec![CopyEndpoint::Local(copy)]);
        sizes.push(data.len()as u64);volumes.push((primary,data));
        let mut row=[0;32];put64(&mut row,0,fnv(name));put64(&mut row,8,payload.len()as u64);
        put32(&mut row,16,i as u32);put32(&mut row,20,strings.len()as u32);
        row[24..26].copy_from_slice(&(name.len()as u16).to_le_bytes());
        body.extend_from_slice(&row);strings.extend_from_slice(name);
        chunks.push(64u64|((i as u64)<<32)|((payload.len()as u64-1)<<44));
    }
    for n in chunks.into_iter().chain(sizes){body.extend_from_slice(&n.to_le_bytes());}
    body.extend_from_slice(&strings);
    let mut h=vec![0u8;128];h[..8].copy_from_slice(b"AMPRZPK1");
    put32(&mut h,8,1);put32(&mut h,12,128);h[16]=18;h[17]=3;put32(&mut h,20,2);
    h[24..40].copy_from_slice(&id);
    for (at,n) in [(40,2),(48,2),(56,128),(64,192),(72,208),(80,224),(88,strings.len()),(96,8192)]{
        put64(&mut h,at,n as u64);
    }
    let crc=crc32fast::hash(&h);put32(&mut h,112,crc32fast::hash(&body));put32(&mut h,116,crc);
    h.extend_from_slice(&body);let index=root.join("ampr_zstd.index");fs::write(&index,h).unwrap();
    let mut session=ArchiveSession::open(&index).unwrap();
    session.prepare_disk_catalogue(&map,64,64).unwrap();
    let settings=Settings::default();let mut c=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
    for (step,i) in [0u64,1,0].into_iter().enumerate(){
        session.select_retaining_sources(i,64).unwrap();
        assert_eq!(session.initialize_selected_reusing(&expected,&extra,settings,64).unwrap(),CopyMode::Dual);
        assert_eq!(session.read_selected(&mut c,0,4096,false).unwrap(),vec![42+i as u8;4096]);
        let s=session.title_source_status().unwrap();
        assert_eq!(s.referenced,2);
        if step==0{assert_eq!((s.verified,s.mode),(1,None));}else{assert_eq!(s.mode,Some(CopyMode::Dual));}
        assert_eq!(s.available,s.verified);
    }
    assert_eq!(session.title_source_status().unwrap().mode,Some(CopyMode::Dual));
    let before=session.selected_copy_statistics();
    session.select_retaining_sources(0,64).unwrap();
    assert_eq!(session.prepared_mode(),Some(CopyMode::Dual));
    assert_eq!(session.selected_copy_statistics(),before);
    // One catalogue and one controller serve interleaved ordinary files.
    {
        use monkey_engine_core::offline_archive::{MemberRead,MemberBatchConfig};
        let config=MemberBatchConfig{expected:&expected,replicas:&extra,settings,
            record_budget:64,pressure:false};
        let first=MemberRead{ordinal:0,offset:16,length:32};
        let second=MemberRead{ordinal:1,offset:24,length:64};
        let before=c.stats().source_reads;
        let old=session.prepared_member_identity();
        let invalid=MemberRead{ordinal:1,offset:4095,length:2};
        assert!(session.read_member_batch(&mut c,&[first,invalid],&config).is_err());
        assert_eq!(session.prepared_member_identity(),old);
        assert_eq!(c.stats().source_reads,before);
        assert!(session.select_retaining_sources(u64::MAX,64).is_err());
        assert!(session.select(0,0).is_err());
        assert_eq!(session.prepared_member_identity(),old);
        assert_eq!(session.title_source_status().unwrap().mode,Some(CopyMode::Dual));
        let missing=BTreeMap::new();
        let incomplete=MemberBatchConfig{expected:&missing,..config};
        assert!(session.read_member_batch(&mut c,&[first,second],&incomplete).is_err());
        assert_eq!(session.prepared_member_identity(),old);
        assert_eq!(c.stats().source_reads,before);
        let output=session.read_member_batch(&mut c,&[first,second,first],&config).unwrap();
        assert_eq!(output,vec![vec![42;32],vec![43;64],vec![42;32]]);
        assert_eq!(session.title_source_status().unwrap().mode,Some(CopyMode::Dual));
    }
    // Losing the active volume must not erase the other volume's verified
    // state, and subsequent idle recovery must reach the dormant volume.
    let (primary,data)=&volumes[0];
    let replica=root.join("copy-0");
    fs::write(primary,b"").unwrap();fs::write(&replica,b"").unwrap();
    let mut uncached=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
    assert!(session.read_selected(&mut uncached,0,4096,false).is_err());
    assert_eq!(session.title_source_status().unwrap().mode,Some(CopyMode::Unavailable));
    session.select_retaining_sources(1,64).unwrap();
    assert_eq!(session.initialize_selected_reusing(&expected,&extra,settings,64).unwrap(),CopyMode::Dual);
    assert_eq!(session.title_source_status().unwrap().available,1);
    fs::write(primary,data).unwrap();fs::write(&replica,data).unwrap();
    for _ in 0..32{
        session.refresh_title_sources().unwrap();
        if session.title_source_status().unwrap().mode==Some(CopyMode::Dual){break;}
    }
    assert_eq!(session.title_source_status().unwrap().mode,Some(CopyMode::Dual));
    assert_eq!(session.prepared_mode(),Some(CopyMode::Dual));
    session.select_retaining_sources(0,64).unwrap();
    assert_eq!(session.initialize_selected_reusing(&expected,&extra,settings,64).unwrap(),CopyMode::Dual);
    assert_eq!(session.read_selected(&mut uncached,0,4096,false).unwrap(),vec![42;4096]);
    for (p,data) in volumes{assert_eq!(fs::read(p).unwrap(),data);}
    drop(session);fs::remove_dir_all(root).unwrap();
}


#[test]
fn lan_primary_zstd_and_lz4_use_verified_controller_without_local_payloads(){
    use monkey_engine_core::{controller::Controller,offline_archive::ArchiveSession,source_catalog::SourceCatalog,
        storage::CopyEndpoint};
    use std::{collections::BTreeMap,io::{Read,Write},net::{Ipv4Addr,SocketAddr,TcpListener},
        sync::{Arc,atomic::{AtomicBool,Ordering}},time::Duration};
    let root=std::env::temp_dir().join(format!("remote-archive-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let maps=root.join("maps");fs::create_dir(&maps).unwrap();
    let zdir=root.join("z");let ldir=root.join("l");
    fs::create_dir(&zdir).unwrap();fs::create_dir(&ldir).unwrap();
    let (zindex,zbytes)=zstd_fixture(&zdir);
    let (lindex,lbytes)=lz4_fixture(&ldir);
    let mut files=BTreeMap::new();
    // An ordinary LZ4 catalogue containing a nonempty loose member only.
    let name=b"/app0/loose.bin\0";
    let payload=b"ordinary uncompressed network data";
    let mut body=vec![0u8;48];put64(&mut body,0,fnv(&name[..name.len()-1]));
    put64(&mut body,8,payload.len()as u64);put32(&mut body,36,(name.len()-1)as u32);
    body.extend_from_slice(name);
    let mut header=vec![0u8;128];header[..8].copy_from_slice(b"AMPRPAK4");
    for (at,n) in [(8,4),(12,128),(20,0x0102_0304),(60,48),(64,12),(68,32)]{put32(&mut header,at,n);}
    put64(&mut header,40,1);put64(&mut header,72,128);
    for at in [80,88,96]{put64(&mut header,at,176);}
    put64(&mut header,104,name.len()as u64);
    put32(&mut header,112,crc32fast::hash(&body));let crc=crc32fast::hash(&header);
    put32(&mut header,116,crc);header.extend_from_slice(&body);
    files.insert("U/manifest".to_owned(),header);
    files.insert("U/loose.bin".to_owned(),payload.to_vec());
    for (name,dir) in [("Z",&zdir),("L",&ldir)]{
        for entry in fs::read_dir(dir).unwrap(){
            let entry=entry.unwrap();
            files.insert(format!("{name}/{}",entry.file_name().to_str().unwrap()),fs::read(entry.path()).unwrap());
        }
    }
    let files=Arc::new(files);
    let listener=TcpListener::bind((Ipv4Addr::LOCALHOST,0)).unwrap();
    let SocketAddr::V4(address)=listener.local_addr().unwrap()else{unreachable!()};
    listener.set_nonblocking(true).unwrap();
    let stop=Arc::new(AtomicBool::new(false));
    let stopping=stop.clone();
    let peer=std::thread::spawn(move||{
        let mut clients=Vec::new();
        while !stopping.load(Ordering::Relaxed){
            match listener.accept(){
                Ok((mut stream,_))=>{
                    let files=files.clone();
                    clients.push(std::thread::spawn(move||{
                        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                        loop{
                            let mut h=[0;28];if stream.read_exact(&mut h).is_err(){break;}
                            assert_eq!(&h[..4],b"BNP2");
                            let op=u32::from_be_bytes(h[4..8].try_into().unwrap());
                            let offset=u64::from_be_bytes(h[12..20].try_into().unwrap())as usize;
                            let n=u32::from_be_bytes(h[24..28].try_into().unwrap())as usize;
                            let mut path=vec![0;u32::from_be_bytes(h[20..24].try_into().unwrap())as usize];
                            stream.read_exact(&mut path).unwrap();
                            let bytes=&files[std::str::from_utf8(&path).unwrap()];
                            assert!(op==2||op==3);
                            let data=if op==3{&bytes[offset..offset+n]}else{&[]};
                            let mut response=[0;24];response[..4].copy_from_slice(b"BNP2");
                            response[8..12].copy_from_slice(&h[8..12]);
                            response[12..20].copy_from_slice(&(bytes.len()as u64).to_be_bytes());
                            response[20..24].copy_from_slice(&(data.len()as u32).to_be_bytes());
                            if stream.write_all(&response).and_then(|_|stream.write_all(data)).is_err(){break;}
                        }
                    }));
                }
                Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>std::thread::sleep(Duration::from_millis(1)),
                Err(e)=>panic!("{e}"),
            }
        }
        for client in clients{client.join().unwrap();}
    });
    let settings=Settings::default();
    for (path,index,original) in [("Z/ampr_zstd.index",zindex,zbytes),("L/manifest",lindex,lbytes)]{
        let mut session=ArchiveSession::open_network(address,path,&maps).unwrap();
        assert_eq!(session.prepare_disk_catalogue(&maps,64,64).unwrap().mapped_files,1);
        let reference=session.title_layout(&index).unwrap();
        assert!(reference.compare_local(index.parent().unwrap()).unwrap());
        let volume=session.select(0,64).unwrap().layout.as_ref().unwrap().volumes[0].clone();
        assert!(!volume.path.exists(),"no local payload placeholder");
        assert_eq!(session.initialize_selected_local_reusing(settings,64).unwrap(),CopyMode::Single);
        assert!(session.selected_copy_statistics().iter().all(|r|r.3));
        let mut controller=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
        assert_eq!(session.read_selected(&mut controller,0,original.len(),false).unwrap(),original);
        let local=index.parent().unwrap().join(volume.path.file_name().unwrap());
        assert!(session.queue_selected_replica(volume.id,CopyEndpoint::Local(local)).unwrap());
        for _ in 0..16{
            if session.prepared_mode()==Some(CopyMode::Dual){break;}
            session.refresh_title_sources();
        }
        assert_eq!(session.prepared_mode(),Some(CopyMode::Dual));
        assert_eq!(session.read_selected(&mut controller,0,original.len(),false).unwrap(),original);
        drop(session);
        assert!(!volume.path.exists());
        let reopened=ArchiveSession::open_network(address,path,&maps).unwrap();
        assert!(reopened.network_index().unwrap().reused);
    }
    let mut loose=ArchiveSession::open_network(address,"U/manifest",&maps).unwrap();
    assert_eq!(loose.prepare_disk_catalogue(&maps,64,64).unwrap().loose_files,1);
    assert!(!loose.select(0,64).unwrap().entry.packed);
    let mut controller=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
    assert!(loose.read_selected(&mut controller,0,1,false).is_err());
    loose.initialize_selected_loose().unwrap();
    assert!(loose.loose_prepared());
    assert_eq!(loose.read_selected(&mut controller,0,payload.len(),false).unwrap(),payload);
    assert_eq!(controller.stats().completed_batches,0);
    assert!(loose.read_selected(&mut controller,payload.len()as u64,1,false).is_err());
    assert!(!maps.join("loose.bin").exists());
    drop(loose);
    assert_eq!(fs::read_dir(&maps).unwrap().count(),3);
    stop.store(true,Ordering::Relaxed);peer.join().unwrap();
    fs::remove_dir_all(root).unwrap();
}


#[test]
fn verified_primary_replacement_preserves_old_session_on_changed_payload(){
    use monkey_engine_core::{controller::Controller,offline_archive::ArchiveSession,source_catalog::SourceCatalog};
    let root=std::env::temp_dir().join(format!("verified-switch-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let a=root.join("a");let b=root.join("b");fs::create_dir(&a).unwrap();fs::create_dir(&b).unwrap();
    let (index,original)=zstd_fixture(&a);
    for entry in fs::read_dir(&a).unwrap(){
        let entry=entry.unwrap();fs::copy(entry.path(),b.join(entry.file_name())).unwrap();
    }
    let settings=Settings::default();
    let mut old=ArchiveSession::open(&index).unwrap();old.prepare_catalogue(64,64).unwrap();
    old.select(0,64).unwrap();old.initialize_selected_local_reusing(settings,64).unwrap();
    let mut c=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
    assert_eq!(old.read_selected(&mut c,0,original.len(),false).unwrap(),original);
    let volume=b.join("ampr_zstd-000.pak");let bytes=fs::read(&volume).unwrap();
    let mut damaged=bytes.clone();damaged[64]^=1;fs::write(&volume,damaged).unwrap();
    let prepare=||{
        let mut next=ArchiveSession::open(&b.join("ampr_zstd.index")).unwrap();
        next.prepare_catalogue(64,64).unwrap();next
    };
    assert!(old.verified_replacement(prepare(),settings,64,true).is_err());
    c.clear_ram();
    assert_eq!(old.read_selected(&mut c,0,original.len(),false).unwrap(),original);
    fs::write(&volume,&bytes).unwrap();
    let mut next=old.verified_replacement(prepare(),settings,64,true).unwrap();
    assert_eq!(next.title_identity(),old.title_identity());
    assert_eq!(next.prepared_mode(),Some(CopyMode::Single));
    drop(old);c.clear_ram();
    assert_eq!(next.read_selected(&mut c,0,original.len(),false).unwrap(),original);
    for _ in 0..16{
        if next.prepared_mode()==Some(CopyMode::Dual){break;}
        next.refresh_title_sources();
    }
    assert_eq!(next.prepared_mode(),Some(CopyMode::Dual));
    assert_eq!(fs::read(volume).unwrap(),bytes);
    drop(next);fs::remove_dir_all(root).unwrap();
}

#[test]
fn shared_application_read_uses_existing_controller_and_rejects_stale_requests(){
    use monkey_engine_core::{application_data,application_runtime::ApplicationRuntime,
        controller::Controller,home_lifecycle::UnavailableService,offline_archive::ArchiveSession,
        source_catalog::SourceCatalog};
    let root=std::env::temp_dir().join(format!("application-data-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let zdir=root.join("zstd");let ldir=root.join("lz4");
    fs::create_dir(&zdir).unwrap();fs::create_dir(&ldir).unwrap();
    let settings=Settings::default();
    let mut c=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
    c.enable_ram_tiers(2*1024*1024,2*1024*1024).unwrap();
    let mut runtime=ApplicationRuntime::new(UnavailableService);
    let mut previous=None;
    for (index,original) in [zstd_fixture(&zdir),lz4_fixture(&ldir)]{
        let mut session=ArchiveSession::open(&index).unwrap();
        session.prepare_catalogue(64,64).unwrap();
        session.select(0,64).unwrap();
        session.initialize_selected_local_baseline(settings,64).unwrap();
        runtime.publish_preview(session).unwrap();
        let selection=application_data::selection(&runtime).unwrap();
        let before=c.stats().source_reads;
        if let Some(old)=previous{
            assert!(application_data::read(&mut runtime,&mut c,old,0,1,false).is_err());
        }
        assert!(application_data::read(&mut runtime,&mut c,selection,u64::MAX,1,false).is_err());
        assert!(application_data::read(&mut runtime,&mut c,selection,0,0,false).is_err());
        assert!(application_data::read(&mut runtime,&mut c,selection,selection.length,1,false).is_err());
        assert_eq!(before,c.stats().source_reads);
        let first=application_data::read(&mut runtime,&mut c,selection,0,original.len(),false).unwrap();
        assert_eq!(first.bytes,original);
        assert!(first.source_reads>0);
        let again=application_data::read(&mut runtime,&mut c,selection,0,original.len(),false).unwrap();
        assert_eq!(again.bytes,original);
        assert!(again.decoded_ram_hits>0);
        previous=Some(selection);
    }
    runtime.release_preview().unwrap();
    assert!(application_data::read(&mut runtime,&mut c,previous.unwrap(),0,1,false).is_err());
    drop(runtime);
    drop(c);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn application_port_completes_and_cancels_bounded_requests(){
    use monkey_engine_core::{application_port::{ReadPort,Request,Status,MAX_PENDING},
        application_runtime::ApplicationRuntime,controller::Controller,
        home_lifecycle::UnavailableService,offline_archive::ArchiveSession,source_catalog::SourceCatalog};
    let root=std::env::temp_dir().join(format!("application-port-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let (index,original)=zstd_fixture(&root);
    let settings=Settings::default();
    let mut c=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
    c.enable_ram_tiers(2*1024*1024,2*1024*1024).unwrap();
    let mut runtime=ApplicationRuntime::new(UnavailableService);
    assert!(ReadPort::open(&mut runtime,&mut c).is_err());
    let mut session=ArchiveSession::open(&index).unwrap();
    session.prepare_catalogue(64,64).unwrap();
    session.select(0,64).unwrap();
    session.initialize_selected_local_baseline(settings,64).unwrap();
    runtime.publish_preview(session).unwrap();
    let start=c.stats().source_reads;
    {
        let mut port=ReadPort::open(&mut runtime,&mut c).unwrap();
        assert_eq!(port.submit(Request{offset:u64::MAX,length:1}),Err(Status::InvalidRange));
        assert_eq!(port.submit(Request{offset:0,length:0}),Err(Status::InvalidRange));
        let req=Request{offset:0,length:32};
        let first=port.submit(req).unwrap();
        let second=port.submit(req).unwrap();
        let cancelled=port.cancel(second).unwrap();
        assert_eq!(cancelled.status,Status::Cancelled);
        assert!(cancelled.delivery.is_none());
        assert!(port.cancel(second).is_none());
        let next=port.submit(req).unwrap();
        assert_ne!(second,next);
        let done=port.service_next(false).unwrap();
        assert_eq!(done.ticket,first);
        assert_eq!(done.status,Status::Ok);
        assert_eq!(done.delivery.unwrap().bytes,original[..32]);
        let done=port.service_next(false).unwrap();
        assert_eq!(done.ticket,next);
        assert_eq!(done.status,Status::Ok);
        assert!(done.delivery.unwrap().decoded_ram_hits>0);
        assert!(port.service_next(false).is_none());
        for _ in 0..MAX_PENDING{port.submit(req).unwrap();}
        assert_eq!(port.pending(),MAX_PENDING);
        assert_eq!(port.submit(req),Err(Status::Busy));
        // Scope end cancels remaining metadata without running I/O.
    }
    assert!(c.stats().source_reads>start);
    let before=c.stats().source_reads;
    {
        let mut port=ReadPort::open(&mut runtime,&mut c).unwrap();
        port.submit(Request{offset:0,length:32}).unwrap();
    }
    assert_eq!(c.stats().source_reads,before);
    runtime.release_preview().unwrap();
    assert!(ReadPort::open(&mut runtime,&mut c).is_err());
    drop(runtime);
    drop(c);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn application_abi_validates_records_and_caller_buffer(){
    use monkey_engine_core::{application_abi::{self,RequestRecord,VERSION},
        application_port::{ReadPort,Request,Status},
        application_runtime::ApplicationRuntime,controller::Controller,
        home_lifecycle::UnavailableService,offline_archive::ArchiveSession,source_catalog::SourceCatalog};
    let root=std::env::temp_dir().join(format!("application-abi-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let (index,original)=zstd_fixture(&root);
    let settings=Settings::default();
    let mut c=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
    let mut runtime=ApplicationRuntime::new(UnavailableService);
    let mut session=ArchiveSession::open(&index).unwrap();
    session.prepare_catalogue(64,64).unwrap();
    session.select(0,64).unwrap();
    session.initialize_selected_local_baseline(settings,64).unwrap();
    runtime.publish_preview(session).unwrap();
    let before=c.stats().source_reads;
    let mut output=[0x5au8;64];
    let request=RequestRecord{version:VERSION,length:32,offset:8};
    {
        let mut port=ReadPort::open(&mut runtime,&mut c).unwrap();
        let bad=application_abi::read(&mut port,RequestRecord{version:0,..request},&mut output,false);
        assert_eq!(bad.status,application_abi::INVALID_RECORD);
        let short=application_abi::read(&mut port,request,&mut output[..16],false);
        assert_eq!(short.status,application_abi::BUFFER_TOO_SMALL);
        let range=application_abi::read(&mut port,RequestRecord{offset:u64::MAX,..request},&mut output,false);
        assert_eq!(range.status,Status::InvalidRange as u32);
        let pending=port.submit(Request{offset:0,length:1}).unwrap();
        let busy=application_abi::read(&mut port,request,&mut output,false);
        assert_eq!(busy.status,Status::Busy as u32);
        assert_eq!(port.pending(),1);
        assert_eq!(port.cancel(pending).unwrap().status,Status::Cancelled);
        assert_eq!(output,[0x5a;64]);
    }
    assert_eq!(c.stats().source_reads,before);
    {
        let mut port=ReadPort::open(&mut runtime,&mut c).unwrap();
        let done=application_abi::read(&mut port,request,&mut output,false);
        assert_eq!(done.status,Status::Ok as u32);
        assert_eq!(done.bytes,32);
        assert_ne!(done.ticket,0);
        assert_eq!(&output[..32],&original[8..40]);
        assert_eq!(&output[32..],&[0x5a;32]);
        assert_eq!(port.pending(),0);
    }
    assert!(c.stats().source_reads>before);
    runtime.release_preview().unwrap();
    drop(c);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn shared_application_read_restores_native_veto_on_replaced_controller(){
    use monkey_engine_core::{application_data,application_runtime::ApplicationRuntime,
        controller::Controller,guard::NativeActivity,home_lifecycle::UnavailableService,
        offline_archive::ArchiveSession,platform_activity::Observation,source_catalog::SourceCatalog};
    let root=std::env::temp_dir().join(format!("application-guard-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let (index,original)=lz4_fixture(&root);
    let settings=Settings::default();
    let mut c=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
    let mut runtime=ApplicationRuntime::new(UnavailableService);
    let mut session=ArchiveSession::open(&index).unwrap();
    session.prepare_catalogue(64,64).unwrap();
    session.select(0,64).unwrap();
    session.initialize_selected_local_baseline(settings,64).unwrap();
    runtime.publish_preview(session).unwrap();
    let selected=application_data::selection(&runtime).unwrap();
    let sub=runtime.begin_native_observation(&mut c).unwrap();
    runtime.observe_native_activity(&mut c,Observation{subscription:sub,sequence:1,activity:NativeActivity::Running}).unwrap();
    assert!(c.maintenance_blocked());
    drop(c);
    let mut c=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
    assert!(!c.maintenance_blocked());
    let data=application_data::read(&mut runtime,&mut c,selected,0,32,false).unwrap();
    assert_eq!(data.bytes,original[..32]);
    assert!(c.maintenance_blocked());
    c.set_maintenance_paused(true);
    runtime.observe_native_activity(&mut c,Observation{subscription:sub,sequence:2,activity:NativeActivity::Idle}).unwrap();
    assert!(c.maintenance_blocked());
    c.set_maintenance_paused(false);
    assert!(!c.maintenance_blocked());
    runtime.release_preview().unwrap();
    drop(c);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn application_queue_abi_preserves_pending_reads_on_short_buffers(){
    use monkey_engine_core::{application_abi::{self,RequestRecord,VERSION},
        application_port::{ReadPort,Status,MAX_PENDING},
        application_runtime::ApplicationRuntime,controller::Controller,
        home_lifecycle::UnavailableService,offline_archive::ArchiveSession,source_catalog::SourceCatalog};
    let root=std::env::temp_dir().join(format!("application-queue-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let (index,original)=zstd_fixture(&root);
    let settings=Settings::default();
    let mut c=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
    let mut runtime=ApplicationRuntime::new(UnavailableService);
    let mut session=ArchiveSession::open(&index).unwrap();
    session.prepare_catalogue(64,64).unwrap();
    session.select(0,64).unwrap();
    session.initialize_selected_local_baseline(settings,64).unwrap();
    runtime.publish_preview(session).unwrap();
    let before=c.stats().source_reads;
    let request=RequestRecord{version:VERSION,length:32,offset:8};
    let mut output=[0x5au8;64];
    {
        let mut port=ReadPort::open(&mut runtime,&mut c).unwrap();
        assert_eq!(application_abi::poll(&mut port,&mut[],false).status,application_abi::QUEUE_EMPTY);
        assert_eq!(application_abi::submit(&mut port,RequestRecord{version:0,..request}).status,application_abi::INVALID_RECORD);
        let mut tickets=Vec::new();
        for _ in 0..MAX_PENDING{
            let accepted=application_abi::submit(&mut port,request);
            assert_eq!(accepted.status,Status::Ok as u32);
            assert_eq!(accepted.reserved,0);
            tickets.push(accepted.ticket);
        }
        assert_eq!(application_abi::submit(&mut port,request).status,Status::Busy as u32);
        let short=application_abi::poll(&mut port,&mut output[..16],false);
        assert_eq!(short.status,application_abi::BUFFER_TOO_SMALL);
        assert_eq!(short.ticket,tickets[0]);
        assert_eq!(port.pending(),MAX_PENDING);
        for ticket in tickets{
            assert_eq!(application_abi::cancel(&mut port,ticket).status,Status::Cancelled as u32);
            assert_eq!(application_abi::cancel(&mut port,ticket).status,application_abi::UNKNOWN_TICKET);
        }
        assert_eq!(output,[0x5a;64]);
        assert_eq!(port.pending(),0);
    }
    assert_eq!(c.stats().source_reads,before);
    {
        let mut port=ReadPort::open(&mut runtime,&mut c).unwrap();
        let accepted=application_abi::submit(&mut port,request);
        let done=application_abi::poll(&mut port,&mut output,false);
        assert_eq!(done.status,Status::Ok as u32);
        assert_eq!(done.ticket,accepted.ticket);
        assert_eq!(done.bytes,32);
        assert_eq!(&output[..32],&original[8..40]);
        assert_eq!(&output[32..],&[0x5a;32]);
        assert_eq!(port.pending(),0);
    }
    assert!(c.stats().source_reads>before);
    runtime.release_preview().unwrap();
    drop(c);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn application_read_rejects_reprepared_member_and_old_port_ticket(){
    use monkey_engine_core::{application_data,application_abi::{self,RequestRecord,VERSION},
        application_port::{ReadPort,Status},application_runtime::ApplicationRuntime,
        controller::Controller,home_lifecycle::UnavailableService,offline_archive::ArchiveSession,
        source_catalog::SourceCatalog};
    let root=std::env::temp_dir().join(format!("application-member-identity-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let (index,original)=zstd_fixture(&root);
    let settings=Settings::default();
    let mut c=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
    let mut runtime=ApplicationRuntime::new(UnavailableService);
    let mut session=ArchiveSession::open(&index).unwrap();
    session.prepare_catalogue(64,64).unwrap();
    session.select(0,64).unwrap();
    session.initialize_selected_local_baseline(settings,64).unwrap();
    runtime.publish_preview(session).unwrap();
    let old=application_data::selection(&runtime).unwrap();
    {
        let session=runtime.preview_mut().unwrap();
        session.select(0,64).unwrap();
        session.initialize_selected_local_baseline(settings,64).unwrap();
    }
    let fresh=application_data::selection(&runtime).unwrap();
    assert_eq!(old.generation,fresh.generation);
    assert_eq!(old.ordinal,fresh.ordinal);
    assert_ne!(old.prepared_member,fresh.prepared_member);
    let before=c.stats().source_reads;
    assert!(application_data::read(&mut runtime,&mut c,old,0,32,false).is_err());
    assert_eq!(c.stats().source_reads,before);
    let request=RequestRecord{version:VERSION,length:32,offset:0};
    let old_ticket={
        let mut port=ReadPort::open(&mut runtime,&mut c).unwrap();
        let submitted=application_abi::submit(&mut port,request);
        assert_eq!(submitted.status,Status::Ok as u32);
        submitted.ticket
    };
    {
        let mut port=ReadPort::open(&mut runtime,&mut c).unwrap();
        let submitted=application_abi::submit(&mut port,request);
        assert_eq!(submitted.status,Status::Ok as u32);
        assert_ne!(submitted.ticket,old_ticket);
        assert_eq!(application_abi::cancel(&mut port,old_ticket).status,application_abi::UNKNOWN_TICKET);
        assert_eq!(port.pending(),1);
        let mut out=[0u8;32];
        assert_eq!(application_abi::poll(&mut port,&mut out,false).status,Status::Ok as u32);
        assert_eq!(&out[..],&original[..32]);
    }
    runtime.release_preview().unwrap();
    let mut other=ApplicationRuntime::new(UnavailableService);
    let mut session=ArchiveSession::open(&index).unwrap();
    session.prepare_catalogue(64,64).unwrap();
    session.select(0,64).unwrap();
    session.initialize_selected_local_baseline(settings,64).unwrap();
    other.publish_preview(session).unwrap();
    assert!(application_data::read(&mut other,&mut c,fresh,0,32,false).is_err());
    other.release_preview().unwrap();
    drop(c);fs::remove_dir_all(root).unwrap();
}


#[test]
fn application_priority_queue_preserves_lane_order_and_bounds_bypass(){
    use monkey_engine_core::{application_port::{ReadPort,Priority,Request,Status},
        application_runtime::ApplicationRuntime,controller::Controller,
        home_lifecycle::UnavailableService,offline_archive::ArchiveSession,source_catalog::SourceCatalog};
    let root=std::env::temp_dir().join(format!("application-priority-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let (index,original)=zstd_fixture(&root);
    let settings=Settings::default();
    let mut c=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
    let mut runtime=ApplicationRuntime::new(UnavailableService);
    let mut session=ArchiveSession::open(&index).unwrap();
    session.prepare_catalogue(64,64).unwrap();
    session.select(0,64).unwrap();
    session.initialize_selected_local_baseline(settings,64).unwrap();
    runtime.publish_preview(session).unwrap();
    let before=c.stats().source_reads;
    {
        let mut port=ReadPort::open(&mut runtime,&mut c).unwrap();
        let low=port.submit_priority(Request{offset:0,length:8},Priority::Background).unwrap();
        let normal=port.submit(Request{offset:8,length:8}).unwrap();
        let mut urgent=Vec::new();
        for offset in 16..22{
            urgent.push(port.submit_priority(Request{offset,length:8},Priority::Urgent).unwrap());
        }
        let cancelled=port.submit_priority(Request{offset:24,length:8},Priority::Urgent).unwrap();
        assert_eq!(port.cancel(cancelled).unwrap().status,Status::Cancelled);
        assert!(port.cancel(cancelled).is_none());
        assert_eq!(port.submit_priority(Request{offset:u64::MAX,length:8},Priority::Urgent),Err(Status::InvalidRange));
        let expected=[urgent[0],urgent[1],urgent[2],urgent[3],low,urgent[4],urgent[5],normal];
        let offsets=[16usize,17,18,19,0,20,21,8];
        for (ticket,offset) in expected.into_iter().zip(offsets){
            let next=port.next_request().unwrap();
            assert_eq!(next.0,ticket);
            assert_eq!(port.next_request(),Some(next));
            let done=port.service_next(false).unwrap();
            assert_eq!(done.ticket,ticket);
            assert_eq!(done.status,Status::Ok);
            assert_eq!(done.delivery.unwrap().bytes,original[offset..offset+8]);
        }
        assert_eq!(port.pending(),0);
        assert!(port.service_next(false).is_none());
        let valid=Request{offset:0,length:8};
        let invalid=Request{offset:u64::MAX,length:8};
        assert_eq!(port.submit_batch(&[(valid,Priority::Normal),(invalid,Priority::Urgent)]),Err(Status::InvalidRange));
        assert_eq!(port.pending(),0);
        let oversized=vec![(valid,Priority::Normal);monkey_engine_core::application_port::MAX_PENDING+1];
        assert_eq!(port.submit_batch(&oversized),Err(Status::Busy));
        assert_eq!(port.pending(),0);
        let tickets=port.submit_batch(&[(valid,Priority::Normal),(Request{offset:8,length:8},Priority::Normal)]).unwrap();
        assert_eq!(port.pending(),2);
        for (ticket,offset) in tickets.into_iter().zip([0usize,8]){
            let done=port.service_next(false).unwrap();
            assert_eq!(done.ticket,ticket);
            assert_eq!(done.status,Status::Ok);
            assert_eq!(done.delivery.unwrap().bytes,original[offset..offset+8]);
        }
        assert_eq!(port.pending(),0);
        let tickets=port.submit_batch(&[(valid,Priority::Background),(valid,Priority::Urgent)]).unwrap();
        let completions=port.cancel_all();
        assert_eq!(completions.len(),2);
        for (ticket,done) in tickets.into_iter().zip(completions){
            assert_eq!(ticket,done.ticket);
            assert_eq!(done.status,Status::Cancelled);
            assert!(done.delivery.is_none());
            assert!(port.cancel(ticket).is_none());
        }
        assert!(port.cancel_all().is_empty());
        assert!(port.service_next(false).is_none());
    }
    assert!(c.stats().source_reads>before);
    runtime.release_preview().unwrap();
    drop(c);
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn cooperating_client_transport_reads_existing_controller_and_preserves_source(){
    use monkey_engine_core::{application_transport::{read_from_owner,serve_one},
        application_port::{ReadPort,Status},application_runtime::ApplicationRuntime,
        controller::Controller,home_lifecycle::UnavailableService,
        offline_archive::ArchiveSession,source_catalog::SourceCatalog};
    use std::{os::unix::net::UnixStream,time::Duration};
    let root=std::env::temp_dir().join(format!("application-transport-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let (index,original)=zstd_fixture(&root);
    let index_before=fs::read(&index).unwrap();
    let settings=Settings::default();
    let mut c=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
    let mut runtime=ApplicationRuntime::new(UnavailableService);
    let mut session=ArchiveSession::open(&index).unwrap();
    session.prepare_catalogue(64,64).unwrap();
    session.select(0,64).unwrap();
    session.initialize_selected_local_baseline(settings,64).unwrap();
    runtime.publish_preview(session).unwrap();
    let (mut owner,mut client)=UnixStream::pair().unwrap();
    for stream in [&owner,&client]{
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
    }
    let before=c.stats().source_reads;
    std::thread::scope(|scope|{
        let worker=scope.spawn(move ||{
            assert_eq!(read_from_owner(&mut client,8,16).unwrap(),original[8..24]);
            assert!(read_from_owner(&mut client,u64::MAX-16,8).is_err());
        });
        let mut port=ReadPort::open(&mut runtime,&mut c).unwrap();
        let reply=serve_one(&mut port,&mut owner,false).unwrap();
        assert_eq!(reply.status,Status::Ok as u32);
        assert_eq!(reply.bytes,16);
        let invalid=serve_one(&mut port,&mut owner,false).unwrap();
        assert_eq!(invalid.status,Status::InvalidRange as u32);
        assert_eq!(invalid.bytes,0);
        assert_eq!(port.pending(),0);
        worker.join().unwrap();
    });
    assert!(c.stats().source_reads>before);
    runtime.release_preview().unwrap();
    assert_eq!(fs::read(&index).unwrap(),index_before);
    drop(c);
    fs::remove_dir_all(root).unwrap();
}


#[test]
fn shared_local_preparation_preserves_preview_on_failure(){
    use monkey_engine_core::{application_data,application_runtime::ApplicationRuntime,
        home_lifecycle::UnavailableService,offline_archive::ArchiveSession};
    let root=std::env::temp_dir().join(format!("forge-local-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let (index,original)=zstd_fixture(&root);
    let source=fs::read(&index).unwrap();
    let mut runtime=ApplicationRuntime::<_,ArchiveSession>::new(UnavailableService);
    assert!(application_data::preparation_status(&runtime).member.is_none());
    application_data::prepare_local_preview(&mut runtime,&index,0,Settings::default(),64,64,64).unwrap();
    let prepared=application_data::preparation_status(&runtime);
    assert!(prepared.catalogue.is_some());
    assert_eq!(prepared.member.unwrap().length,original.len() as u64);
    assert!(application_data::prepare_local_preview(&mut runtime,&index,u64::MAX,
        Settings::default(),64,64,64).is_err());
    assert_eq!(application_data::preparation_status(&runtime),prepared);
    {
        use monkey_engine_core::{controller::Controller,offline_archive::{MemberRead,MemberBatchConfig},
            source_catalog::SourceCatalog};
        let settings=Settings::default();
        let mut c=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
        let expected=std::collections::BTreeMap::from([(0,key(&fs::read(root.join("ampr_zstd-000.pak")).unwrap()))]);
        let replicas=std::collections::BTreeMap::new();
        let config=MemberBatchConfig{expected:&expected,replicas:&replicas,settings,record_budget:64,pressure:false};
        let generation=runtime.status().preview_generation;
        let requests=[MemberRead{ordinal:0,offset:8,length:16}];
        assert!(application_data::read_members(&mut runtime,&mut c,generation+1,&requests,&config).is_err());
        assert_eq!(application_data::preparation_status(&runtime),prepared);
        assert_eq!(application_data::read_members(&mut runtime,&mut c,generation,&requests,&config).unwrap(),
            vec![original[8..24].to_vec()]);
    }
    let prepared=application_data::preparation_status(&runtime);
    assert!(runtime.release_preview_after(||Err(std::io::Error::other("checkpoint failed"))).is_err());
    assert_eq!(application_data::preparation_status(&runtime),prepared);
    runtime.release_preview().unwrap();
    assert!(application_data::preparation_status(&runtime).member.is_none());
    assert_eq!(fs::read(&index).unwrap(),source);
    fs::remove_dir_all(root).unwrap();
}


#[test]
fn forge_combined_library_fixed_map_delivery_and_close(){
    use monkey_engine_core::{application_data,application_port::{ReadPort,Request,Status},
        application_runtime::ApplicationRuntime,controller::Controller,
        home_lifecycle::UnavailableService,library_inventory::Limits,library_manager::Library,
        offline_archive::ArchiveSession,source_catalog::SourceCatalog,storage::CopyEndpoint};
    let root=std::env::temp_dir().join(format!("forge-combined-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let source=root.join("source");
    let maps=root.join("maps");
    let replicas=root.join("replicas");
    for dir in [&source,&maps,&replicas]{fs::create_dir(dir).unwrap();}
    let z=source.join("zstd");let l=source.join("lz4");
    fs::create_dir(&z).unwrap();fs::create_dir(&l).unwrap();
    let fixtures=[zstd_fixture(&z),lz4_fixture(&l)];
    let mut library=Library::open(vec![source.clone()],Limits{max_depth:3,max_entries:32}).unwrap();
    assert_eq!(library.packed_archives(8).unwrap().len(),2);
    let settings=Settings::default();
    let mut controller=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
    controller.enable_ram_tiers(2*1024*1024,2*1024*1024).unwrap();
    let mut runtime=ApplicationRuntime::new(UnavailableService);
    let mut previous=None;
    for (i,(index,original)) in fixtures.iter().enumerate(){
        library.select(index).unwrap();
        let before_index=fs::read(index).unwrap();
        let mut session=ArchiveSession::open(library.selected().unwrap()).unwrap();
        let summary=session.prepare_disk_catalogue(&maps,64,64).unwrap();
        assert_eq!(summary.files,1);
        let volume=session.select(0,64).unwrap().layout.as_ref().unwrap().volumes[0].clone();
        let before_volume=fs::read(&volume.path).unwrap();
        let replica=replicas.join(format!("copy-{i}"));
        fs::write(&replica,&before_volume).unwrap();
        let expected=std::collections::BTreeMap::from([(volume.id,key(&before_volume))]);
        let extra=std::collections::BTreeMap::from([(volume.id,vec![CopyEndpoint::Local(replica.clone())])]);
        assert_eq!(session.initialize_selected(&expected,&extra,settings,64).unwrap(),CopyMode::Dual);
        runtime.publish_preview(session).unwrap();
        let selection=application_data::selection(&runtime).unwrap();
        if let Some(old)=previous{
            assert!(application_data::read(&mut runtime,&mut controller,old,0,8,false).is_err());
        }
        let delivery=application_data::read(&mut runtime,&mut controller,selection,0,64,false).unwrap();
        assert_eq!(delivery.bytes,original[..64]);
        {
            let mut port=ReadPort::open(&mut runtime,&mut controller).unwrap();
            let delivered=port.submit(Request{offset:64,length:16}).unwrap();
            let cancelled=port.submit(Request{offset:80,length:16}).unwrap();
            let result=port.service_next(false).unwrap();
            assert_eq!(result.ticket,delivered);
            assert_eq!(result.delivery.unwrap().bytes,original[64..80]);
            let cancelled_result=port.cancel_all().pop().unwrap();
            assert_eq!(cancelled_result.ticket,cancelled);
            assert_eq!(cancelled_result.status,Status::Cancelled);
        }
        assert!(runtime.release_preview_after(||Err(std::io::Error::other("checkpoint failed"))).is_err());
        assert_eq!(application_data::selection(&runtime).unwrap(),selection);
        runtime.release_preview().unwrap();
        assert!(!runtime.has_preview());
        assert!(application_data::read(&mut runtime,&mut controller,selection,0,8,false).is_err());
        previous=Some(selection);
        let mut reopened=ArchiveSession::open(index).unwrap();
        assert_eq!(reopened.prepare_disk_catalogue(&maps,64,64).unwrap(),summary);
        assert!(reopened.disk_index().unwrap().reused);
        assert_eq!(fs::read(index).unwrap(),before_index);
        assert_eq!(fs::read(&volume.path).unwrap(),before_volume);
        assert_eq!(fs::read(&replica).unwrap(),before_volume);
    }
    drop(runtime);drop(controller);
    fs::remove_dir_all(root).unwrap();
}


#[test]
fn forge_runtime_shared_map_reads_without_rehash_and_uses_title_ssd_bitmap(){
    use monkey_engine_core::{controller::Controller,offline_archive::ArchiveSession,
        source_catalog::SourceCatalog,storage::{CopyEndpoint,FileCopySet,VerifiedFileRange},
        budget_ledger::BudgetLedger,disk_cache::DiskCache,layered_cache::LayeredCache};
    use std::collections::BTreeMap;
    let root=std::env::temp_dir().join(format!("forge-runtime-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let src=root.join("source");fs::create_dir(&src).unwrap();
    let (index,original)=zstd_fixture(&src);
    let mut session=ArchiveSession::open(&index).unwrap();
    assert!(session.enable_forge_runtime().is_err());
    session.prepare_catalogue(64,64).unwrap();
    let v=session.select(0,64).unwrap().layout.as_ref().unwrap().volumes[0].clone();
    assert!(session.enable_forge_runtime().is_err());
    let packed=fs::read(&v.path).unwrap();
    let copy=root.join("copy");fs::write(&copy,&packed).unwrap();
    let expected=BTreeMap::from([(v.id,key(&packed))]);
    let extra=BTreeMap::from([(v.id,vec![CopyEndpoint::Local(copy.clone())])]);
    let settings=Settings{local_writes_allowed:true,..Settings::default()};
    assert_eq!(session.initialize_selected(&expected,&extra,settings,64).unwrap(),CopyMode::Dual);
    let mut c=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
    assert_eq!(session.read_selected(&mut c,0,original.len(),false).unwrap(),original);
    assert!(c.stats().source_digest_checks>0);
    session.enable_forge_runtime().unwrap();
    assert!(session.forge_runtime_enabled());
    let before=c.stats();
    assert_eq!(session.read_selected(&mut c,0,original.len(),false).unwrap(),original);
    assert_eq!(c.stats().source_digest_checks,before.source_digest_checks);
    assert!(c.stats().forge_source_reads>before.forge_source_reads);
    // New member selection reuses the admitted session's trust policy.
    session.select_retaining_sources(0,64).unwrap();
    session.initialize_selected_reusing(&expected,&extra,settings,64).unwrap();
    assert!(session.forge_runtime_enabled());
    let disk=DiskCache::open(&root.join("cache"),settings.disk_bytes,settings.max_block_bytes,settings.write_budget).unwrap();
    let ledger=BudgetLedger::create(&root.join("ledger"),settings.write_budget).unwrap();
    let mut c=Controller::new(settings,SourceCatalog::new(1),
        Some((LayeredCache::new(disk,0,0),ledger))).unwrap();
    c.attach_title_cache_directory(&root.join("title-cache")).unwrap();
    let (written,_,denied)=session.assist_selected(&mut c,0,original.len()).unwrap();
    assert_eq!(written,2);assert_eq!(denied,0);
    assert_eq!(c.title_cached_blocks(session.title_identity().unwrap()),Some(2));
    let before=c.stats();
    assert_eq!(session.read_selected(&mut c,0,original.len(),false).unwrap(),original);
    assert_eq!(c.stats().source_bytes,before.source_bytes);
    assert_eq!(c.stats().source_digest_checks,before.source_digest_checks);
    assert_eq!(c.stats().forge_ssd_hits-before.forge_ssd_hits,2);
    c.invalidate_title_cache(session.title_identity().unwrap()).unwrap();
    let before=c.stats();
    assert_eq!(session.read_selected(&mut c,0,original.len(),false).unwrap(),original);
    assert!(c.stats().source_bytes>before.source_bytes);
    assert_eq!(c.stats().source_digest_checks,before.source_digest_checks);
    // Populate only the first mapped block. SSD and original source must
    // finish the same logical request, without duplicate input or rehash.
    let (written,_,denied)=session.assist_selected(&mut c,0,BLOCK).unwrap();
    assert_eq!((written,denied),(1,0));
    c.set_forge_joint_reads(true);
    let before=c.stats();
    assert_eq!(session.read_selected(&mut c,0,original.len(),false).unwrap(),original);
    let after=c.stats();
    assert_eq!(after.forge_requests-before.forge_requests,1);
    assert_eq!(after.forge_multi_source_requests-before.forge_multi_source_requests,1);
    assert_eq!(after.forge_joint_batches-before.forge_joint_batches,1);
    assert_eq!(after.forge_ssd_hits-before.forge_ssd_hits,1);
    assert_eq!(after.forge_source_reads-before.forge_source_reads,1);
    assert_eq!(after.source_bytes-before.source_bytes,(packed.len()-64-BLOCK) as u64);
    assert_eq!(after.source_digest_checks,before.source_digest_checks);
    // A vanished SSD payload is detected and the same request falls back
    // to the admitted original sources before it completes.
    let cache_dir=fs::read_dir(root.join("title-cache")).unwrap().next().unwrap().unwrap().path();
    let payload=fs::read_dir(cache_dir).unwrap().map(|e|e.unwrap().path())
        .find(|p|p.extension().is_some_and(|x|x=="data")).unwrap();
    fs::remove_file(payload).unwrap();
    let before=c.stats();
    assert_eq!(session.read_selected(&mut c,0,original.len(),false).unwrap(),original);
    assert_eq!(c.stats().forge_ssd_hits,before.forge_ssd_hits);
    assert_eq!(c.stats().forge_source_reads-before.forge_source_reads,2);
    assert_eq!(c.stats().source_digest_checks,before.source_digest_checks);
    assert_eq!(c.title_cached_blocks(session.title_identity().unwrap()),Some(0));
    // Ordinary file ranges retain their digest verification.
    let mut ordinary=FileCopySet::prepare_mixed_verified(&[CopyEndpoint::Local(copy.clone())],
        packed.len()as u64,key(&packed)).unwrap().0;
    assert!(ordinary.read_batch(&[VerifiedFileRange{offset:64,length:4,expected:[0;32]}],64).is_err());
    drop(c);drop(session);drop(ordinary);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn forge_policy_is_not_enabled_by_ordinary_lz4_or_unprepared_metadata(){
    use monkey_engine_core::offline_archive::ArchiveSession;
    let root=std::env::temp_dir().join(format!("forge-policy-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let (index,_)=lz4_fixture(&root);
    let mut session=ArchiveSession::open(&index).unwrap();
    session.prepare_catalogue(64,64).unwrap();session.select(0,64).unwrap();
    session.initialize_selected_local_baseline(Settings::default(),64).unwrap();
    assert!(session.enable_forge_runtime().is_err());
    assert!(!session.forge_runtime_enabled());
    drop(session);fs::remove_dir_all(root).unwrap();
}


#[test]
fn whole_title_namespace_and_attachment_lifecycle(){
    use monkey_engine_core::{application_network::{open_maps,prepare_local_title_mount},
        application_runtime::ApplicationRuntime,controller::Controller,guard::NativeActivity,
        home_lifecycle::{ApplicationId,Event,HomeService,State},
        platform_activity::Observation,source_catalog::SourceCatalog,
        title_mount::{Attachment,AttachmentState,Node,Presence,TitlePort}};
    use std::{cell::RefCell,io,rc::Rc};
    #[derive(Default)]
    struct NativeState{
        binding:Option<Attachment>,registered:Option<ApplicationId>,launches:usize,fail_detach:bool
    }
    struct Provider(Rc<RefCell<NativeState>>);
    impl HomeService for Provider{
        fn available(&self)->bool{true}
        fn is_registered(&mut self,app:&ApplicationId)->io::Result<bool>{
            Ok(self.0.borrow().registered.as_ref()==Some(app))
        }
        fn register(&mut self,app:&ApplicationId)->io::Result<()>{
            let mut s=self.0.borrow_mut();
            if s.binding.as_ref().map(|b|&b.application)!=Some(app){return Err(io::Error::other("not attached"));}
            s.registered=Some(app.clone());Ok(())
        }
        fn unregister(&mut self,app:&ApplicationId)->io::Result<()>{
            let mut s=self.0.borrow_mut();
            if s.registered.as_ref()!=Some(app){return Err(io::Error::other("foreign registration"));}
            s.registered=None;Ok(())
        }
        fn request_launch(&mut self,_:&ApplicationId)->io::Result<()>{panic!("ordinary launch fallback")}
        fn archive_attachment_available(&self)->bool{true}
        fn observe_archive_attachment(&mut self,b:&Attachment)->io::Result<Presence>{
            Ok(match self.0.borrow().binding.as_ref(){
                None=>Presence::Absent,Some(actual) if actual==b=>Presence::Exact,_=>Presence::Foreign,
            })
        }
        fn attach_archive(&mut self,b:&Attachment)->io::Result<()>{
            let mut s=self.0.borrow_mut();
            if s.binding.is_some(){return Err(io::Error::other("foreign attachment"));}
            s.binding=Some(b.clone());Ok(())
        }
        fn request_archive_launch(&mut self,b:&Attachment)->io::Result<()>{
            let mut s=self.0.borrow_mut();
            if s.binding.as_ref()!=Some(b)||s.registered.as_ref()!=Some(&b.application){return Err(io::Error::other("not attached"));}
            s.launches+=1;Ok(())
        }
        fn detach_archive(&mut self,b:&Attachment)->io::Result<()>{
            let mut s=self.0.borrow_mut();
            if s.fail_detach||s.binding.as_ref()!=Some(b){return Err(io::Error::other("detach failed"));}
            s.binding=None;Ok(())
        }
    }

    let root=std::env::temp_dir().join(format!("title-mount-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let source=root.join("source");fs::create_dir(&source).unwrap();
    let owner=root.join("owner");fs::create_dir(&owner).unwrap();
    let (index,original)=zstd_fixture(&source);
    fs::write(source.join("eboot.bin"),b"synthetic fixture only").unwrap();
    fs::create_dir(source.join("sce_sys")).unwrap();
    fs::write(source.join("sce_sys/param.json"),br#"{"titleId":"PPSA12345"}"#).unwrap();
    let maps=open_maps(&owner).unwrap();
    let settings=Settings::default();
    let (session,id)=prepare_local_title_mount(&index,&maps,settings,||Ok(())).unwrap();
    assert_eq!(id,"PPSA12345");
    let app=ApplicationId::new(&id).unwrap();
    let provider=Rc::new(RefCell::new(NativeState::default()));
    let mut c=Controller::new(settings,SourceCatalog::new(1),None).unwrap();
    let (mut runtime,sub)=ApplicationRuntime::new_platform(Provider(provider.clone()),&mut c).unwrap();
    runtime.observe_native_activity(&mut c,Observation{subscription:sub,sequence:1,activity:NativeActivity::Idle}).unwrap();
    runtime.publish_preview(session).unwrap();
    let generation=runtime.status().preview_generation;
    assert!(TitlePort::open(&mut runtime,&mut c,generation+1).is_err());
    {
        let mut port=TitlePort::open(&mut runtime,&mut c,generation).unwrap();
        use monkey_engine_core::monkey_vfs::{self,Directory,MonkeyVfs};
        // One caller, two independently prepared representations of a title.
        fn consume(view:&mut impl MonkeyVfs)->(Vec<String>,Vec<u8>){
            use std::io::{Read,Seek,SeekFrom};
            monkey_vfs::check_home(view,"PPSA12345").unwrap();
            assert!(monkey_vfs::check_home(view,"PPSA54321").is_err());
            assert!(view.lookup("../source").is_err());
            assert!(view.open_file("a").is_err());
            let names=view.page("a",None).unwrap().into_iter().map(|e|e.name).collect();
            let mut file=view.open_file("a/b.bin").unwrap();
            let mut sample=[0;4];
            assert_eq!(file.read_at(&mut sample,(BLOCK-2) as u64).unwrap(),4);
            assert_eq!(file.stream_position().unwrap(),0);
            file.seek(SeekFrom::Start((BLOCK-2) as u64)).unwrap();
            let mut sequential=[0;4];
            file.read_exact(&mut sequential).unwrap();
            assert_eq!(sample,sequential);
            file.rewind().unwrap();
            let mut bytes=Vec::new();
            file.read_to_end(&mut bytes).unwrap();
            (names,bytes)
        }
        let loose=root.join("extracted");
        fs::create_dir_all(loose.join("a")).unwrap();
        fs::create_dir(loose.join("sce_sys")).unwrap();
        for path in ["eboot.bin","sce_sys/param.json"]{
            fs::copy(source.join(path),loose.join(path)).unwrap();
        }
        fs::write(loose.join("a/b.bin"),&original).unwrap();
        let direct=consume(&mut Directory::open(&loose).unwrap());
        assert_eq!(direct.1,original);
        assert_eq!(consume(&mut port),direct);
        assert_eq!(port.stat("").unwrap(),Node::Directory);
        assert_eq!(port.stat("a/b.bin").unwrap(),Node::File{length:original.len() as u64});
        assert_eq!(port.directory("",None,1).unwrap()[0].name,"a");
        assert_eq!(port.directory("",Some("a"),1).unwrap()[0].name,"eboot.bin");
        assert!(port.stat("../source").is_err());
        assert_eq!(port.read("a/b.bin",0,original.len(),false).unwrap(),original);
    }
    assert!(runtime.mount_archive_home(&mut c,generation,&ApplicationId::new("PPSA00000").unwrap()).is_err());
    assert!(provider.borrow().binding.is_none());
    assert_eq!(runtime.mount_archive_home(&mut c,generation,&app).unwrap().state,State::Registered);
    assert_eq!(runtime.archive_attachment_status().unwrap().state,AttachmentState::Confirmed);
    assert!(runtime.release_preview().is_err(),"an attached reader cannot close");
    let launch=runtime.launch_archive_home(&mut c,generation).unwrap();
    assert_eq!(provider.borrow().launches,1);
    assert!(runtime.detach_archive_home(&mut c,generation).is_err(),"pending launch cannot detach");
    runtime.observe_ordered(&mut c,&app,launch,1,Event::Started).unwrap();
    runtime.observe_ordered(&mut c,&app,launch,2,Event::Exited).unwrap();
    let original_binding=provider.borrow().binding.clone().unwrap();
    provider.borrow_mut().binding.as_mut().unwrap().reader_generation+=1;
    assert!(runtime.detach_archive_home(&mut c,generation).is_err());
    assert_eq!(provider.borrow().registered.as_ref(),Some(&app));
    assert_eq!(runtime.home_status().state,State::Registered);
    assert_eq!(runtime.archive_attachment_status().unwrap().state,AttachmentState::Uncertain);
    assert!(runtime.release_preview().is_err());
    provider.borrow_mut().binding=Some(original_binding);
    provider.borrow_mut().fail_detach=true;
    assert!(runtime.detach_archive_home(&mut c,generation).is_err());
    assert_eq!(runtime.archive_attachment_status().unwrap().state,AttachmentState::Uncertain);
    assert!(runtime.release_preview().is_err());
    provider.borrow_mut().fail_detach=false;
    runtime.detach_archive_home(&mut c,generation).unwrap();
    runtime.release_preview().unwrap();
    assert!(provider.borrow().binding.is_none());
    assert!(provider.borrow().registered.is_none());
    assert!(index.is_file());
    drop(runtime);drop(maps);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn paired_reader_verifies_a_second_volume_before_publication(){
    use monkey_engine_core::{application_network::{open_maps,prepare_local_title_mount},controller::Controller,source_catalog::SourceCatalog};
    let root=std::env::temp_dir().join(format!("mm-dual-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    let source=root.join("primary");
    let second=root.join("second");
    let owner=root.join("owner");
    for path in [&source,&second,&owner]{fs::create_dir_all(path).unwrap();}
    let (index,original)=zstd_fixture(&source);
    fs::write(source.join("eboot.bin"),b"fixture").unwrap();
    fs::create_dir(source.join("sce_sys")).unwrap();
    fs::write(source.join("sce_sys/param.json"),br#"{"titleId":"PPSA12345"}"#).unwrap();
    let replica=second.join(index.file_name().unwrap());
    fs::copy(&index,&replica).unwrap();
    let volume=second.join("ampr_zstd-000.pak");
    fs::copy(source.join("ampr_zstd-000.pak"),&volume).unwrap();
    let maps=open_maps(&owner).unwrap();
    let open=||prepare_local_title_mount(&index,&maps,Settings::default(),||Ok(())).unwrap().0;
    let first=open();
    assert_eq!(first.read_map_reused(),Some(false));
    {
        use monkey_engine_core::{budget_ledger::BudgetLedger,disk_cache::DiskCache,
            layered_cache::LayeredCache,guard::NativeActivity};
        let settings=Settings{local_writes_allowed:true,..Settings::default()};
        let disk=DiskCache::open(&root.join("cache"),settings.disk_bytes,settings.max_block_bytes,settings.write_budget).unwrap();
        let ledger=BudgetLedger::create(&root.join("ledger"),settings.write_budget).unwrap();
        let mut c=Controller::new(settings,SourceCatalog::new(1),Some((LayeredCache::new(disk,0,0),ledger))).unwrap();
        c.attach_title_cache_directory(&root.join("title-cache")).unwrap();
        c.set_server_learning(true);
        c.set_server_assistance(true);
        let name="ampr_zstd-000.pak".to_owned();
        let plan=[(name.clone(),65,BLOCK),("../other".to_owned(),64,BLOCK),(name.clone(),64,BLOCK),(name,64,BLOCK)];
        let mut fill=first.usb_fill(&replica,&plan).unwrap();
        assert_eq!(fill.status()["pending"],1);
        c.set_native_activity(NativeActivity::Unknown);
        fill.step(&mut c);
        assert_eq!(fill.status()["written"],0);
        c.set_native_activity(NativeActivity::Idle);
        for _ in 0..100{
            fill.step(&mut c);
            if fill.status()["pending"]==0{break;}
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(fill.status()["written"],1,"{}",fill.status());
        assert_eq!(c.title_cached_blocks(first.title_identity().unwrap()),Some(1));
        let mut repeat=first.usb_fill(&replica,&plan).unwrap();
        repeat.step(&mut c);
        assert_eq!(repeat.status()["pending"],0);
        assert_eq!(repeat.status()["written"],0);
        let title=first.title_identity().unwrap();
        c.invalidate_title_cache(title).unwrap();
        let mut damaged=first.usb_fill(&replica,&plan).unwrap();
        let mut contents=fs::read(&volume).unwrap();
        contents[64]^=1;
        fs::write(&volume,&contents).unwrap();
        for _ in 0..100{
            damaged.step(&mut c);
            if damaged.status()["stopped"]==true{break;}
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(damaged.status()["stopped"],true);
        assert_eq!(c.title_cached_blocks(title),Some(0));
        fs::copy(source.join("ampr_zstd-000.pak"),&volume).unwrap();
    }
    drop(first);
    {
        use monkey_engine_core::application_network::maintain_local_map;
        let mut ctl=Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap();
        let pack=source.join("ampr_zstd-000.pak");
        let hidden=root.join("offline.pak");
        fs::rename(&pack,&hidden).unwrap();
        let dir=fs::read_dir(maps.shared_title_map_root().unwrap()).unwrap()
            .map(|e|e.unwrap().path()).find(|p|p.is_dir()).unwrap();
        let map=dir.join("map.bin");
        let original_map=fs::read(&map).unwrap();
        let mut check=|force|maintain_local_map(&index,&maps,&mut ctl,force,|_|Ok(())).unwrap();
        assert_eq!(check(false)["verified_read_map_ready"],true);
        let mut broken=original_map.clone();broken[8]^=1;fs::write(&map,&broken).unwrap();
        assert_eq!(check(false)["verified_read_map_ready"],false);
        assert_eq!(fs::read(&map).unwrap(),broken);
        assert_eq!(check(true)["rebuilt"],true);
        assert_eq!(fs::read(&map).unwrap(),original_map);
        fs::remove_file(dir.join("map.sha256")).unwrap();
        assert_eq!(check(true)["rebuilt"],true);
        *broken.last_mut().unwrap()^=1;
        fs::write(&map,&broken).unwrap();
        assert_eq!(check(true)["requires_preparation"],true);
        assert_eq!(fs::read(&map).unwrap(),broken);
        fs::write(&map,&original_map).unwrap();
        fs::rename(&hidden,&pack).unwrap();
    }
    fs::create_dir(second.join("sce_sys")).unwrap();
    for file in ["eboot.bin","sce_sys/param.json"]{
        fs::copy(source.join(file),second.join(file)).unwrap();
    }
    let offline=root.join("disconnected");
    fs::rename(&source,&offline).unwrap();
    let (mut direct,_)=prepare_local_title_mount(&replica,&maps,Settings::default(),||Ok(())).unwrap();
    assert_eq!(direct.read_map_reused(),Some(true));
    let mut local=Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap();
    local.set_direct_reader(true);
    assert_eq!(direct.read_mounted_file(&mut local,"a/b.bin",0,16,false).unwrap(),original[..16]);
    drop(direct);
    fs::rename(&offline,&source).unwrap();
    assert!(open().with_local_replica(&index,||Ok(())).is_err());
    let mut session=open().with_local_replica(&replica,||Ok(())).unwrap();
    assert_eq!(session.title_source_status().unwrap().mode,Some(CopyMode::Dual));
    let mut controller=Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap();
    assert_eq!(session.read_mounted_file(&mut controller,"a/b.bin",0,16,false).unwrap(),original[..16]);
    drop(session);
    let mut bytes=fs::read(&volume).unwrap();
    bytes[70]^=1;fs::write(&volume,bytes).unwrap();
    assert!(open().with_local_replica(&replica,||Ok(())).is_err());
    drop(maps);
    fs::remove_dir_all(root).unwrap();
}
