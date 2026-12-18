// SPDX-License-Identifier: GPL-3.0-or-later
//! Management application entry; one existing owner and Controller.
//! Standard OS requests are connected; native inventory gates them.
use crate::{application_owner::NativeApplication,native_observe::ProcessActivity};
use monkey_engine_core::{controller::Controller,offline_archive::ArchiveSession,
    settings::Settings,source_catalog::SourceCatalog};
use std::{fs,io::{self,Read},net::SocketAddrV4,path::{Path,PathBuf},time::{Duration,Instant}};

#[cfg(any(test,target_os="freebsd"))]
#[path="media_tile.rs"]
mod media_tile;

const MAX_CONFIG:u64=8192;
fn invalid()->io::Error{io::Error::new(io::ErrorKind::InvalidInput,"invalid management configuration")}
struct Config{address:SocketAddrV4,duration:Option<Duration>,roots:Vec<PathBuf>,idle_ssd:bool}
impl Config{
    fn parse(input:&str)->io::Result<Self>{
        let mut lines=input.lines();
        let legacy=match lines.next(){Some("MONKEY-MANAGEMENT-1")=>true,Some("MONKEY-MANAGEMENT-2")=>false,_=>return Err(invalid())};
        let address:SocketAddrV4=lines.next().ok_or_else(invalid)?.parse().map_err(|_|invalid())?;
        let ip=address.ip();
        if !(ip.is_private()||ip.is_loopback()||ip.is_link_local())||address.port()==0{return Err(invalid());}
        // Existing v1 configuration remains usable; its obsolete credential is ignored.
        if legacy{lines.next().ok_or_else(invalid)?;}
        let seconds:u64=lines.next().ok_or_else(invalid)?.parse().map_err(|_|invalid())?;
        if seconds!=0&&!(10..=1800).contains(&seconds){return Err(invalid());}
        // Optional v2 directive immediately before the absolute library roots.
        let mut lines=lines.peekable();
        let idle_ssd=!legacy&&lines.peek().copied()==Some("ssd-assistance=idle");
        if idle_ssd{lines.next();}
        let roots:Vec<PathBuf>=lines.map(PathBuf::from).collect();
        if roots.len()>16||roots.iter().any(|p|!p.is_absolute()||p==Path::new("/")){return Err(invalid());}
        Ok(Self{address,duration:(seconds!=0).then(||Duration::from_secs(seconds)),roots,idle_ssd})
    }
    fn load(path:&Path)->io::Result<Self>{
        let m=fs::symlink_metadata(path)?;
        if !m.is_file()||m.len()>MAX_CONFIG{return Err(invalid());}
        let file=fs::File::open(path)?;
        let opened=file.metadata()?;
        if !opened.is_file()||opened.len()!=m.len(){return Err(invalid());}
        let mut input=String::new();
        (&file).take(MAX_CONFIG+1).read_to_string(&mut input)?;
        if input.len() as u64!=opened.len()||file.metadata()?.len()!=opened.len(){return Err(invalid());}
        Self::parse(&input)
    }
}
fn private_root(root:&Path)->io::Result<()>{
    use std::os::unix::fs::{DirBuilderExt,PermissionsExt};
    match fs::DirBuilder::new().mode(0o700).create(root){
        Ok(())=>{},
        Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>{},
        Err(e)=>return Err(e),
    }
    let m=fs::symlink_metadata(root)?;
    if !m.is_dir()||m.permissions().mode()&0o077!=0{return Err(invalid());}
    Ok(())
}
// Hold the private cache lock until the controller and all its readers exit.
// Only a new namespace may receive a fresh write allowance.
fn cached_controller(root: &Path, idle_ssd: bool) -> io::Result<(Controller<'static>, fs::File)> {
    use monkey_engine_core::{budget_ledger::BudgetLedger,disk_cache::DiskCache,layered_cache::LayeredCache};
    use std::os::unix::fs::DirBuilderExt;
    let dir = root.join("block-cache-v1");
    let fresh = match fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => true,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
        Err(e) => return Err(e),
    };
    private_root(&dir)?;
    let owner = fs::File::open(&dir)?;
    owner.try_lock().map_err(io::Error::from)?;
    let settings = Settings { local_writes_allowed: idle_ssd, ..Settings::default() };
    let journal = dir.join("write-budget");
    let ledger = if fresh {
        let ledger = BudgetLedger::create(&journal, settings.write_budget)?;
        owner.sync_all()?;
        ledger
    } else {
        BudgetLedger::open(&journal)?
    };
    let disk = DiskCache::open(&dir.join("blocks"), settings.disk_bytes,
        settings.max_block_bytes, settings.write_budget)?;
    // Reserve the existing RAM allowance for the per-title session.
    let cache = LayeredCache::new(disk, 0, settings.memory_entries);
    let mut controller = Controller::new(settings, SourceCatalog::new(1), Some((cache, ledger)))
        .map_err(io::Error::other)?;
    controller.attach_title_cache_directory(&dir.join("titles")).map_err(io::Error::other)?;
    Ok((controller, owner))
}

