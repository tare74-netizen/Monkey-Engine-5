// SPDX-License-Identifier: GPL-3.0-or-later
//! Test-only generated ordinary archive and synchronous foreign caller.
use crate::application_ffi::{self,ReadFn,SubmitFn,PollFn,CancelFn};
use monkey_engine_core::{
    application_port::ReadPort,application_runtime::{ApplicationRuntime,InstallationEvidence},
    controller::Controller,home_lifecycle::{ApplicationId,UnavailableService},install_recovery::InstallHint,
    offline_archive::ArchiveSession,settings::Settings,source_catalog::SourceCatalog,
};
use std::{ffi::c_void,fs,io,path::{Path,PathBuf}};

extern "C" {
    fn monkey_fixture_metadata(path:*const std::ffi::c_char,fd:i32,op:i32,out:*mut u64)->i32;
    fn monkey_application_visit_probe(context:*mut c_void,read:ReadFn)->i32;
    fn monkey_application_queue_probe(context:*mut c_void,submit:SubmitFn,poll:PollFn,cancel:CancelFn)->i32;
}
fn put32(b:&mut[u8],at:usize,v:u32){b[at..at+4].copy_from_slice(&v.to_le_bytes());}
fn put64(b:&mut[u8],at:usize,v:u64){b[at..at+8].copy_from_slice(&v.to_le_bytes());}
fn fnv(n:&[u8])->u64{n.iter().fold(14695981039346656037u64,|h,b|
    (h^u64::from(b.to_ascii_lowercase())).wrapping_mul(1099511628211))}
fn crc32(bytes:&[u8])->u32{
    let mut crc=!0u32;
    for &byte in bytes{
        crc^=u32::from(byte);
        for _ in 0..8{crc=(crc>>1)^(0xedb88320u32 & 0u32.wrapping_sub(crc&1));}
    }
    !crc
}
fn create_file(path:&Path,bytes:&[u8])->io::Result<()>{
    use std::io::Write;
    let mut f=fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    f.write_all(bytes)
}
fn fixture(dir:&Path)->io::Result<PathBuf>{
    // Same ordinary single-member AMPRPAK4 geometry as archive_prepare:
    // raw block in an LZ4 envelope. No game content.
    let logical=b"/app0/o.bin\0";let pack=b"vol.bin\0";
    let mut v=vec![0u8;12288];
    v[..8].copy_from_slice(b"AMPRDAT3");put32(&mut v,8,3);put32(&mut v,12,64);put32(&mut v,20,2);
    put64(&mut v,40,4096);put64(&mut v,48,8192);
    let crc=crc32(&v[..64]);put32(&mut v,56,crc);
    v[4096..].fill(42);
    create_file(&dir.join("vol.bin"),&v)?;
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
    put32(&mut h,112,crc32(&body));let crc=crc32(&h);put32(&mut h,116,crc);
    h.extend_from_slice(&body);
    let index=dir.join("manifest");create_file(&index,&h)?;Ok(index)
}
struct TestDir(PathBuf);
impl Drop for TestDir{
    fn drop(&mut self){
        let _=fs::remove_file(self.0.join("manifest"));
        let _=fs::remove_file(self.0.join("vol.bin"));
        let _=fs::remove_file(self.0.join("install-hint"));
        let _=fs::remove_file(self.0.join("replica-a"));
        let _=fs::remove_file(self.0.join("replica-b"));
        let _=fs::remove_dir(&self.0);
    }
}
fn test_directory(log:&mut crate::probe_log::ProbeLog,label:&str)->Result<TestDir,i32>{
    // Private fixture directory, create-only. Never touch preexisting data.
    let root=if cfg!(target_os="freebsd"){PathBuf::from("/data")}else{std::env::temp_dir()};
    let mut builder=fs::DirBuilder::new();
    #[cfg(unix)]{
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    let mut created=None;
    for slot in 0..64{
        let path=root.join(format!("monkey-{label}-probe-{}-{slot}",std::process::id()));
        match builder.create(&path){
            Ok(())=>{created=Some(TestDir(path));break;},
            Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>continue,
            Err(e)=>{
                if log.record(format_args!("Fixture mkdir failed: {} kind={:?} errno={:?}",path.display(),e.kind(),e.raw_os_error())).is_err(){return Err(96);}
                return Err(60);
            }
        }
    }
    let Some(dir)=created else{
        if log.record(format_args!("Fixture directory slots exhausted")).is_err(){return Err(96);}
        return Err(60);
    };
    if log.record(format_args!("Fixture directory created: {}",dir.0.display())).is_err(){return Err(96);}
    Ok(dir)
}

