// SPDX-License-Identifier: GPL-3.0-or-later
//! WSL/Linux host regression of the actual native Rust boundary.
//! Every FFI symbol below is a synthetic stub; no console is contacted.
#![cfg(target_os = "linux")]

#[allow(dead_code)]
#[path = "../platform/ps5/native_actions.rs"]
mod native_actions;
#[allow(dead_code)]
#[path = "../platform/ps5/native_observe.rs"]
mod native_observe;
#[allow(dead_code)]
#[path = "../platform/ps5/application_owner.rs"]
mod application_owner;
#[allow(dead_code)]
#[path = "../platform/ps5/management_entry.rs"]
mod management_entry;

use monkey_engine_core::{
    application_runtime::{InstallationEvidence, LaunchOutcome},
    controller::Controller,
    guard::NativeActivity,
    home_lifecycle::{ApplicationId, State},
    library_inventory::Limits,
    library_manager::Library,
    platform::ActivityProvider,
    settings::Settings,
    source_catalog::SourceCatalog,
};
use std::{
    ffi::c_char,
    fs, io,
    path::PathBuf,
    sync::atomic::{AtomicI32, AtomicUsize, Ordering},
};

// The HTTP owner and package tests call the same synthetic native symbols.
static NATIVE_FIXTURE: std::sync::Mutex<()> = std::sync::Mutex::new(());
static INSTALL_EVIDENCE: AtomicI32 = AtomicI32::new(-1);
static ACTIVITY_FAIL: AtomicI32 = AtomicI32::new(0);
static ACCEPT_REQUESTS: AtomicI32 = AtomicI32::new(0);
static FOREGROUND: AtomicI32 = AtomicI32::new(0);
static MUTATIONS: AtomicUsize = AtomicUsize::new(0);
static INSTALL_QUERIES: AtomicUsize = AtomicUsize::new(0);

#[no_mangle]
extern "C" fn monkey_ps5_foreground_app_id() -> i32 {
    FOREGROUND.load(Ordering::Relaxed)
}
#[no_mangle]
extern "C" fn monkey_ps5_game_inventory(_: *const i32, _: u32, _: *mut i32, _: u32, _: *mut u32) -> i32 {
    -1
}
#[no_mangle]
extern "C" fn monkey_ps5_foreground_title(id: i32, dst: *mut u8, size: u32) -> i32 {
    if !matches!(id, 9001|9002)||size!=10||dst.is_null(){return 0;}
    let title=if id==9001{b"PPSA12345\0"}else{b"PPSA54321\0"};
    // SAFETY: the test adapter supplies a ten-byte writable title buffer.
    unsafe{std::ptr::copy_nonoverlapping(title.as_ptr(),dst,10);}
    1
}
#[no_mangle]
extern "C" fn monkey_ps5_install_evidence(_: *const u8, _: u32, _: *mut i32) -> i32 {
    INSTALL_QUERIES.fetch_add(1, Ordering::Relaxed);
    INSTALL_EVIDENCE.load(Ordering::Relaxed)
}
#[no_mangle]
extern "C" fn monkey_ps5_usb_mount_identity(
    _: u32,
    _: *mut u8,
    _: u32,
    _: *mut u8,
    _: u32,
) -> i32 {
    -1
}
#[no_mangle]
extern "C" fn monkey_ps5_request_standard_install(
    _: *const c_char,
    _: *const u8,
    _: u32,
    attempted: *mut i32,
) -> i32 {
    mock_request(attempted)
}
#[no_mangle]
extern "C" fn monkey_ps5_request_standard_launch(_: *const u8, _: u32, attempted: *mut i32) -> i32 {
    mock_request(attempted)
}