fn serve(config:Config,root:&Path)->io::Result<()>{
    private_root(root)?;
    // Empty optional storage is valid. Never overwrite user files or block startup.
    if let Err(e)=private_root(&root.join("plugins")){
        eprintln!("Optional plugin storage offline: {e}");
    }
    let (mut controller, _cache_owner) = match cached_controller(root, config.idle_ssd) {
        Ok((controller, owner)) => (controller, Some(owner)),
        Err(error) => {
            eprintln!("Private block cache offline: {error}");
            (Controller::new(Settings::default(), SourceCatalog::new(1), None).map_err(io::Error::other)?, None)
        }
    };
    #[cfg(target_os = "freebsd")]
    let mut app = {
        use crate::native_actions::Ps5HomeService;
        NativeApplication::<_, ArchiveSession, Ps5HomeService>::with_home_service(
            ProcessActivity::default(), Ps5HomeService::default(), &mut controller,
            root.join("home-hint.v1"), Ps5HomeService::resolve,
        )?
    };
    #[cfg(not(target_os = "freebsd"))]
    let mut app=NativeApplication::<_,ArchiveSession>::new(ProcessActivity::default(),&mut controller)?;
    let bound=app.start_network_web(root,root,config.address)?;
    app.enable_install_recovery(&mut controller,root.join("install-hint.v1"))?;
    app.bind_web_library_roots(config.roots)?;
    let mut reader=match crate::application_owner::reader_socket::ReaderSocket::configured(root){
        Ok(socket)=>socket,
        Err(e)=>{eprintln!("Local reader offline: {e}");None}
    };
    app.reader_socket_ready=reader.is_some();
    if reader.is_some(){println!("Local reader socket ready");}
    let mode=if config.duration.is_some(){"bounded session"}else{"continuous session"};
    println!("Monkey management ready: {bound}; Monkey Mount {}; {mode}; standard native actions require confirmed idle",monkey_engine_core::product_version());
    #[cfg(target_os="freebsd")]
    let mut media_pending=match app.enable_media_listener(bound){
        Ok(())=>true,
        Err(e)=>{eprintln!("Media listener unavailable: {e}");false}
    };
    let start=Instant::now();
    let reason=loop{
        if app.can_stop_management()&&config.duration.is_some_and(|duration|start.elapsed()>=duration){
            break "session deadline";
        }
        app.poll_network_event_loop(&mut controller)?;
        #[cfg(target_os="freebsd")]
        if media_pending&&!app.management_stop_requested()&&app.standard_actions_available(&controller){
            media_pending=false;
            match media_tile::register(root,bound.port()){
                Ok(status)=>println!("Monkey Mount 5 Media shortcut: {status}"),
                Err(e)=>eprintln!("Media shortcut unavailable: {e}"),
            }
        }
        // The HTTP response has been sent and the service is back with its owner.
        if app.management_stop_requested()&&app.can_stop_management(){
            break "operator request";
        }
        let progress=if let Some(socket)=reader.as_mut(){
            match socket.poll(&mut app,&mut controller){
                Ok(progress)=>progress,
                Err(e)=>{eprintln!("Local reader offline: {e}");reader=None;app.reader_socket_ready=false;false}
            }
        }else{false};
        if !progress{std::thread::sleep(Duration::from_millis(if reader.is_some(){2}else{25}));}
    };
    println!("Monkey management stopping: {reason}");
    app.stop_network_web()?;
    app.disconnect(&mut controller)?;
    println!("Monkey management stopped normally");
    Ok(())
}
pub fn native_main()->i32{
    match Config::load(Path::new("/data/monkey-management.conf"))
        .and_then(|c|serve(c,Path::new("/data/monkey-management-v1"))){
        Ok(())=>0,
        Err(e)=>{eprintln!("Monkey management failed: kind={:?} errno={:?}",e.kind(),e.raw_os_error());1}
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn private_cache_reopens_without_resetting_a_damaged_budget() {
        let root = std::env::temp_dir().join(format!("mm5-cache-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        private_root(&root).unwrap();
        {
            let (controller, _owner) = cached_controller(&root, false).unwrap();
            assert_eq!(controller.title_cache_usage(), Some((0, 0)));
            assert_eq!(controller.remaining_write_budget(), Some(Settings::default().write_budget));
            assert!(cached_controller(&root, false).is_err());
        }
        {
            let (controller,_owner)=cached_controller(&root,true).unwrap();
            assert!(controller.current_settings().local_writes_allowed);
        }
        let journal = root.join("block-cache-v1/write-budget");
        fs::write(&journal, b"broken").unwrap();
        assert!(cached_controller(&root, false).is_err());
        assert_eq!(fs::read(journal).unwrap(), b"broken");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn management_config_requires_explicit_private_address_and_valid_session(){
        let valid="MONKEY-MANAGEMENT-2\n192.168.1.2:18765\n60\n/mnt/usb0\n".to_owned();
        let c=Config::parse(&valid).unwrap();
        assert_eq!(c.duration,Some(Duration::from_secs(60)));
        assert!(!c.idle_ssd);
        let opt=Config::parse(&valid.replace("/mnt/usb0","ssd-assistance=idle\n/mnt/usb0")).unwrap();
        assert!(opt.idle_ssd);
        assert_eq!(opt.roots,c.roots);
        assert!(Config::parse(&valid.replace("/mnt/usb0","ssd-assistance=always")).is_err());
        assert_eq!(Config::parse(&valid.replace("\n60\n","\n0\n")).unwrap().duration,None);
        assert!(Config::parse(&valid.replace("\n60\n","\n9\n")).is_err());
        assert_eq!(c.roots,vec![PathBuf::from("/mnt/usb0")]);
        assert!(Config::parse(&valid.replace("192.168.1.2","0.0.0.0")).is_err());
        assert!(Config::parse(&valid.replace("192.168.1.2","8.8.8.8")).is_err());
        assert!(Config::parse(&valid.replace(":18765",":0")).is_err());
        assert!(Config::parse(&valid.replace("\n60\n","\ninvalid\n")).is_err());
        let legacy="MONKEY-MANAGEMENT-1\n192.168.1.2:18765\nobsolete\n60\n/mnt/usb0\n";
        assert_eq!(Config::parse(legacy).unwrap().duration,Some(Duration::from_secs(60)));
        assert!(Config::parse(&valid.replace("\n60\n","\n1801\n")).is_err());
        assert!(Config::parse(&valid.replace("/mnt/usb0","/")).is_err());
    }
}