fn report<T:std::fmt::Debug>(log:&mut crate::probe_log::ProbeLog,name:&str,result:io::Result<T>)->io::Result<bool>{
    match result{
        Ok(value)=>{log.record(format_args!("FS {name}: OK {value:?}"))?;Ok(true)},
        Err(e)=>{log.record(format_args!("FS {name}: ERROR {e} kind={:?} errno={:?}",e.kind(),e.raw_os_error()))?;Ok(false)},
    }
}

// Probe independent filesystem operations on a private generated fixture.
// Do not change the production persistence or validation contracts.
fn check_rust_metadata(log:&mut crate::probe_log::ProbeLog,name:&str,result:io::Result<fs::Metadata>,expected_file_size:Option<u64>)->io::Result<bool>{
    use std::os::unix::fs::MetadataExt;
    match result{
        Ok(m)=>{
            let valid=match expected_file_size{
                Some(size)=>m.is_file()&&m.len()==size&&m.nlink()==1,
                None=>m.is_dir()&&m.nlink()>0,
            };
            log.record(format_args!("FS {name}: valid={valid} file={} dir={} len={} mode={:#o} nlink={}",m.is_file(),m.is_dir(),m.len(),m.mode(),m.nlink()))?;
            Ok(valid)
        }
        Err(e)=>report::<()>(log,name,Err(e)),
    }
}

fn check_native_metadata(log:&mut crate::probe_log::ProbeLog,name:&str,path:&Path,fd:i32,op:i32,expected_file_size:Option<u64>)->io::Result<bool>{
    use std::os::unix::ffi::OsStrExt;
    let path=std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let mut out=[0u64;7];
    // SAFETY: path is a live NUL-terminated string; out has seven writable
    // u64 slots and the C visitor does not retain either pointer.
    let errno=unsafe{monkey_fixture_metadata(path.as_ptr(),fd,op,out.as_mut_ptr())};
    if errno!=0{return report::<()>(log,name,Err(io::Error::from_raw_os_error(errno)));}
    let valid=match expected_file_size{
        Some(size)=>out[6]==1&&out[1]==size&&out[2]==1,
        None=>out[6]==2&&out[2]>0,
    };
    log.record(format_args!("FS {name}: valid={valid} mode={:#o} len={} nlink={} sizeof_stat={} mode_offset={} size_offset={} type={}",out[0],out[1],out[2],out[3],out[4],out[5],out[6]))?;
    Ok(valid)
}