fn mock_request(attempted: *mut i32) -> i32 {
    MUTATIONS.fetch_add(1, Ordering::Relaxed);
    if ACCEPT_REQUESTS.load(Ordering::Relaxed) == 1 && !attempted.is_null() {
        // SAFETY: the test-only FFI caller supplies a writable scalar.
        unsafe { *attempted = 1 };
        0
    } else {
        -1
    }
}
#[no_mangle]
extern "C" fn monkey_ps5_request_standard_eject(_: u32, _: *const u8, _: *const u8, _: u32) -> i32 {
    MUTATIONS.fetch_add(1, Ordering::Relaxed);
    -1
}

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn native_boundary_package_flow_and_partial_observation() {
    let _fixture = NATIVE_FIXTURE.lock().unwrap();
    MUTATIONS.store(0,Ordering::Relaxed);
    ACCEPT_REQUESTS.store(0,Ordering::Relaxed);
    INSTALL_QUERIES.store(0, Ordering::Relaxed);
    INSTALL_EVIDENCE.store(-1, Ordering::Relaxed);
    let dir = Temp(std::env::temp_dir().join(format!(
        "monkey-native-boundary-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )));
    fs::create_dir(&dir.0).unwrap();
    // Header fixtures only, not executable or installable packages.
    let mut bytes = vec![0u8; 0x164 + 16];
    bytes[..4].copy_from_slice(b"\x7fFIH");
    bytes[0x58..0x60].copy_from_slice(&0x100u64.to_le_bytes());
    bytes[0x100..0x104].copy_from_slice(b"\x7fCNT");
    let id = b"EP0000-PPSA12345_00-TEST000000000000";
    bytes[0x140..0x140 + id.len()].copy_from_slice(id);
    for extension in ["pkg", "fpkg"] {
        fs::write(dir.0.join(format!("sample.{extension}")), &bytes).unwrap();
    }
    let mut library = Library::open(
        vec![dir.0.clone()],
        Limits {
            max_depth: 1,
            max_entries: 16,
        },
    )
    .unwrap();
    let mut controller = Controller::new(Settings::default(), SourceCatalog::new(1), None).unwrap();
    let mut app = application_owner::NativeApplication::<_, u8>::new(
        native_observe::ForegroundOnly::default(), &mut controller,
    ).unwrap();
    let journal = dir.0.join("install-hint");
    app
        .enable_install_recovery(&mut controller, journal.clone())
        .unwrap();
    let title = ApplicationId::new("PPSA12345").unwrap();

    for (foreground, expected) in [(0, NativeActivity::Unknown), (42, NativeActivity::Running), (0, NativeActivity::Unknown)] {
        FOREGROUND.store(foreground, Ordering::Relaxed);
        app.tick(&mut controller).unwrap();
        assert_eq!(controller.native_activity(), expected);
        assert!(controller.maintenance_blocked());
        assert_eq!(app.status().home.state, State::Unavailable);
        let error = app.request_home_registration(&mut controller, &title).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert_eq!(app.request_home_launch(&mut controller, &title).unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert_eq!(app.status().home.state, State::Unavailable);
        for extension in ["pkg", "fpkg"] {
            let path = dir.0.join(format!("sample.{extension}"));
            library.select(&path).unwrap();
            let candidate = library
                .packages(16)
                .unwrap()
                .into_iter()
                .find(|p| p.path == path)
                .unwrap();
            assert!(candidate.metadata.is_some());
            let err = app.request_package(
                &mut controller,
                &library,
                library.generation(),
                &candidate,
            )
            .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
            assert_eq!(fs::read(path).unwrap(), bytes);
        }
        let err = app.request_installed_launch(&mut controller, &title)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert!(app.status().installation.is_none());
        assert!(app.status().external_launch.is_none());
        assert!(!journal.exists());
    }
    app.disconnect(&mut controller).unwrap();
    assert!(controller.maintenance_blocked());
    assert_eq!(MUTATIONS.load(Ordering::Relaxed), 0);
    assert_eq!(INSTALL_QUERIES.load(Ordering::Relaxed), 0);

    {
        use monkey_engine_core::home_lifecycle::HomeService;
        let mut service = native_actions::Ps5HomeService::default();
        let id = ApplicationId::new("PPSA12345").unwrap();
        assert!(service.available());
        assert!(!service.archive_attachment_available());
        assert!(service.register(&id).is_err());
        assert_eq!(service.unregister(&id).unwrap_err().kind(), io::ErrorKind::Unsupported);
        for evidence in [-1, 2] {
            INSTALL_EVIDENCE.store(evidence, Ordering::Relaxed);
            assert!(service.is_registered(&id).is_err());
        }
        INSTALL_EVIDENCE.store(0, Ordering::Relaxed);
        assert!(!service.is_registered(&id).unwrap());
        assert!(service.request_launch(&id).is_err());
        INSTALL_EVIDENCE.store(1, Ordering::Relaxed);
        assert_eq!(native_actions::Ps5HomeService::resolve(&id).unwrap(), Some(id));
        INSTALL_EVIDENCE.store(-1, Ordering::Relaxed);
        assert_eq!(MUTATIONS.load(Ordering::Relaxed), 0);
    }

    // Test-only complete activity provider. Never use this on a console.
    struct SyntheticIdle;
    impl ActivityProvider for SyntheticIdle {
        fn complete_activity(&mut self) -> io::Result<NativeActivity> {
            if ACTIVITY_FAIL.load(Ordering::Relaxed) != 0 {
                return Err(io::Error::other("synthetic activity failure"));
            }
            Ok(NativeActivity::Idle)
        }
    }

    ACCEPT_REQUESTS.store(1, Ordering::Relaxed);
    for extension in ["pkg", "fpkg"] {
        let path = dir.0.join(format!("sample.{extension}"));
        library.select(&path).unwrap();
        let candidate = library
            .packages(16)
            .unwrap()
            .into_iter()
            .find(|p| p.path == path)
            .unwrap();
        let mut controller =
            Controller::new(Settings::default(), SourceCatalog::new(1), None).unwrap();
        let mut app =
            application_owner::NativeApplication::<_, u8>::new(SyntheticIdle, &mut controller)
                .unwrap();
        app.enable_install_recovery(&mut controller, journal.clone()).unwrap();
        INSTALL_EVIDENCE.store(0, Ordering::Relaxed);
        assert!(app.refresh_pending_installation(&mut controller).unwrap().is_none());
        let generation = app.request_package(
            &mut controller, &library, library.generation(), &candidate,
        ).unwrap();
        assert!(journal.is_file());
        assert!(controller.maintenance_blocked());
        assert!(app.request_installed_launch(&mut controller, &title).is_err());
        // Presence alone cannot settle a new request.
        INSTALL_EVIDENCE.store(1, Ordering::Relaxed);
        assert!(!app.refresh_pending_installation(&mut controller).unwrap().unwrap().settled);
        INSTALL_EVIDENCE.store(2, Ordering::Relaxed);
        ACTIVITY_FAIL.store(1, Ordering::Relaxed);
        let poll = app.poll_lifecycle(&mut controller);
        ACTIVITY_FAIL.store(0, Ordering::Relaxed);
        assert!(poll.activity_error.is_some());
        assert!(poll.installation_error.is_none());
        assert!(controller.maintenance_blocked());
        let active = poll.status.installation.unwrap();
        assert_eq!(active.generation, generation);
        assert!(matches!(active.evidence, InstallationEvidence::Installing { .. }));
        INSTALL_EVIDENCE.store(-1, Ordering::Relaxed);
        assert!(!app.refresh_pending_installation(&mut controller).unwrap().unwrap().settled);
        INSTALL_EVIDENCE.store(1, Ordering::Relaxed);
        let poll = app.poll_lifecycle(&mut controller);
        assert!(poll.activity_error.is_none());
        assert!(poll.installation_error.is_none());
        assert!(poll.status.installation.unwrap().settled);
        assert!(!journal.exists());
        assert_eq!(app.observe_package_title(&title).unwrap().installation,
                   InstallationEvidence::NotInstallingPresent);
        library.clear_selection();
        app.request_installed_launch(&mut controller, &title).unwrap();
        assert_eq!(app.status().external_launch.unwrap().outcome, LaunchOutcome::Accepted);
        assert!(controller.maintenance_blocked());
        assert_eq!(fs::read(path).unwrap(), bytes);
        app.disconnect(&mut controller).unwrap();
    }
    assert_eq!(MUTATIONS.load(Ordering::Relaxed), 4);

    // Independent in-process Home service fixture; the console adapter
    // remains a separate integration.
    #[derive(Default)]
    struct MockHome(bool);
    impl monkey_engine_core::home_lifecycle::HomeService for MockHome {
        fn available(&self) -> bool { true }
        fn is_registered(&mut self, _: &ApplicationId) -> io::Result<bool> { Ok(self.0) }
        fn register(&mut self, _: &ApplicationId) -> io::Result<()> { self.0 = true; Ok(()) }
        fn unregister(&mut self, _: &ApplicationId) -> io::Result<()> { self.0 = false; Ok(()) }
        fn request_launch(&mut self, _: &ApplicationId) -> io::Result<()> { Ok(()) }
    }
    let mut controller = Controller::new(Settings::default(), SourceCatalog::new(1), None).unwrap();
    let mut app = application_owner::NativeApplication::<_, u8, _>::with_home_service(
        SyntheticIdle, MockHome::default(), &mut controller,
        dir.0.join("home-hint"), |_| Ok(None),
    ).unwrap();
    INSTALL_EVIDENCE.store(1, Ordering::Relaxed);
    assert_eq!(app.request_home_registration(&mut controller, &title).unwrap().state, State::Registered);
    let other = ApplicationId::new("PPSA54321").unwrap();
    assert!(app.request_home_launch(&mut controller, &other).is_err());
    INSTALL_EVIDENCE.store(-1, Ordering::Relaxed);
    assert!(app.request_home_launch(&mut controller, &title).is_err());
    assert_eq!(app.status().home.state, State::Registered);
    INSTALL_EVIDENCE.store(1, Ordering::Relaxed);
    let generation = app.request_home_launch(&mut controller, &title).unwrap();
    assert_eq!(app.status().home.generation, generation);
    assert_eq!(app.status().home.state, State::LaunchRequested);
    assert!(controller.maintenance_blocked());
}

#[test]
fn native_network_maintenance_preserves_unknown_activity_veto(){
    use monkey_engine_core::{application_network::NetworkConfig,offline_archive::ArchiveSession,
        application_data::Selection,persistent_index::NetworkGenerations};
    // Independent provider; no global FFI fixture state is modified.
    struct Unknown;
    impl ActivityProvider for Unknown{
        fn complete_activity(&mut self)->io::Result<NativeActivity>{Ok(NativeActivity::Unknown)}
    }
    let dir=Temp(std::env::temp_dir().join(format!("monkey-native-network-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos())));
    fs::create_dir(&dir.0).unwrap();
    let maps=NetworkGenerations::open(&dir.0).unwrap();
    let pending=maps.indexes().join(".index-123-456.pending");
    fs::write(&pending,b"partial").unwrap();
    let mut c=Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap();
    let mut app=application_owner::NativeApplication::<_,ArchiveSession>::new(Unknown,&mut c).unwrap();
    app.configure_network(NetworkConfig{enabled:true,host:"127.0.0.1".into(),..Default::default()}).unwrap();
    assert_eq!(app.network_pending_cache(&mut c,&maps,false).unwrap(),(1,7));
    assert_eq!(app.network_pending_cache(&mut c,&maps,true).unwrap_err().kind(),io::ErrorKind::WouldBlock);
    assert_eq!(app.network_old_cache(&mut c,&maps,true).unwrap_err().kind(),io::ErrorKind::WouldBlock);
    assert!(pending.is_file());
    assert!(app.network_source_status().is_none());
    assert!(app.network_recover(&mut c,false).unwrap().is_none());
    let stale=Selection{generation:0,prepared_member:0,ordinal:0,length:16};
    assert!(!app.network_prefetch_step(&mut c,stale,0,16).unwrap());
    assert!(app.network_rebuild_cache(&mut c).is_err());
    assert!(!app.status().preview_open);
}

#[test]
fn native_network_web_serves_page_and_lan_settings_on_one_owner(){
    let _fixture = NATIVE_FIXTURE.lock().unwrap();
    INSTALL_EVIDENCE.store(-1, Ordering::Relaxed);
    use monkey_engine_core::offline_archive::ArchiveSession;
    use std::{io::{Read,Write},net::TcpStream,time::Duration};
    struct Unknown;
    impl ActivityProvider for Unknown{
        fn complete_activity(&mut self)->io::Result<NativeActivity>{Ok(NativeActivity::Unknown)}
    }
    let dir=Temp(std::env::temp_dir().join(format!("monkey-native-web-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos())));
    fs::create_dir(&dir.0).unwrap();
    let mut c=Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap();
    let mut app=application_owner::NativeApplication::<_,ArchiveSession>::new(Unknown,&mut c).unwrap();
    let address=app.start_network_web(&dir.0,&dir.0,"127.0.0.1:0".parse().unwrap()).unwrap();
    assert!(app.start_network_web(&dir.0,&dir.0,"127.0.0.1:0".parse().unwrap()).is_err());
    let sources=dir.0.join("sources");fs::create_dir(&sources).unwrap();
    let package=sources.join("sample.pkg");
    let mut bytes=vec![0u8;0x164+16];bytes[..4].copy_from_slice(b"\x7fFIH");
    bytes[0x58..0x60].copy_from_slice(&0x100u64.to_le_bytes());bytes[0x100..0x104].copy_from_slice(b"\x7fCNT");
    let id=b"EP0000-PPSA12345_00-TEST000000000000";bytes[0x140..0x140+id.len()].copy_from_slice(id);
    fs::write(&package,&bytes).unwrap();
    app.bind_web_library_roots(vec![sources]).unwrap();
    let install_hint=dir.0.join("install-hint.v1");
    app.enable_install_recovery(&mut c,install_hint.clone()).unwrap();
    let host=format!("Host: {address}\r\n");
    let same_origin=format!("{host}Origin: http://{address}\r\n");
    let cross_origin=format!("{host}Origin: http://untrusted.invalid\r\n");
    let cross_site=format!("{host}Sec-Fetch-Site: cross-site\r\n");
    let mut request=|method:&str,path:&str,headers:&str,body:&str|{
        let mut stream=TcpStream::connect(address).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut header=format!("{method} {path} HTTP/1.1\r\n{headers}");
        if method=="POST"{header.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n",body.len()));}
        header.push_str("\r\n");stream.write_all(header.as_bytes()).unwrap();stream.write_all(body.as_bytes()).unwrap();
        let (lifecycle,handled)=app.poll_network_event_loop(&mut c).unwrap();
        assert!(handled);assert!(!lifecycle.status.preview_open);assert!(c.maintenance_blocked());
        let mut response=String::new();stream.read_to_string(&mut response).unwrap();response
    };
    let page=request("GET","/",&host,"");assert!(page.starts_with("HTTP/1.1 200"));assert!(page.contains("bn-form"));assert!(!page.contains("network-token"));
    let script=request("GET","/network-page.js",&host,"");assert!(script.starts_with("HTTP/1.1 200"));assert!(script.contains("/api/banana-network/"));assert!(script.contains("run(initialize)"));
    assert!(request("GET","/api/banana-network/settings",&host,"").starts_with("HTTP/1.1 200"));
    assert!(request("GET","/api/banana-network/settings","Host: untrusted.invalid\r\n","").starts_with("HTTP/1.1 400"));
    assert!(request("GET","/api/banana-network/settings",&cross_site,"").starts_with("HTTP/1.1 403"));
    assert!(request("POST","/api/banana-network/settings",&cross_origin,r#"{"host":"untrusted.invalid"}"#).starts_with("HTTP/1.1 403"));
    assert!(request("POST","/api/banana-network/settings",&same_origin,r#"{"host":"fileserver.local","enabled":true}"#).starts_with("HTTP/1.1 200"));
    assert!(request("POST","/api/banana-network/clear-old-cache",&host,r#"{"confirm":"clear-old-cache","preview":false}"#).starts_with("HTTP/1.1 409"));
    assert!(request("POST","/api/banana-network/install",&host,r#"{}"#).starts_with("HTTP/1.1 409"));
    let inventory=|response:String| -> serde_json::Value {
        assert!(response.starts_with("HTTP/1.1 200"));
        serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
    };
    assert!(request("POST","/api/banana-network/recover-reader",&same_origin,r#"{"reader_generation":987}"#).starts_with("HTTP/1.1 409"));
    for path in ["","../data","/etc","dir//file"]{
        let body=serde_json::json!({"reader_generation":987,"path":path,"after":null}).to_string();
        let reply=request("POST","/api/banana-network/reader-directory",&same_origin,&body);
        assert!(reply.starts_with("HTTP/1.1 409"));
        assert!(reply.contains(if path.is_empty(){"title reader not open"}else{"relative title directory required"}));
    }
    let missing_flag=request("POST","/api/banana-network/clear-old-cache",&same_origin,r#"{"confirm":"clear-old-cache"}"#);
    assert!(missing_flag.starts_with("HTTP/1.1 409"));
    assert!(missing_flag.contains("explicit cache preview flag required"));
    let events=inventory(request("GET","/api/banana-network/runtime-log",&host,""));
    assert_eq!(events["scope"],"management session");
    assert_eq!(events["recovery"]["state"],"idle");
    assert!(events["events"].as_array().unwrap().iter().any(|e|e["event"]=="recover-reader"&&e["ok"]==false));
    assert!(!events.to_string().contains("fileserver.local"));
    let before=inventory(request("GET","/api/banana-network/installed",&host,""));
    assert_eq!(before["available"],false);
    let catalogue=request("GET","/api/banana-network/library",&host,"");
    let (_,body)=catalogue.split_once("\r\n\r\n").unwrap();
    let local:serde_json::Value=serde_json::from_str(body).unwrap();
    let selected=local["items"].as_array().unwrap().iter().find(|r|r["title_id"]=="PPSA12345").unwrap();
    let check=serde_json::json!({"source":"local","generation":local["generation"],"source_key":selected["source_key"],"title_id":"PPSA12345"}).to_string();
    let checked=inventory(request("POST","/api/banana-network/check-package",&same_origin,&check));
    assert_eq!(checked["header"],"FIH");
    assert_eq!(checked["payload_verified"],false);
    fs::write(&package,b"changed").unwrap();
    assert!(request("POST","/api/banana-network/check-package",&same_origin,&check).starts_with("HTTP/1.1 409"));
    fs::write(&package,&bytes).unwrap();
    let install=serde_json::json!({"generation":local["generation"],"source_key":selected["source_key"],
        "title_id":"PPSA12345","confirm":"install-selected-package"}).to_string();
    let launch=serde_json::json!({"generation":local["generation"],"source":"local",
        "title_id":"PPSA12345","confirm":"launch-installed-title"}).to_string();
    assert!(request("POST","/api/banana-network/install",&same_origin,&install).starts_with("HTTP/1.1 409"));
    assert!(request("POST","/api/banana-network/launch",&same_origin,&launch).starts_with("HTTP/1.1 409"));
    assert!(request("GET","/api/banana-network/engine-status",&host,"").contains("\"install_recovery_ready\":true"));
    assert!(request("GET","/api/banana-network/engine-status",&host,"").contains("\"standard_actions_available\":false"));
    assert!(!install_hint.exists());
    assert_eq!(fs::read(&package).unwrap(),bytes);
    // A scanned local catalogue can be queried even with no LAN catalogue.
    let unknown=inventory(request("GET","/api/banana-network/installed",&host,""));
    assert_eq!(unknown["available"],true);
    assert_eq!(unknown["checked"],1);
    assert_eq!(unknown["unknown"],1);
    assert!(unknown["games"].as_array().unwrap().is_empty());
    INSTALL_EVIDENCE.store(1, Ordering::Relaxed);
    let present=inventory(request("GET","/api/banana-network/installed",&host,""));
    assert_eq!(present["games"][0]["title_id"],"PPSA12345");
    assert_eq!(present["games"][0]["local_candidates"],1);
    assert_eq!(present["games"][0]["network_candidates"],0);
    assert_eq!(present["games"][0]["home_visibility_verified"],false);
    assert_eq!(present["network_inventory_available"],false);
    INSTALL_EVIDENCE.store(-1, Ordering::Relaxed);
    assert!(request("GET","/api/banana-network/engine-status",&host,"").contains("\"management_stop_available\":true"));
    assert!(request("POST","/api/banana-network/management-stop",&cross_origin,r#"{"confirm":"stop-management"}"#).starts_with("HTTP/1.1 403"));
    assert!(request("POST","/api/banana-network/management-stop",&host,r#"{}"#).starts_with("HTTP/1.1 409"));
    let stopped=request("POST","/api/banana-network/management-stop",&same_origin,r#"{"confirm":"stop-management"}"#);
    assert!(stopped.starts_with("HTTP/1.1 200"));
    assert!(stopped.contains("\"state\":\"stopping\""));
    assert!(app.management_stop_requested());
    assert!(app.can_stop_management());
    assert!(app.status().installation.is_none());assert!(app.status().external_launch.is_none());
    assert!(dir.0.join("network-settings.v1.json").is_file());
    app.stop_network_web().unwrap();
    assert!(!app.management_stop_requested());
    app.start_network_web(&dir.0,&dir.0,"127.0.0.1:0".parse().unwrap()).unwrap();
    assert!(!app.management_stop_requested());
    assert_eq!(app.network_catalogue().config().host,"fileserver.local");
    app.stop_network_web().unwrap();
}

#[test]
fn native_owner_uses_shared_title_preferences(){
    use monkey_engine_core::{offline_archive::ArchiveSession,title_profiles::{Profile,Profiles}};
    struct Unknown;
    impl ActivityProvider for Unknown{
        fn complete_activity(&mut self)->io::Result<NativeActivity>{Ok(NativeActivity::Unknown)}
    }
    let dir=Temp(std::env::temp_dir().join(format!("monkey-profile-owner-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos())));
    fs::create_dir(&dir.0).unwrap();
    let mut c=Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap();
    let mut app=application_owner::NativeApplication::<_,ArchiveSession>::new(Unknown,&mut c).unwrap();
    app.bind_title_profiles(&dir.0).unwrap();
    assert_eq!(app.title_profile("PPSA12345").unwrap(),(Profile::default(),true));
    let mut profiles=Profiles::default();
    let p=Profile::parse("0001000").unwrap();
    profiles.set("PPSA12345",p).unwrap();profiles.set_playgo("PPSA12345",false).unwrap();
    assert!(!app.ssd_learning("PPSA12345").unwrap());
    profiles.set_ssd_learning("PPSA12345",true).unwrap();
    profiles.save(&dir.0.join("title-profiles")).unwrap();
    assert!(app.ssd_learning("PPSA12345").unwrap());
    assert!(!app.ssd_learning("CUSA12345").unwrap());
    assert_eq!(app.title_profile("PPSA12345").unwrap(),(p,false));
    assert_eq!(app.title_profile("CUSA12345").unwrap(),(Profile::default(),true));
    assert!(app.title_profile("../source").is_err());
    assert!(app.active_network_profile().is_none());
}

#[no_mangle]
extern "C" fn monkey_ps5_title_dir_available()->i32{1}
#[no_mangle]
extern "C" fn monkey_ps5_register_title_dir(_: *const c_char,_:*const u8,_:u32,attempted:*mut i32)->i32{
    mock_request(attempted)
}

#[path="support/zstd_fixture.rs"]
mod fixture;

#[test]
fn live_reader_lists_packed_and_loose_files_and_rejects_stale_pages(){
    use monkey_engine_core::{application_network::open_maps,offline_archive::ArchiveSession};
    use serde_json::json;
    use monkey_engine_core::{home_lifecycle::HomeService,title_mount::{Attachment,Presence}};
    let _fixture=NATIVE_FIXTURE.lock().unwrap();
    // Simulate an existing registration. A detach must leave it untouched.
    #[derive(Default)]
    struct ObservedHome(Option<Attachment>,usize);
    impl HomeService for ObservedHome{
        fn available(&self)->bool{true}
        fn is_registered(&mut self,id:&ApplicationId)->io::Result<bool>{Ok(id.as_str()=="PPSA12345")}
        fn register(&mut self,_:&ApplicationId)->io::Result<()>{panic!("already registered")}
        fn unregister(&mut self,_:&ApplicationId)->io::Result<()>{panic!("observed registration")}
        fn request_launch(&mut self,_:&ApplicationId)->io::Result<()>{panic!("unexpected launch")}
        fn request_archive_launch(&mut self,b:&Attachment)->io::Result<()>{
            assert_eq!(self.0.as_ref(),Some(b));Ok(())
        }
        fn archive_attachment_available(&self)->bool{true}
        fn observe_archive_attachment(&mut self,b:&Attachment)->io::Result<Presence>{
            Ok(match &self.0{None=>Presence::Absent,Some(x) if x==b=>Presence::Exact,_=>Presence::Foreign})
        }
        fn attach_archive(&mut self,b:&Attachment)->io::Result<()>{self.0=Some(b.clone());Ok(())}
        fn detach_archive(&mut self,b:&Attachment)->io::Result<()>{
            assert_eq!(self.0.as_ref(),Some(b));
            self.1+=1;
            if self.1==2{return Err(io::Error::other("provider still attached"));}
            self.0=None;
            if self.1==3{return Err(io::Error::other("lost detach reply"));}
            Ok(())
        }
    }
    struct Idle;
    impl ActivityProvider for Idle{
        fn complete_activity(&mut self)->io::Result<NativeActivity>{Ok(match FOREGROUND.load(Ordering::Relaxed){
            9001|9002=>NativeActivity::Running,-2=>NativeActivity::Suspended,-1=>NativeActivity::Unknown,
            _=>NativeActivity::Idle,
        })}
    }
    FOREGROUND.store(0,Ordering::Relaxed);
    let dir=Temp(std::env::temp_dir().join(format!("monkey-live-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos())));
    fs::create_dir(&dir.0).unwrap();
    let source=dir.0.join("source");
    fs::create_dir_all(source.join("sce_sys")).unwrap();
    let (index,original)=fixture::zstd_fixture(&source);
    fs::write(source.join("eboot.bin"),b"synthetic fixture only").unwrap();
    fs::write(source.join("sce_sys/param.json"),br#"{"titleId":"PPSA12345"}"#).unwrap();
    let icon:Vec<u8>=vec![137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4, 0, 0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 100, 248, 15, 0, 1, 5, 1, 1, 39, 24, 227, 102, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130];
    let icon_path=source.join("sce_sys/icon0.png");
    fs::write(&icon_path,&icon).unwrap();
    for i in 0..50{fs::write(source.join(format!("loose{i:02}")),b"x").unwrap();}
    let maps=open_maps(&dir.0).unwrap();
    let mut c=Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap();
    let mut app=application_owner::NativeApplication::<_,ArchiveSession,_>::with_home_service(
        Idle,ObservedHome::default(),&mut c,dir.0.join("home-hint"),|_|Ok(None)).unwrap();
    app.bind_title_profiles(&dir.0).unwrap();
    let mut web=application_owner::network_web::NetworkWeb::new(&dir.0).unwrap();
    let components=dir.0.join("components");
    fs::create_dir(&components).unwrap();
    let mut header=[0u8;64];
    header[..7].copy_from_slice(&[127,69,76,70,2,1,1]);
    header[18]=62;header[52]=64;
    let ampr=components.join("libSceAmpr.sprx");
    fs::write(&ampr,header).unwrap();
    std::os::unix::fs::symlink(&ampr,components.join("libScePlayGo.sprx")).unwrap();
    let (_,modules)=web.dispatch(&mut app,&mut c,&maps,"GET","/api/banana-network/modules",b"").unwrap();
    let rows=modules["components"].as_array().unwrap();
    assert!(rows.iter().any(|v|v["name"]=="AMPR"&&v["header"]=="ELF64 x86-64 header found"));
    assert!(rows.iter().any(|v|v["name"]=="PlayGo"&&v["header"]=="not a regular file"));
    assert_eq!(modules["plugin_storage"]["slots"],6);
    let plugins=dir.0.join("plugins");
    std::os::unix::fs::symlink(&components,&plugins).unwrap();
    let (_,blocked)=web.dispatch(&mut app,&mut c,&maps,"GET","/api/banana-network/plugin-files",b"").unwrap();
    assert_eq!(blocked["available"],false);
    fs::remove_file(&plugins).unwrap();
    fs::create_dir(&plugins).unwrap();
    fs::set_permissions(&plugins,fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(plugins.join("libSceAmpr.sprx"),b"short").unwrap();
    let (_,report)=web.dispatch(&mut app,&mut c,&maps,"GET","/api/banana-network/modules",b"").unwrap();
    assert_eq!(report["plugin_storage"]["status"],"ready");
    assert_eq!(report["plugin_storage"]["loading_enabled"],false);
    assert!(report["components"].as_array().unwrap().iter().any(|v|v["name"]=="AMPR"&&
        v["location"]=="plugins"&&v["header"]=="short header"));
    let (_,inventory)=web.dispatch(&mut app,&mut c,&maps,"GET","/api/banana-network/plugin-files",b"").unwrap();
    assert_eq!(inventory["files"][0]["bytes"],5);
    assert_eq!(fs::read(&ampr).unwrap(),header);
    web.bind_local_roots(vec![source.clone()]).unwrap();
    let (_,catalogue)=web.dispatch(&mut app,&mut c,&maps,"GET","/api/banana-network/library",b"").unwrap();
    let mut prepare=json!({"source":"local","source_key":index,"generation":catalogue["generation"],"confirm":"prepare-title"});
    let endpoint="/api/banana-network/prepare-title";
    for reused in [false,true]{
        let (status,result)=web.dispatch(&mut app,&mut c,&maps,"POST",endpoint,prepare.to_string().as_bytes()).unwrap();
        assert_eq!(status,200,"{result}");
        assert_eq!(result["home_preview"]["title_id"],"PPSA12345");
        assert_eq!(result["home_preview"]["icon"],"available");
        let seq=result["home_preview"]["sequence"].as_u64().unwrap();
        assert_eq!(app.preview_icon(seq),Some(icon.as_slice()));
        assert!(app.preview_icon(seq-1).is_none());
        assert_eq!(result["map_reused"],reused);
        assert_eq!(result["reader_open"],false);
        assert_eq!(result["launch_ready"],false);
        assert!(!app.status().preview_open);
    }
    fs::write(source.join("sce_sys/param.json"),br#"{"titleId":"PPSA54321"}"#).unwrap();
    let (code,changed)=web.dispatch(&mut app,&mut c,&maps,"POST",endpoint,prepare.to_string().as_bytes()).unwrap();
    assert_eq!(code,409,"{changed}");
    assert!(changed["error"].as_str().unwrap().contains("local title changed"));
    fs::write(source.join("sce_sys/param.json"),br#"{"titleId":"PPSA12345"}"#).unwrap();
    prepare["generation"]=json!(9999);
    assert_eq!(web.dispatch(&mut app,&mut c,&maps,"POST",endpoint,prepare.to_string().as_bytes()).unwrap().0,409);
    app.enable_install_recovery(&mut c,dir.0.join("install-test")).unwrap();
    let opened=app.open_local_reader(&mut c,1,&index,&maps,true).unwrap();
    assert_eq!(opened["mounted_title"]["map_reused"],true);
    assert_eq!(opened["mounted_title"]["learning_owner"],"local");
    assert_eq!(opened["mounted_title"]["ssd_learning"],false);
    assert!(!app.reconnect_enabled());
    let generation=opened["reader_generation"].as_u64().unwrap();
    let out=dir.0.join("title-export");
    let profile=c.learning_report().unwrap();
    let start_export=json!({"reader_generation":generation,"confirm":"export-full-title"}).to_string();
    let mut post=|op:&str,body:&str|web.dispatch(&mut app,&mut c,&maps,"POST",
        &format!("/api/banana-network/{op}"),body.as_bytes()).unwrap();
    assert_eq!(post("title-export",&start_export).0,409);
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(&out).unwrap();
    fs::write(dir.0.join("title-export-mib"),"32").unwrap();
    web.bind_local_roots(vec![source.clone(),out.clone()]).unwrap();
    let mut post=|op:&str,body:&str|web.dispatch(&mut app,&mut c,&maps,"POST",
        &format!("/api/banana-network/{op}"),body.as_bytes()).unwrap();
    let token=|job:&serde_json::Value|json!({"ticket":job["ticket"],"step":job["step"]}).to_string();
    let (code,job)=post("title-export",&start_export);
    assert_eq!(code,200,"{job}");
    let progress=post("export-next",&token(&job)).1;
    assert_eq!(progress["complete"],false,"{progress}");
    assert_eq!(post("export-next",&token(&job)).0,409);
    assert_eq!(post("export-cancel",&token(&progress)).0,200);
    assert!(!dir.0.join("title-export.partial").exists());
    let workflow=json!({"reader_generation":generation,"confirm":"export-register-and-launch"}).to_string();
    for state in [1,-1]{
        INSTALL_EVIDENCE.store(state,Ordering::Relaxed);
        assert_eq!(post("title-export",&workflow).0,409);
        assert!(!dir.0.join("title-export.partial").exists());
    }
    INSTALL_EVIDENCE.store(0,Ordering::Relaxed);
    let mut job=post("title-export",&workflow).1;
    for _ in 0..100{
        let (code,next)=post("export-next",&token(&job));
        assert_eq!(code,200,"{next}");
        job=next;
        if job["complete"]==true{break;}
    }
    assert_eq!(job["complete"],true);
    let folder=out.join("PPSA12345");
    assert_eq!(fs::read(folder.join("a/b.bin")).unwrap(),original);
    assert_eq!(fs::read(folder.join("loose49")).unwrap(),b"x");
    assert_eq!(fs::read(folder.join("sce_sys/icon0.png")).unwrap(),icon);
    assert_eq!(post("title-export",&start_export).0,409);
    assert_eq!(c.learning_report(),Some(profile));
    let (_,scan)=web.dispatch(&mut app,&mut c,&maps,"GET","/api/banana-network/library",b"").unwrap();
    assert!(scan["items"].as_array().unwrap().iter().any(|r|r["directory_ready"]==true&&r["source_key"]==job["source_key"]));
    let page=|path:&str,after:serde_json::Value|json!({"reader_generation":generation,"path":path,"after":after}).to_string();
    let endpoint="/api/banana-network/reader-directory";
    let (code,first)=web.dispatch(&mut app,&mut c,&maps,"POST",endpoint,page("",json!(null)).as_bytes()).unwrap();
    assert_eq!(code,200,"{first}");
    assert_eq!(first["entries"].as_array().unwrap().len(),48);
    assert_eq!(first["entries"][0],json!({"name":"a","directory":true}));
    let (_,second)=web.dispatch(&mut app,&mut c,&maps,"POST",endpoint,page("",first["next"].clone()).as_bytes()).unwrap();
    assert_eq!(second["entries"][0]["name"],"loose46");
    assert_eq!(second["next"],json!(null));
    let body=page("a",json!(null));
    let (_,files)=web.dispatch(&mut app,&mut c,&maps,"POST",endpoint,body.as_bytes()).unwrap();
    assert_eq!(files["entries"][0],json!({"name":"b.bin","bytes":original.len().to_string(),"directory":false}));
    {
        let mut sample=|gen:u64,path:&str|web.dispatch(&mut app,&mut c,&maps,"POST",
            "/api/banana-network/reader-sample",json!({"reader_generation":gen,"path":path}).to_string().as_bytes()).unwrap();
        for bad in ["../other","/eboot.bin","a","a//b.bin"]{assert_eq!(sample(generation,bad).0,409);}
        assert_eq!(sample(generation+1,"a/b.bin").0,409);
        FOREGROUND.store(9001,Ordering::Relaxed);
        assert_eq!(sample(generation,"a/b.bin").0,409);
        FOREGROUND.store(0,Ordering::Relaxed);
        let (code,packed)=sample(generation,"a/b.bin");
        assert_eq!(code,200,"{packed}");
        assert_eq!(packed["sample_bytes"],196608);
        assert_eq!(packed["windows"],3);
        assert!(packed.get("data").is_none());
        let blocks=&packed["blocks"];
        assert!(["local_reads","ssd_hits","packed_ram_hits","decoded_ram_hits"].iter()
            .any(|k|blocks[*k].as_u64().unwrap()>0),"{packed}");
        assert_eq!(blocks["lan_reads"],0);
        let loose=sample(generation,"eboot.bin").1;
        assert_eq!(loose["sample_bytes"],22);
        assert_eq!(loose["windows"],1);
        assert_eq!(loose["blocks"]["local_reads"],0);
        assert_eq!(loose["blocks"]["lan_reads"],0);
    }
    assert_eq!(c.learning_report(),Some(profile));
    let before=app.mounted_title_status().unwrap()["reader_delivery"].clone();
    for gen in [generation+1,generation]{
        let body=json!({"reader_generation":gen,"path":"a/b.bin"}).to_string();
        let (code,report)=web.dispatch(&mut app,&mut c,&maps,"POST","/api/banana-network/socket-sample",body.as_bytes()).unwrap();
        if gen!=generation{assert_eq!(code,409);continue;}
        assert_eq!(code,200,"{report}");
        assert_eq!(report["via_socket"],true);
        assert_eq!(report["sample_bytes"],196608);
        assert_eq!(report["windows"],3);
        assert!(report.get("data").is_none());
    }
    assert_eq!(app.mounted_title_status().unwrap()["reader_delivery"],before);
    assert_eq!(c.learning_report(),Some(profile));
    // An independent local consumer uses the same generation and read map.
    use application_owner::reader_socket::ReaderSocket;
    use std::{io::{BufRead,BufReader,Read,Write},os::unix::{fs::PermissionsExt,net::UnixStream}};
    fs::set_permissions(&dir.0,fs::Permissions::from_mode(0o700)).unwrap();
    assert!(ReaderSocket::configured(&dir.0).unwrap().is_none());
    let private=dir.0.join("reader-v1");
    fs::create_dir(&private).unwrap();
    fs::set_permissions(&private,fs::Permissions::from_mode(0o755)).unwrap();
    assert!(ReaderSocket::configured(&dir.0).is_err());
    fs::set_permissions(&private,fs::Permissions::from_mode(0o700)).unwrap();
    use application_owner::reader_socket::Peer;
    if let Some(binary)=std::env::var_os("MONKEY_VFS_SMOKE"){
        use std::{os::fd::OwnedFd,process::{Command,Stdio},time::{Instant,Duration}};
        let mut command=Command::new(binary);
        command.arg(generation.to_string());
        let mut slot=None;
        let mut listener=None;
        if std::env::var_os("MONKEY_REQUIRE_READER_SOCKET").is_some(){
            listener=Some(ReaderSocket::configured(&dir.0).unwrap().unwrap());
            command.arg(private.join("title.sock"));
        }else{
            let (client,server)=UnixStream::pair().unwrap();
            slot=Some(Peer::new(server,generation).unwrap());
            command.stdin(Stdio::from(OwnedFd::from(client)));
        }
        let mut child=command.spawn().unwrap();
        drop(command);
        let started=Instant::now();
        loop{
            if let Some(status)=child.try_wait().unwrap(){assert!(status.success());break;}
            if started.elapsed()>Duration::from_secs(30){
                let _=child.kill();let _=child.wait();panic!("C reader timed out");
            }
            let progress=match listener.as_mut(){
                Some(s)=>s.poll(&mut app,&mut c),
                None=>Peer::poll(&mut slot,&mut app,&mut c),
            }.unwrap();
            if !progress{std::thread::sleep(Duration::from_millis(1));}
        }
    }
    let endpoint_path=private.join("title.sock");
    let mut socket=None;
    let mut pair=None;
    let client=match ReaderSocket::configured(&dir.0){
        Ok(Some(listener))=>{
            assert!(ReaderSocket::configured(&dir.0).is_err());
            socket=Some(listener);
            UnixStream::connect(&endpoint_path).unwrap()
        }
        Err(e) if e.kind()==io::ErrorKind::PermissionDenied&&std::env::var_os("MONKEY_REQUIRE_READER_SOCKET").is_none()=>{
            eprintln!("Named socket denied by host, running the same transport on a socket pair");
            let (client,server)=UnixStream::pair().unwrap();
            pair=Some(Peer::new(server,generation).unwrap());
            client
        }
        Err(e)=>panic!("reader socket: {e}"),
        Ok(None)=>panic!("missing private directory"),
    };
    macro_rules! poll_reader {()=>{match socket.as_mut(){
        Some(s)=>s.poll(&mut app,&mut c).unwrap(),
        None=>Peer::poll(&mut pair,&mut app,&mut c).unwrap(),
    }}}
    let baseline=app.mounted_title_status().unwrap()["reader_delivery"].clone();
    let mut peer=BufReader::new(client);
    peer.get_ref().set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
    {
        for (request,ok) in [
            (json!({"op":"bind","title_id":"PPSA54321"}),false),
            (json!({"op":"bind","title_id":"PPSA12345","path":"a"}),false),
            (json!({"op":"bind","title_id":"PPSA12345"}),true),
            (json!({"op":"stat","title_id":"PPSA12345","path":"a"}),false),
        ]{
            writeln!(peer.get_mut(),"{request}").unwrap();
            assert!(poll_reader!());
            let mut line=String::new();
            peer.read_line(&mut line).unwrap();
            let reply:serde_json::Value=serde_json::from_str(&line).unwrap();
            assert_eq!(reply["ok"],ok);
            assert_eq!(reply["length"],0);
            if ok{assert_eq!(reply["result"],json!({"title_id":"PPSA12345","generation":generation}));}
            else{assert!(reply.get("result").is_none());}
        }
        let mut exchange=|mut request:serde_json::Value|{
            if request.get("generation").is_none(){request["generation"]=json!(generation);}
            request["title_id"]=json!("PPSA12345");
            let bytes=request.to_string();
            peer.get_mut().write_all(&bytes.as_bytes()[..4]).unwrap();
            assert!(poll_reader!());
            writeln!(peer.get_mut(),"{}",&bytes[4..]).unwrap();
            assert!(poll_reader!());
            let mut line=String::new();peer.read_line(&mut line).unwrap();
            let reply:serde_json::Value=serde_json::from_str(&line).unwrap();
            let mut data=vec![0;reply["length"].as_u64().unwrap() as usize];
            peer.read_exact(&mut data).unwrap();
            (reply,data)
        };
        assert_eq!(exchange(json!({"op":"stat","path":"a/b.bin"})).0["result"]["bytes"],original.len());
        assert_eq!(exchange(json!({"op":"list","path":"a","after":null})).0["result"]["entries"][0]["name"],"b.bin");
        let start=fixture::BLOCK-2;
        assert_eq!(exchange(json!({"op":"read","path":"a/b.bin","offset":start,"length":4})).1,original[start..start+4]);
        let (reply,data)=exchange(json!({"op":"read","path":"eboot.bin","offset":10,"length":100}));
        assert_eq!(data,b"fixture only");assert_eq!(reply["result"]["eof"],true);
        for bad in [json!({"op":"stat","path":"../other"}),json!({"op":"stat","path":"/etc/passwd"}),
            json!({"op":"stat","path":"eboot.bin","generation":generation+1}),
            json!({"op":"read","path":"a/b.bin","offset":0,"length":1048577}),
            json!({"op":"write","path":"eboot.bin"})]{
            assert_eq!(exchange(bad).0["ok"],false);
        }
    }
    let delivered=app.mounted_title_status().unwrap()["reader_delivery"].clone();
    assert_eq!(delivered["connected"],true);
    assert_eq!(delivered["reads"],baseline["reads"].as_u64().unwrap_or(0)+2);
    assert_eq!(delivered["bytes"],(baseline["bytes"].as_str().unwrap_or("0").parse::<u64>().unwrap()+16).to_string());
    use monkey_engine_core::title_view::{socket::SocketTitle,TitleView};
    use std::io::{Seek,SeekFrom};
    let mut view=std::thread::scope(|scope|{
        let expected=&original;
        let worker=scope.spawn(move ||{
            let mut view=SocketTitle::from_stream(peer.into_inner(),generation,"PPSA12345").unwrap();
            view.check_home().unwrap();
            assert!(view.open_file("a").is_err());
            assert!(view.open_file("../other").is_err());
            let first=view.page("",None).unwrap();
            assert_eq!(first.len(),32);
            let next=view.page("",Some(&first.last().unwrap().name)).unwrap();
            assert!(next[0].name>first.last().unwrap().name);
            let mut f=view.open_file("a/b.bin").unwrap();
            let start=fixture::BLOCK-2;
            let mut dst=[0;4];
            assert_eq!(f.read_at(&mut dst,start as u64).unwrap(),4);
            assert_eq!(dst,expected[start..start+4]);
            assert_eq!(f.stream_position().unwrap(),0);
            assert!(f.seek(SeekFrom::Current(-1)).is_err());
            f.seek(SeekFrom::End(-2)).unwrap();
            assert_eq!(f.read(&mut dst).unwrap(),2);
            assert_eq!(&dst[..2],&expected[expected.len()-2..]);
            assert_eq!(f.read(&mut dst).unwrap(),0);
            view
        });
        while !worker.is_finished(){
            if !poll_reader!(){std::thread::yield_now();}
        }
        worker.join().unwrap()
    });
    let check="/api/banana-network/check-home-reader";
    let args=|g:u64|json!({"reader_generation":g}).to_string();
    assert_eq!(web.dispatch(&mut app,&mut c,&maps,"POST",check,args(generation+1).as_bytes()).unwrap().0,409);
    let (code,report)=web.dispatch(&mut app,&mut c,&maps,"POST",check,args(generation).as_bytes()).unwrap();
    assert_eq!(code,200,"{report}");
    assert_eq!(report["boot_sample_read"],true);
    assert_eq!(report["native_mount"],false);
    assert_eq!(report["title_id"],"PPSA12345");
    assert_eq!(report["launch_requested"],false);
    let mount=json!({"reader_generation":generation,"confirm":"mount-prepared-title"});
    INSTALL_EVIDENCE.store(1,Ordering::Relaxed);
    let (status,response)=web.dispatch(&mut app,&mut c,&maps,"POST","/api/banana-network/mount-home",mount.to_string().as_bytes()).unwrap();
    INSTALL_EVIDENCE.store(-1,Ordering::Relaxed);
    assert_eq!(status,200,"{response}");
    assert_eq!(response["mounted_title"]["native_mount"],true);
    let detach=json!({"reader_generation":generation,"confirm":"unmount-keep-reader"});
    let (status,response)=web.dispatch(&mut app,&mut c,&maps,"POST","/api/banana-network/unmount-home",detach.to_string().as_bytes()).unwrap();
    assert_eq!(status,200,"{response}");
    assert_eq!(response["mounted_title"]["reader_open"],true);
    assert_eq!(response["mounted_title"]["native_mount"],false);
    assert_eq!(response["mounted_title"]["reader_generation"],generation);
    let start=fixture::BLOCK-2;
    assert_eq!(app.read_mounted_title_file(&mut c,generation,"a/b.bin",start as u64,4,false).unwrap(),original[start..start+4]);
    INSTALL_EVIDENCE.store(1,Ordering::Relaxed);
    let run=|gen:u64,id:&str|json!({"reader_generation":gen,"title_id":id,
        "confirm":"mount-and-launch-prepared"}).to_string();
    let route="/api/banana-network/mount-and-launch";
    for (gen,id) in [(generation+1,"PPSA12345"),(generation,"PPSA54321")]{
        assert_eq!(web.dispatch(&mut app,&mut c,&maps,"POST",route,run(gen,id).as_bytes()).unwrap().0,409);
        assert!(app.mounted_title_status().unwrap()["attachment_state"].is_null());
    }
    let body_run=run(generation,"PPSA12345");
    let (code,reply)=web.dispatch(&mut app,&mut c,&maps,"POST",route,body_run.as_bytes()).unwrap();
    assert_eq!(code,200,"{reply}");
    assert_eq!(reply["accepted"],true);
    assert_eq!(reply["started_verified"],false);
    assert_eq!(reply["launch_generation"],reply["mounted_title"]["mounted_run"]["launch_generation"]);
    assert_eq!(web.dispatch(&mut app,&mut c,&maps,"POST",route,body_run.as_bytes()).unwrap().0,409);
    assert!(app.launch_mounted_home(&mut c,generation).is_err());
    for (pid,state,seq) in [(0,"LaunchRequested",0),(9002,"LaunchRequested",0),
        (9001,"Active",1),(-1,"Active",1),(-2,"Suspended",2),(9002,"Suspended",2),(9001,"Active",3)]{
        FOREGROUND.store(pid,Ordering::Relaxed);
        app.poll_lifecycle(&mut c);
        app.poll_mounted_run(&mut c).unwrap();
        let snapshot=app.mounted_title_status().unwrap();
        assert_eq!(snapshot["home_state"],state,"{pid}");
        assert_eq!(snapshot["mounted_run"]["sequence"],seq);
    }
    FOREGROUND.store(0,Ordering::Relaxed);
    app.poll_lifecycle(&mut c);
    assert!(app.poll_mounted_run(&mut c).is_err());
    let held=app.mounted_title_status().unwrap();
    assert_eq!(held["mounted_run"]["release"],"RetryRequired");
    assert_eq!(held["attachment_state"],"Uncertain");
    app.poll_mounted_run(&mut c).unwrap();
    assert!(app.mounted_title_status().is_some(),"must not replay detach automatically");
    assert!(app.close_mounted_title(&mut c,generation+1).is_err());
    app.close_mounted_title(&mut c,generation).unwrap();
    INSTALL_EVIDENCE.store(-1,Ordering::Relaxed);
    assert!(app.mounted_title_status().is_none());
    assert!(app.preview_icon(opened["mounted_title"]["home_preview"]["sequence"].as_u64().unwrap()).is_none());
    let mut damaged=icon;damaged[20]^=1;
    fs::write(icon_path,damaged).unwrap();
    let next=app.open_local_reader(&mut c,2,&index,&maps,true).unwrap();
    assert_eq!(next["mounted_title"]["home_preview"]["icon"],"invalid");
    assert!(next["mounted_title"]["reader_delivery"].is_null());
    assert!(!poll_reader!());
    assert!(view.lookup("eboot.bin").is_err());
    assert_eq!(view.lookup("eboot.bin").unwrap_err().kind(),io::ErrorKind::NotConnected);
    drop(socket);
    assert!(!endpoint_path.exists());
    let detach=json!({"reader_generation":generation,"confirm":"unmount-keep-reader"});
    assert_eq!(web.dispatch(&mut app,&mut c,&maps,"POST","/api/banana-network/unmount-home",detach.to_string().as_bytes()).unwrap().0,409);
    assert!(app.status().preview_open);
    assert_eq!(web.dispatch(&mut app,&mut c,&maps,"POST",endpoint,body.as_bytes()).unwrap().0,409);
    let job=|gen:u64,id:&str|json!({"reader_generation":gen,"title_id":id,
        "confirm":"close-reader-and-launch-installed-copy"}).to_string();
    let endpoint="/api/banana-network/launch-installed-copy";
    let current=next["reader_generation"].as_u64().unwrap();
    let before=MUTATIONS.load(Ordering::Relaxed);
    for (gen,id,present) in [(generation,"PPSA12345",1),(current,"PPSA54321",1),(current,"PPSA12345",0),(current,"PPSA12345",-1)]{
        INSTALL_EVIDENCE.store(present,Ordering::Relaxed);
        assert_eq!(web.dispatch(&mut app,&mut c,&maps,"POST",endpoint,job(gen,id).as_bytes()).unwrap().0,409);
        assert!(app.status().preview_open);
    }
    assert_eq!(MUTATIONS.load(Ordering::Relaxed),before);
    INSTALL_EVIDENCE.store(1,Ordering::Relaxed);
    ACCEPT_REQUESTS.store(1,Ordering::Relaxed);
    let request=job(current,"PPSA12345");
    let (code,result)=web.dispatch(&mut app,&mut c,&maps,"POST",endpoint,request.as_bytes()).unwrap();
    assert_eq!(code,200,"{result}");
    assert_eq!(result["started_verified"],false);
    assert!(!app.status().preview_open);
    assert_eq!(result["launch_generation"],app.status().external_launch.unwrap().generation);
    assert_eq!(web.dispatch(&mut app,&mut c,&maps,"POST",endpoint,request.as_bytes()).unwrap().0,409);
    assert_eq!(MUTATIONS.load(Ordering::Relaxed),before+1);
    INSTALL_EVIDENCE.store(-1,Ordering::Relaxed);
    ACCEPT_REQUESTS.store(0,Ordering::Relaxed);
}

/// Optional real BNP2 integration from tools/check-package-compat.py.
#[test]
fn shared_preparation_local_lan_and_dual(){
    use monkey_engine_core::{application_network::{open_maps,NetworkConfig},offline_archive::ArchiveSession};
    use serde_json::json;
    use std::{net::{TcpListener,TcpStream},process::{Child,Command},time::Duration};
    let Some(binary)=std::env::var_os("MONKEY_V5_BINARY") else{return;};
    struct Server(Child);
    impl Drop for Server{fn drop(&mut self){let _=self.0.kill();let _=self.0.wait();}}
    struct Idle;
    impl ActivityProvider for Idle{
        fn complete_activity(&mut self)->io::Result<NativeActivity>{Ok(NativeActivity::Idle)}
    }
    let dir=Temp(std::env::temp_dir().join(format!("monkey-pair-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos())));
    let local=dir.0.join("local");
    let remote=dir.0.join("server/Title");
    for root in [&local,&remote]{
        fs::create_dir_all(root.join("sce_sys")).unwrap();
        fixture::zstd_fixture(root);
        fs::write(root.join("sce_sys/param.json"),br#"{"titleId":"PPSA12345"}"#).unwrap();
        fs::write(root.join("eboot.bin"),b"synthetic fixture only").unwrap();
    }
    let pkg=dir.0.join("server/Demo.FPKG");
    let mut bytes=vec![0u8;4*1024*1024+317];
    bytes[..4].copy_from_slice(b"\x7fCNT");
    let id=b"EP0000-PPSA12345_00-TEST000000000000";
    bytes[64..64+id.len()].copy_from_slice(id);
    fs::write(&pkg,&bytes).unwrap();
    let address=TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let config=dir.0.join("server.json");
    fs::write(&config,json!({"roots":[{"path":dir.0.join("server"),"alias":""}],"bind":"127.0.0.1",
        "port":address.port(),"allowed":["127.0.0.1"],"cache_mib":8,"connections":8,"depth":5,
        "memory_guard":false,"reserve_mib":512}).to_string()).unwrap();
    let mut server=Server(Command::new(binary).current_dir(&dir.0).arg("--config").arg(config).arg("--no-ui")
        .env("MONKEY_PACKAGE_READ","1").env("MONKEY_LEARNING_DIR",dir.0.join("learn")).spawn().unwrap());
    for i in 0..100{
        if TcpStream::connect(address).is_ok(){break;}
        assert!(server.0.try_wait().unwrap().is_none()&&i<99);
        std::thread::sleep(Duration::from_millis(20));
    }
    let maps=open_maps(&dir.0).unwrap();
    let mut c=Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap();
    let mut app=application_owner::NativeApplication::<_,ArchiveSession>::new(Idle,&mut c).unwrap();
    app.bind_title_profiles(&dir.0).unwrap();
    app.configure_network(NetworkConfig{enabled:true,host:"127.0.0.1".into(),port:address.port(),..Default::default()}).unwrap();
    let mut web=application_owner::network_web::NetworkWeb::new(&dir.0).unwrap();
    use std::os::unix::fs::DirBuilderExt;
    let inbox=dir.0.join("package-inbox");
    fs::DirBuilder::new().mode(0o700).create(&inbox).unwrap();
    web.bind_local_roots(vec![local.clone(),inbox.clone()]).unwrap();
    let (code,lan)=web.dispatch(&mut app,&mut c,&maps,"POST","/api/banana-network/browse",b"{}").unwrap();
    assert_eq!(code,200,"{lan}");
    let verify=json!({"source":"network","generation":lan["generation"],"title_id":"PPSA12345","source_key":"Demo.FPKG"}).to_string();
    let endpoint="/api/banana-network/check-package";
    let (status,result)=web.dispatch(&mut app,&mut c,&maps,"POST",endpoint,verify.as_bytes()).unwrap();
    assert_eq!(status,200,"{result}");
    let copy=json!({"generation":lan["generation"],"path":"Demo.FPKG","confirm":"copy-local-package"}).to_string();
    let start="/api/banana-network/package-copy";
    assert_eq!(web.dispatch(&mut app,&mut c,&maps,"POST",start,copy.as_bytes()).unwrap().0,409);
    let supported=lan["games"].as_array().unwrap().iter().any(|g|g["transfer"].is_string());
    if std::env::var_os("MONKEY_REQUIRE_PACKAGE_COPY").is_some(){assert!(supported);}
    if supported{
        let quota=dir.0.join("package-inbox-mib");
        fs::write(&quota,"2").unwrap();
        assert_eq!(web.dispatch(&mut app,&mut c,&maps,"POST",start,copy.as_bytes()).unwrap().0,409);
        fs::write(&quota,"16").unwrap();
        for cancel in [true,false]{
            let (code,job)=web.dispatch(&mut app,&mut c,&maps,"POST",start,copy.as_bytes()).unwrap();
            assert_eq!(code,200,"{job}");
            let step="/api/banana-network/package-next";
            let first=json!({"ticket":job["ticket"],"offset":0}).to_string();
            let (code,partial)=web.dispatch(&mut app,&mut c,&maps,"POST",step,first.as_bytes()).unwrap();
            assert_eq!(code,200,"{partial}");
            assert_eq!(partial["offset"],4194304);
            assert_eq!(web.dispatch(&mut app,&mut c,&maps,"POST",step,first.as_bytes()).unwrap().0,409);
            let second=json!({"ticket":job["ticket"],"offset":partial["offset"]}).to_string();
            let op=if cancel{"/api/banana-network/package-cancel"}else{step};
            let (code,last)=web.dispatch(&mut app,&mut c,&maps,"POST",op,second.as_bytes()).unwrap();
            assert_eq!(code,200,"{last}");
            if cancel{
                assert_eq!(fs::read_dir(&inbox).unwrap().count(),0);
            }else{
                assert_eq!(last["installation_requested"],false);
                assert_eq!(fs::read(last["source_key"].as_str().unwrap()).unwrap(),bytes);
                assert!(app.status().installation.is_none());
            }
        }
        assert_eq!(web.dispatch(&mut app,&mut c,&maps,"POST",start,copy.as_bytes()).unwrap().0,409);
    }
    fs::remove_file(pkg).unwrap();
    assert_eq!(web.dispatch(&mut app,&mut c,&maps,"POST",endpoint,verify.as_bytes()).unwrap().0,409);
    let (_,catalogue)=web.dispatch(&mut app,&mut c,&maps,"GET","/api/banana-network/library",b"").unwrap();
    if supported{assert!(catalogue["items"].as_array().unwrap().iter().any(|v|v["format"]=="Package"&&v["title_id"]=="PPSA12345"));}
    let key=local.join("ampr_zstd.index");
    for source in ["local","network","dual"]{
        let mut req=json!({"confirm":"prepare-title","source":source});
        if source!="local"{
            req["generation"]=lan["generation"].clone();
            req["path"]=json!("Title");req["ordinal"]=json!(0);
        }
        if source!="network"{
            req["source_key"]=json!(key);
            req[if source=="local"{"generation"}else{"local_generation"}]=catalogue["generation"].clone();
        }
        let (code,summary)=web.dispatch(&mut app,&mut c,&maps,"POST","/api/banana-network/prepare-title",req.to_string().as_bytes()).unwrap();
        assert_eq!(code,200,"{source} {summary}");
        assert_eq!(summary["home_preview"]["icon"],"missing");
        assert_eq!(summary["home_preview"]["title_id"],"PPSA12345");
        assert_eq!(summary["dual"],source=="dual");
        assert_eq!(summary["map_reused"],source!="local");
        assert!(!app.status().preview_open);
    }
}

#[test]
fn observed_home_restart_waits_for_idle_and_never_uninstalls(){
    use monkey_engine_core::{home_lifecycle::HomeService,home_recovery::RestartHint,offline_archive::ArchiveSession};
    struct Provider(bool);
    impl ActivityProvider for Provider{
        fn complete_activity(&mut self)->io::Result<NativeActivity>{
            Ok(if std::mem::replace(&mut self.0,false){NativeActivity::Suspended}else{NativeActivity::Idle})
        }
    }
    struct Installed;
    impl HomeService for Installed{
        fn available(&self)->bool{true}
        fn is_registered(&mut self,_:&ApplicationId)->io::Result<bool>{Ok(true)}
        fn register(&mut self,_:&ApplicationId)->io::Result<()>{panic!("unexpected register")}
        fn unregister(&mut self,_:&ApplicationId)->io::Result<()>{panic!("unexpected uninstall")}
        fn request_launch(&mut self,_:&ApplicationId)->io::Result<()>{panic!("unexpected launch")}
    }
    let dir=Temp(std::env::temp_dir().join(format!("mm-restart-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos())));
    fs::create_dir(&dir.0).unwrap();
    let hint=dir.0.join("home-hint.v1");
    RestartHint::new(ApplicationId::new("PPSA12345").unwrap()).save(&hint).unwrap();
    let mut c=Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap();
    let mut app=application_owner::NativeApplication::<_,ArchiveSession,_>::with_home_service(
        Provider(true),Installed,&mut c,hint.clone(),|id|Ok(Some(id.clone()))).unwrap();
    app.tick(&mut c).unwrap();
    assert!(hint.exists()&&!app.can_stop_management());
    app.tick(&mut c).unwrap();
    assert!(!hint.exists()&&app.can_stop_management());
    assert_eq!(app.status().home.state,State::Unregistered);
}

#[test]
fn monkey_vfs_directory_scope_and_registration(){
    use monkey_engine_core::monkey_vfs::{Directory,MonkeyVfs,Node};
    use std::{io::Read,os::unix::fs::symlink};
    let path=std::env::temp_dir().join(format!("mm-vfs-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&path).unwrap();
    let temp=Temp(path);
    let root=temp.0.join("PPSA12345");
    fs::create_dir_all(root.join("sce_sys")).unwrap();
    fs::write(root.join("sce_sys/param.json"),br#"{"titleId":"PPSA12345"}"#).unwrap();
    fs::write(root.join("eboot.bin"),b"original").unwrap();
    assert!(native_actions::validate_title_dir(&root,"PPSA12345").is_ok());
    assert!(native_actions::validate_directory(&root,"PPSA12345",true).is_ok());
    assert!(native_actions::validate_directory(&root,"PPSA99999",true).is_err());
    fs::write(root.join("ampr_zstd.index"),b"index").unwrap();
    assert!(native_actions::validate_directory(&root,"PPSA12345",true).is_err());
    fs::write(temp.0.join("outside"),b"hidden").unwrap();
    symlink(temp.0.join("outside"),root.join("link")).unwrap();
    symlink(&temp.0,root.join("parent")).unwrap();
    let mut view=Directory::open(&root).unwrap();
    assert_eq!(view.lookup("").unwrap(),Node::Directory);
    for path in ["/outside","../outside","parent/outside","link","a//b","./eboot.bin","a\\b","a\0b"]{
        assert!(view.lookup(path).is_err());
        assert!(view.open_file(path).is_err());
    }
    assert!(view.page("",Some("../")).is_err());
    assert!(view.page("",None).unwrap().iter().all(|e|!matches!(e.name.as_str(),"link"|"parent")));
    for i in (0..40).rev(){fs::write(root.join(format!("data{i:02}")),[]).unwrap();}
    let first=view.page("",None).unwrap();
    assert_eq!(first.len(),32);
    let next=view.page("",Some(&first.last().unwrap().name)).unwrap();
    assert_eq!(next.len(),11);
    assert!(next[0].name>first.last().unwrap().name);
    let mut file=view.open_file("eboot.bin").unwrap();
    fs::rename(root.join("eboot.bin"),root.join("old")).unwrap();
    fs::write(root.join("eboot.bin"),b"replaced").unwrap();
    let mut bytes=[0;8];file.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes,b"original");
    assert_eq!(view.range("eboot.bin",0,8).unwrap(),b"replaced");
    fs::remove_file(root.join("eboot.bin")).unwrap();
    symlink(temp.0.join("outside"),root.join("eboot.bin")).unwrap();
    fs::remove_file(root.join("ampr_zstd.index")).unwrap();
    assert!(native_actions::validate_directory(&root,"PPSA12345",true).is_err());
}

#[test]
fn explicit_home_workflow_tracks_install_and_launch_once(){
    use monkey_engine_core::{application_network::open_maps,offline_archive::ArchiveSession};
    use serde_json::json;
    use std::time::{Duration,Instant};
    let _fixture=NATIVE_FIXTURE.lock().unwrap();
    struct Idle;
    impl ActivityProvider for Idle{
        fn complete_activity(&mut self)->io::Result<NativeActivity>{
            Ok(if FOREGROUND.load(Ordering::Relaxed)>0{NativeActivity::Running}else{NativeActivity::Idle})
        }
    }
    FOREGROUND.store(0,Ordering::Relaxed);
    let dir=Temp(std::env::temp_dir().join(format!("mm-chain-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos())));
    fs::create_dir(&dir.0).unwrap();
    let source=dir.0.join("library");
    let folder=source.join("PPSA12345");
    fs::create_dir_all(folder.join("sce_sys")).unwrap();
    fs::write(folder.join("sce_sys/param.json"),br#"{"titleId":"PPSA12345"}"#).unwrap();
    fs::write(folder.join("eboot.bin"),b"synthetic fixture only").unwrap();
    let mut bytes=vec![0u8;0x164+16];
    bytes[..4].copy_from_slice(b"\x7fFIH");
    bytes[0x58..0x60].copy_from_slice(&0x100u64.to_le_bytes());
    bytes[0x100..0x104].copy_from_slice(b"\x7fCNT");
    let id=b"EP0000-PPSA12345_00-TEST000000000000";
    bytes[0x140..0x140+id.len()].copy_from_slice(id);
    let package=source.join("sample.fpkg");fs::write(&package,&bytes).unwrap();
    let maps=open_maps(&dir.0).unwrap();
    for mode in ["cancel","missing","busy","timeout","reject","package","folder"]{
        MUTATIONS.store(0,Ordering::Relaxed);
        INSTALL_EVIDENCE.store(0,Ordering::Relaxed);
        ACCEPT_REQUESTS.store(1,Ordering::Relaxed);
        let mut c=Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap();
        let mut app=application_owner::NativeApplication::<_,ArchiveSession>::new(Idle,&mut c).unwrap();
        app.enable_install_recovery(&mut c,dir.0.join(mode)).unwrap();
        let mut web=application_owner::network_web::NetworkWeb::new(&dir.0).unwrap();
        web.bind_local_roots(vec![source.clone()]).unwrap();
        let (_,cat)=web.dispatch(&mut app,&mut c,&maps,"GET","/api/banana-network/library",b"").unwrap();
        let (op,key,confirm)=if mode=="folder"{("register-folder",&folder,"register-folder-and-launch")}
            else{("install",&package,"install-package-and-launch")};
        let body=json!({"title_id":"PPSA12345","source_key":key,"generation":cat["generation"],"confirm":confirm}).to_string();
        let endpoint=format!("/api/banana-network/{op}");
        let (code,reply)=web.dispatch(&mut app,&mut c,&maps,"POST",&endpoint,body.as_bytes()).unwrap();
        assert_eq!(code,200,"{mode}: {reply} {cat}");
        assert_eq!(reply["follow_up"]["pending"],true);
        assert_eq!(web.dispatch(&mut app,&mut c,&maps,"POST",&endpoint,body.as_bytes()).unwrap().0,409);
        let gen=reply["installation_generation"].as_u64().unwrap();
        assert!(app.cancel_follow_up("PPSA12345",gen+1).is_err());
        if mode=="cancel"{
            let cancel=json!({"title_id":"PPSA12345","installation_generation":gen,"confirm":"cancel-launch-only"});
            assert_eq!(web.dispatch(&mut app,&mut c,&maps,"POST","/api/banana-network/cancel-follow-up",cancel.to_string().as_bytes()).unwrap().0,200);
        }
        if mode!="folder"{
            INSTALL_EVIDENCE.store(1,Ordering::Relaxed);
            app.poll_lifecycle(&mut c);
            assert!(!app.status().installation.unwrap().settled);
            INSTALL_EVIDENCE.store(2,Ordering::Relaxed);app.poll_lifecycle(&mut c);
        }
        INSTALL_EVIDENCE.store(if mode=="missing"{0}else{1},Ordering::Relaxed);
        app.poll_lifecycle(&mut c);
        assert!(app.status().installation.unwrap().settled);
        assert_eq!(MUTATIONS.load(Ordering::Relaxed),1);
        if mode=="reject"{ACCEPT_REQUESTS.store(0,Ordering::Relaxed);}
        let now=Instant::now()+Duration::from_secs(if mode=="timeout"{7201}else{6});
        app.advance_follow_up(&mut c,now,mode!="busy");
        app.advance_follow_up(&mut c,now,true);
        let state=app.follow_up_status().unwrap();
        assert_eq!(state["phase"],match mode{
            "cancel"=>"Cancelled","missing"=>"Absent","busy"=>"Blocked","timeout"=>"Expired",
            "reject"=>"Unconfirmed",_=>"Submitted",
        },"{mode}");
        assert_eq!(MUTATIONS.load(Ordering::Relaxed),if matches!(mode,"package"|"folder"|"reject"){2}else{1});
        assert!(!app.follow_up_pending());
        if matches!(mode,"package"|"folder"){
            use monkey_engine_core::application_runtime::LaunchOutcome;
            assert!(!app.can_stop_management());
            for (foreground,outcome) in [(9002,LaunchOutcome::Accepted),(9001,LaunchOutcome::Started),
                (9002,LaunchOutcome::Started),(0,LaunchOutcome::Finished)]{
                FOREGROUND.store(foreground,Ordering::Relaxed);
                let job=app.poll_lifecycle(&mut c).status.external_launch.unwrap();
                assert_eq!(job.outcome,outcome);
                assert_eq!(state["launch_generation"],job.generation);
            }
            assert!(app.can_stop_management());
            assert_eq!(MUTATIONS.load(Ordering::Relaxed),2);
        }
        assert_eq!(fs::read(&package).unwrap(),bytes);
    }
    INSTALL_EVIDENCE.store(-1,Ordering::Relaxed);
    ACCEPT_REQUESTS.store(0,Ordering::Relaxed);
    MUTATIONS.store(0,Ordering::Relaxed);
}