pub fn run_filesystem(log:&mut crate::probe_log::ProbeLog)->i32{
    use std::io::{Read,Seek,SeekFrom,Write};
    let dir=match test_directory(log,"filesystem"){Ok(dir)=>dir,Err(code)=>return code};
    let path=dir.0.join("manifest");
    let renamed=dir.0.join("vol.bin");
    let mut ok=true;
    let result=(||->io::Result<()>{
        let mut f=fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path)?;
        const SAMPLE:&[u8]=b"monkey filesystem fixture";
        f.write_all(SAMPLE)?;
        use std::os::fd::AsRawFd;
        let size=Some(SAMPLE.len() as u64);
        ok &= check_rust_metadata(log,"Rust directory lstat",fs::symlink_metadata(&dir.0),None)?;
        ok &= check_rust_metadata(log,"Rust file lstat",fs::symlink_metadata(&path),size)?;
        ok &= check_rust_metadata(log,"Rust file stat",fs::metadata(&path),size)?;
        ok &= check_rust_metadata(log,"Rust file fstat",f.metadata(),size)?;
        ok &= check_native_metadata(log,"SDK C directory lstat",&dir.0,f.as_raw_fd(),0,None)?;
        ok &= check_native_metadata(log,"SDK C file lstat",&path,f.as_raw_fd(),0,size)?;
        ok &= check_native_metadata(log,"SDK C file stat",&path,f.as_raw_fd(),1,size)?;
        ok &= check_native_metadata(log,"SDK C file fstat",&path,f.as_raw_fd(),2,size)?;
        if ok {
            ok &= report(log,"Rust read_dir and inode", (||->io::Result<u64>{
                use std::os::unix::fs::{DirEntryExt,MetadataExt};
                let mut entries=fs::read_dir(&dir.0)?;
                let entry=entries.next().transpose()?.ok_or_else(||io::Error::other("missing fixture entry"))?;
                if entry.file_name()!="manifest" || !entry.file_type()?.is_file() ||
                    entry.ino()==0 || entry.ino()!=f.metadata()?.ino() ||
                    entries.next().transpose()?.is_some(){
                    return Err(io::Error::other("directory entry or inode mismatch"));
                }
                Ok(entry.ino())
            })())?;
        } else {
            log.record(format_args!("FS Rust read_dir: SKIPPED because metadata is invalid"))?;
        }
        ok &= report(log,"file canonicalize",path.canonicalize())?;
        ok &= report(log,"directory canonicalize",dir.0.canonicalize())?;
        ok &= report(log,"seek/read", (||->io::Result<bool>{
            f.seek(SeekFrom::Start(0))?;
            let mut bytes=vec![0u8;SAMPLE.len()];f.read_exact(&mut bytes)?;
            if bytes==SAMPLE{Ok(true)}else{Err(io::Error::other("fixture mismatch"))}
        })())?;
        log.record(format_args!("BEGIN FS file sync_data"))?;
        ok &= report(log,"file sync_data",f.sync_data())?;
        log.record(format_args!("BEGIN FS file sync_all"))?;
        ok &= report(log,"file sync_all",f.sync_all())?;
        drop(f);
        ok &= report(log,"rename",fs::rename(&path,&renamed))?;
        log.record(format_args!("BEGIN FS directory sync_all"))?;
        ok &= report(log,"directory sync_all",fs::File::open(&dir.0).and_then(|f|f.sync_all()))?;
        Ok(())
    })();
    match result{
        Ok(())=>if ok{0}else{59},
        Err(e)=>{if log.record(format_args!("Filesystem fixture probe incomplete: {e} errno={:?}",e.raw_os_error())).is_err(){96}else{59}}
    }
}

pub fn run(log:&mut crate::probe_log::ProbeLog)->i32{
    if log.record(format_args!("BEGIN generated archive fixture")).is_err(){return 96;}
    let dir=match test_directory(log,"delivery"){Ok(dir)=>dir,Err(code)=>return code};
    let index=match fixture(&dir.0){
        Ok(index)=>index,
        Err(e)=>{
            if log.record(format_args!("Fixture write failed: kind={:?} errno={:?}",e.kind(),e.raw_os_error())).is_err(){return 96;}
            return 61;
        }
    };
    if log.record(format_args!("END generated archive fixture; BEGIN shared controller")).is_err(){return 96;}
    let settings=Settings::default();
    let Ok(mut c)=Controller::new(settings,SourceCatalog::new(1),None)else{return 62;};
    if c.enable_ram_tiers(2*1024*1024,2*1024*1024).is_err(){return 63;}
    let mut session=match ArchiveSession::open(&index){Ok(s)=>s,Err(e)=>{
        if log.record(format_args!("Archive open failed: {e} kind={:?} errno={:?}",e.kind(),e.raw_os_error())).is_err(){return 96;}return 64;
    }};
    if let Err(e)=session.prepare_catalogue(64,64){if log.record(format_args!("Catalogue failed: {e} errno={:?}",e.raw_os_error())).is_err(){return 96;}return 65;}
    if let Err(e)=session.select(0,64){if log.record(format_args!("Selection failed: {e} errno={:?}",e.raw_os_error())).is_err(){return 96;}return 65;}
    if let Err(e)=session.initialize_selected_local_baseline(settings,64){
        let errno=match &e{
            monkey_engine_core::controller::Error::Io(cause)=>cause.raw_os_error(),
            _=>None,
        };
        if log.record(format_args!("Baseline failed: {e} detail={e:?} errno={errno:?}")).is_err(){return 96;}
        return 66;
    }
    let mut runtime=ApplicationRuntime::new(UnavailableService);
    if runtime.publish_preview(session).is_err(){return 67;}
    if log.record(format_args!("BEGIN C synchronous reader; source_reads={} decoded_hits={}",c.stats().source_reads,c.stats().decoded_ram_hits)).is_err(){return 96;}
    let result={
        let Ok(mut port)=ReadPort::open(&mut runtime,&mut c)else{return 68;};
        // SAFETY: this test visitor invokes the reader serially with an
        // initialized stack buffer and never retains either pointer.
        unsafe{application_ffi::with_reader(&mut port,monkey_application_visit_probe)}
    };
    if log.record(format_args!("END C synchronous reader result={result} source_reads={} decoded_hits={}",c.stats().source_reads,c.stats().decoded_ram_hits)).is_err(){return 96;}
    if result!=0{return result;}
    if c.stats().source_reads==0||c.stats().decoded_ram_hits==0{return 69;}
    let before=c.stats();
    if log.record(format_args!("BEGIN C queue reader")).is_err(){return 96;}
    let queued_result={
        let Ok(mut port)=ReadPort::open(&mut runtime,&mut c)else{return 85;};
        // SAFETY: the C visitor services only this scope and uses an
        // initialized stack buffer. No pointer or ticket escapes.
        unsafe{application_ffi::with_queue(&mut port,monkey_application_queue_probe)}
    };
    if log.record(format_args!("END C queue reader result={queued_result} source_reads={} decoded_hits={}",c.stats().source_reads,c.stats().decoded_ram_hits)).is_err(){return 96;}
    if queued_result!=0{return queued_result;}
    if c.stats().source_reads!=before.source_reads||c.stats().decoded_ram_hits<=before.decoded_ram_hits{return 86;}
    if runtime.release_preview().is_err(){return 70;}
    0
}

pub fn run_recovery(log:&mut crate::probe_log::ProbeLog)->i32{
    // Independent generated journal fixture and controller.
    let dir=match test_directory(log,"recovery"){Ok(dir)=>dir,Err(code)=>return code};
    let Ok(mut c)=Controller::new(Settings::default(),SourceCatalog::new(1),None)else{return 62;};
    // Generated private restart evidence only; never submit an OS install.
    if log.record(format_args!("BEGIN private recovery (synthetic only)")).is_err(){return 96;}
    let journal=dir.0.join("install-hint");
    let Ok(title)=ApplicationId::new("PPSA12345")else{return 87;};
    if let Err(e)=InstallHint::new(title).save(&journal){if log.record(format_args!("Recovery save failed: {e} kind={:?} errno={:?}",e.kind(),e.raw_os_error())).is_err(){return 96;}return 88;}
    let mut recovered=ApplicationRuntime::<_,u8>::new(UnavailableService);
    if recovered.enable_install_recovery(&mut c,journal.clone()).is_err(){return 89;}
    let Some(status)=recovered.status().installation else{return 90;};
    if status.request_accepted||!c.maintenance_blocked(){return 91;}
    if !matches!(recovered.poll_installation(&mut c,status.generation,|_|Ok(InstallationEvidence::NotInstallingPresent)),Ok(s) if !s.settled){return 92;}
    if !journal.is_file()||!c.maintenance_blocked(){return 93;}
    if !matches!(recovered.reconcile_installation(&mut c,status.generation,|_|Ok(Some(InstallationEvidence::NotInstallingPresent))),Ok(true)){return 94;}
    if journal.exists()||c.maintenance_blocked(){return 95;}
    #[cfg(not(target_os="freebsd"))]
    println!("Private installation recovery smoke: PASS (synthetic terminal evidence)");
    if log.record(format_args!("END private recovery PASS (synthetic terminal evidence)")).is_err(){return 96;}
    0
}

fn generated_case(log:&mut crate::probe_log::ProbeLog,name:&str,ok:bool,failed:&mut usize)->io::Result<()>{
    if !ok{*failed+=1;}
    log.record(format_args!("CASE {name} {}",if ok{"PASS"}else{"FAIL"}))
}
pub fn run_archive_matrix(log:&mut crate::probe_log::ProbeLog)->i32{
    use monkey_engine_core::{disk_cache::key,storage::{CopyMode,CopyEndpoint},
        offline_archive::{audit_archive,AuditMode}};
    use std::collections::BTreeMap;
    let dir=match test_directory(log,"archive-matrix"){Ok(d)=>d,Err(code)=>return code};
    let mut failed=0;
    let result=(||->io::Result<()>{
        let index=fixture(&dir.0)?;
        let original=fs::read(&index)?;
        let volume=fs::read(dir.0.join("vol.bin"))?;
        let a=dir.0.join("replica-a");let b=dir.0.join("replica-b");
        create_file(&a,&volume)?;create_file(&b,&volume)?;
        for mode in [AuditMode::Structure,AuditMode::Decode]{
            generated_case(log,&format!("archive/audit/{mode:?}"),
                audit_archive(&index,mode).is_ok_and(|r|r.summary.files==1&&r.referenced_logical_bytes==8192),&mut failed)?;
        }
        let settings=Settings::default();
        for (copies,mode) in [(0,CopyMode::Single),(1,CopyMode::Dual),(2,CopyMode::MultiSource)]{
            log.record(format_args!("BEGIN archive mode {mode:?}"))?;
            let prepared=(||->io::Result<(ArchiveSession,Controller<'static>)>{
                let mut session=ArchiveSession::open(&index)?;
                let summary=session.prepare_catalogue(64,64)?;
                if summary.files!=1{return Err(io::Error::other("catalogue count"));}
                let id=session.select(0,64)?.layout.as_ref().and_then(|v|v.volumes.first())
                    .ok_or_else(||io::Error::other("fixture volume missing"))?.id;
                let expected=BTreeMap::from([(id,key(&volume))]);
                let replicas=[a.clone(),b.clone()].into_iter().take(copies).map(CopyEndpoint::Local).collect();
                let extra=BTreeMap::from([(id,replicas)]);
                let actual=session.initialize_selected(&expected,&extra,settings,64).map_err(io::Error::other)?;
                if actual!=mode{return Err(io::Error::other(format!("mode mismatch: {actual:?}")));}
                let mut c=Controller::new(settings,SourceCatalog::new(1),None).map_err(io::Error::other)?;
                c.enable_ram_tiers(2*1024*1024,2*1024*1024).map_err(io::Error::other)?;
                Ok((session,c))
            })();
            match prepared{
                Ok((mut session,mut c))=>{
                    generated_case(log,&format!("archive/{mode:?}/prepare"),true,&mut failed)?;
                    for pressure in [false,true]{
                        for (offset,n) in [(0,1),(0,8192),(31,128),(4095,2),(4096,4096),(8191,1)]{
                            generated_case(log,&format!("archive/{mode:?}/{pressure}/{offset}/{n}"),
                                session.read_selected(&mut c,offset,n,pressure).is_ok_and(|v|v.len()==n&&v.iter().all(|&x|x==42)),&mut failed)?;
                        }
                    }
                    generated_case(log,&format!("archive/{mode:?}/range-reject"),
                        session.read_selected(&mut c,8192,1,false).is_err(),&mut failed)?;
                    generated_case(log,&format!("archive/{mode:?}/recovery"),
                        session.read_selected(&mut c,0,32,false).is_ok_and(|v|v==vec![42;32]),&mut failed)?;
                    log.record(format_args!("ARCHIVE {mode:?} source_reads={} decoded_hits={}",c.stats().source_reads,c.stats().decoded_ram_hits))?;
                }
                Err(e)=>{
                    log.record(format_args!("Archive {mode:?} prepare failed: {e}"))?;
                    generated_case(log,&format!("archive/{mode:?}/prepare"),false,&mut failed)?;
                    log.record(format_args!("ARCHIVE {mode:?} remaining 14 cases skipped"))?;
                }
            }
        }
        generated_case(log,"archive/source-unchanged",fs::read(&index)?==original&&
            fs::read(dir.0.join("vol.bin"))?==volume&&fs::read(&a)?==volume&&fs::read(&b)?==volume,&mut failed)?;
        Ok(())
    })();
    match result{
        Ok(())=>if failed==0{0}else{100},
        Err(e)=>if log.record(format_args!("Archive matrix incomplete: {e}")).is_err(){96}else{101},
    }
}

pub fn run_persistence(log:&mut crate::probe_log::ProbeLog)->i32{
    use monkey_engine_core::{disk_cache::{key,DiskCache},learning::Learning,
        title_profiles::{Profile,Profiles},storage::{FileSource,ReadSource}};
    let dir=match test_directory(log,"persistence"){Ok(d)=>d,Err(code)=>return code};
    let mut failed=0;
    let settings_path=dir.0.join("manifest");
    let learning_path=dir.0.join("vol.bin");
    let profiles_path=dir.0.join("install-hint");
    let cache_dir=dir.0.join("cache");
    let bytes=vec![42;4096];let k=key(&bytes);
    let name:String=k.iter().map(|b|format!("{b:02x}")).collect();
    let result=(||->io::Result<()>{
        let settings=Settings::default();
        let settings_result=(||->io::Result<bool>{
            settings.create(&settings_path)?;
            if Settings::load(&settings_path)?!=settings{return Ok(false);}
            let next=Settings{initial_workers:1,..settings};
            next.save(&settings_path)?;
            Ok(Settings::load(&settings_path)?==next)
        })();
        if let Err(ref e)=settings_result{log.record(format_args!("Persistence settings: {e}"))?;}
        generated_case(log,"persistence/settings",settings_result.is_ok_and(|v|v),&mut failed)?;
        let lr=(||->io::Result<bool>{
            let mut l=Learning::new(64,100);
            for _ in 0..4{l.observe(k,200);}
            l.observe_title_block(k,0,true,200);l.save_state(&learning_path)?;
            let again=Learning::open_profile(&learning_path,64,100)?;
            Ok(again.evidence(&k).is_some_and(|e|e.reads==4&&e.slow_reads==4)&&again.repeated_wait(&k))
        })();
        if let Err(ref e)=lr{log.record(format_args!("Persistence learning: {e}"))?;}
        generated_case(log,"persistence/learning",lr.is_ok_and(|v|v),&mut failed)?;
        let pr=(||->io::Result<bool>{
            let mut profiles=Profiles::default();let p=Profile([true,false,true,false,true,false,true]);
            profiles.set("PPSA12345",p)?;profiles.set_playgo("PPSA12345",false)?;
            profiles.save(&profiles_path)?;
            let restored=Profiles::load(&profiles_path)?;
            Ok(restored.get("PPSA12345")?==Some(p)&&!restored.playgo("PPSA12345")?&&restored.playgo("PPSA12346")?)
        })();
        if let Err(ref e)=pr{log.record(format_args!("Persistence profiles: {e}"))?;}
        generated_case(log,"persistence/profiles",pr.is_ok_and(|v|v),&mut failed)?;
        let cr=(||->io::Result<bool>{
            fs::create_dir(&cache_dir)?;
            let mut c=DiskCache::open(&cache_dir,8192,4096,8192)?;
            if !c.store(&k,&bytes)?||c.store(&k,&bytes)?||c.read(&k)?!=Some(bytes.clone())||c.store(&[0;32],&bytes).is_ok(){return Ok(false);}
            drop(c);
            let reopened=DiskCache::open(&cache_dir,8192,4096,8192)?;
            if reopened.location_count()!=1||reopened.read(&k)?!=Some(bytes.clone()){return Ok(false);}
            let mut f=FileSource::open(&cache_dir.join(&name))?;
            let mut out=[0u8;32];f.read_exact_at(17,&mut out)?;
            Ok(f.len()==4096&&out==[42;32]&&f.sha256()?==k)
        })();
        if let Err(ref e)=cr{log.record(format_args!("Persistence disk cache: {e}"))?;}
        generated_case(log,"persistence/disk-cache",cr.is_ok_and(|v|v),&mut failed)?;
        Ok(())
    })();
    // Only the known payload in our newly created fixture directory.
    let _=fs::remove_file(cache_dir.join(name));let _=fs::remove_dir(&cache_dir);
    match result{
        Ok(())=>if failed==0{0}else{100},
        Err(e)=>if log.record(format_args!("Persistence matrix incomplete: {e}")).is_err(){96}else{101},
    }
}

pub fn run_performance(log:&mut crate::probe_log::ProbeLog)->i32{
    use monkey_engine_core::{controller::Request,decoder::Codec,disk_cache::key,
        source_catalog::SourceKind,storage::FileSource};
    let dir=match test_directory(log,"performance"){Ok(d)=>d,Err(code)=>return code};
    let result=(||->io::Result<()>{
        use std::{hint::black_box,time::Instant};
        let size=262144usize;
        let blocks=16usize;
        let mut state=0x5a17_3b29u32;
        let mut original=Vec::new();
        let mut packed=Vec::new();
        let mut requests=Vec::new();
        for b in 0..blocks{
            let raw:Vec<u8>=(0..size).map(|i|{
                state^=state<<13;state^=state>>17;state^=state<<5;
                if i%4096<3072{((i+b)%251)as u8}else{state as u8}
            }).collect();
            let frame=zstd::bulk::compress(&raw,3)?;
            requests.push(Request{offset:packed.len()as u64,packed_len:frame.len(),
                decoded_len:size,codec:Codec::Zstd,packed_sha256:key(&frame),decoded_sha256:key(&raw)});
            packed.extend_from_slice(&frame);original.push(raw);
        }
        let path=dir.0.join("vol.bin");
        create_file(&path,&packed)?;
        let mut catalogue=SourceCatalog::new(1);
        catalogue.register("sample".into(),SourceKind::Local,FileSource::open(&path)?)?;
        let mut c=Controller::new(Settings::default(),catalogue,None).map_err(io::Error::other)?;
        let check=|v:&[std::sync::Arc<Vec<u8>>]|v.len()==original.len()&&v.iter().zip(&original).all(|(a,b)|a.as_slice()==b.as_slice());
        for mode in ["uncached","packed-ram","decoded-ram"]{
            match mode{
                "packed-ram"=>c.enable_ram_tiers(16*1024*1024,0).map_err(io::Error::other)?,
                "decoded-ram"=>c.enable_ram_tiers(16*1024*1024,32*1024*1024).map_err(io::Error::other)?,
                _=>(),
            }
            c.clear_ram();
            let warm=c.read_batch("sample",&requests,false).map_err(io::Error::other)?;
            if !check(&warm){return Err(io::Error::other("controller warmup mismatch"));}
            let before=c.stats();
            let mut samples=[0.0;7];
            for t in &mut samples{
                let mut elapsed=0.0;
                for _ in 0..4{
                    let start=Instant::now();
                    let out=c.read_batch("sample",&requests,false).map_err(io::Error::other)?;
                    elapsed+=start.elapsed().as_secs_f64();
                    if !check(&out){return Err(io::Error::other("controller output mismatch"));}
                    black_box(&out);
                }
                *t=elapsed;
            }
            let after=c.stats();
            log.record(format_args!("PERF controller/{mode} source_reads={} source_bytes={} packed_hits={} decoded_hits={}",
                after.source_reads-before.source_reads,after.source_bytes-before.source_bytes,
                after.packed_ram_hits-before.packed_ram_hits,after.decoded_ram_hits-before.decoded_ram_hits))?;
            crate::extended_probe::perf_report(log,&format!("controller/{mode}"),size*blocks*4,&mut samples)?;
        }
        Ok(())
    })();
    match result{
        Ok(())=>0,
        Err(e)=>if log.record(format_args!("PERF controller incomplete: {e}")).is_err(){96}else{104},
    }
}
