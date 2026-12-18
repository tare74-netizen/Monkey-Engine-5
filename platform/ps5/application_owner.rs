// SPDX-License-Identifier: GPL-3.0-or-later
//! Application-side owner for the native observation loop and standard
//! service adapters. The platform controls installation and launch.
//! A partial provider must never be treated as an authoritative Idle source.
use monkey_engine_core::{
    application_runtime::{ApplicationRuntime, InstallationEvidence, InstallationStatus, RuntimeStatus},
    controller::Controller,
    home_lifecycle::{ApplicationId, HomeService, State, Status, UnavailableService},
    library_manager::{Library, PackageCandidate},
    platform::{ActivityBridge, ActivityProvider},
};
use std::{io, path::PathBuf};
#[path = "read_activity.rs"]
mod read_activity;
#[path = "reader_socket.rs"]
pub mod reader_socket;
#[path = "network_web.rs"]
pub mod network_web;
#[path = "network_http.rs"]
pub mod network_http;

/// One owner of the runtime and observation subscription. The application
/// supplies its existing Controller; no second engine or scheduler is made.
/// Standard package actions do not require a separate Home registration
/// implementation: the OS owns registration of an accepted installation.
pub struct NativeApplication<P, T, S: HomeService = UnavailableService> {
    runtime: ApplicationRuntime<S, T>,
    activity: ActivityBridge<P>,
    last_periodic_poll: Option<std::time::Instant>,
    network: monkey_engine_core::application_network::NetworkCatalogue,
    network_policy: Option<monkey_engine_core::controller::SessionPolicy>,
    network_service: Option<NetworkService>,
    profile_path: Option<PathBuf>,
    active_network_profile: Option<ActiveNetworkProfile>,
    mounted_identity: Option<MountedIdentity>,
    pub(crate) reader_socket_ready: bool,
    delivery: reader_socket::Delivery,
    home_card: HomeCard,
    restart_observation: Option<(ApplicationId,u64)>,
    mounted_run: Option<MountedRun>,
    follow_up: Option<FollowUp>,
    installed_monitor: crate::native_observe::InstalledLaunchMonitor,
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum Release { InUse, WaitingForIdle, RetryRequired }
struct MountedRun {
    reader:u64, launch:u64, sequence:u64, foreground:Option<u32>, release:Release,
}
impl MountedRun {
    fn new(reader:u64,launch:u64)->Self{
        Self{reader,launch,sequence:0,foreground:None,release:Release::InUse}
    }
}
// Explicitly requested follow-up only. Never reconstructed from a journal.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum Phase { Installing, Countdown, Cancelled, Expired, Blocked, Absent, Submitted, Unconfirmed }
struct FollowUp {
    title:ApplicationId,
    installation:u64,
    created:std::time::Instant,
    ready:Option<std::time::Instant>,
    phase:Phase,
    launch:Option<u64>,
}
impl FollowUp {
    fn pending(&self)->bool {matches!(self.phase,Phase::Installing|Phase::Countdown)}
}
/// Private service resources, owned by the application for the listener's
/// lifetime. The map lock is not reopened on each request.
struct NetworkService {
    http: network_http::NetworkHttp,
    media: Option<network_http::NetworkHttp>,
    web: network_web::NetworkWeb,
    maps: monkey_engine_core::persistent_index::NetworkGenerations,
}

pub enum MapSource<'a>{Local(&'a std::path::Path),Network(u64,usize)}

struct MountedIdentity{direct:bool,source:&'static str,title_id:String,source_key:String,ordinal:Option<usize>,catalogue_generation:u64,local_replica:Option<std::path::PathBuf>}

fn internal_storage(path:&std::path::Path)->bool{
    path.starts_with("/data")||path.starts_with("/user")
}
impl MountedIdentity{
    fn ssd_direct(&self)->bool{
        self.direct&&self.source=="local"&&internal_storage(std::path::Path::new(&self.source_key))
    }
}

/// Preparation persists the verified map and releases the temporary session.
/// Only an explicit open may take ownership of controller policy and sources.
#[derive(Clone,Copy,PartialEq,Eq)]
pub enum ReaderAction{Prepare,Open,Adaptive}
#[derive(Clone,Copy,PartialEq,Eq)]
pub enum LocalAction{Prepare,Open,Direct}

/// One bounded, process-local preview. No executable is copied or exposed.
#[derive(Default)]
struct HomeCard{
    sequence:u64,
    details:serde_json::Value,
    icon:Option<Vec<u8>>,
}
impl HomeCard{
    fn inspect(&self,session:&mut monkey_engine_core::offline_archive::ArchiveSession,
        controller:&mut Controller<'_>,id:&str)->io::Result<Self>{
        use monkey_engine_core::{title_metadata::{MAX_PARAM,MAX_ICON,check_preview_png},title_mount::Node};
        let size=|name:&str|match session.mounted_title_stat(name)?{
            Node::File{length} if length>0=>Ok(length),
            _=>Err(io::Error::other("expected a nonempty title file")),
        };
        let boot=size("eboot.bin")?;
        let param=size("sce_sys/param.json")?;
        let artwork=size("sce_sys/icon0.png");
        if param>MAX_PARAM as u64{return Err(io::Error::other("title metadata exceeds limit"));}
        let bytes=session.read_mounted_file(controller,"sce_sys/param.json",0,param as usize,false)?;
        let metadata:serde_json::Value=serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        if metadata["titleId"].as_str()!=Some(id){return Err(io::Error::other("prepared title identity changed"));}
        session.read_mounted_file(controller,"eboot.bin",0,1,false)?;
        let name=metadata["titleName"].as_str().filter(|v|!v.trim().is_empty()).unwrap_or(id);
        let name:String=name.chars().filter(|c|!c.is_control()).take(160).collect();
        let sequence=self.sequence.checked_add(1).ok_or_else(||io::Error::other("preview counter exhausted"))?;
        let (icon,state)=match artwork{
            Ok(n) if n<=MAX_ICON as u64=>{
                match session.read_mounted_file(controller,"sce_sys/icon0.png",0,n as usize,false){
                    Ok(b) if check_preview_png(&b).is_ok()=>(Some(b),"available"),
                    _=>(None,"invalid"),
                }
            },
            Ok(_)=>(None,"oversized"),
            Err(e) if e.kind()==io::ErrorKind::NotFound=>(None,"missing"),
            Err(_)=>(None,"invalid"),
        };
        let details=serde_json::json!({"title_id":id,"name":name,"boot_bytes":boot.to_string(),
            "param_bytes":param,"icon":state,"sequence":sequence,"metadata_checked":true});
        Ok(Self{sequence,details,icon})
    }
    fn clear(&mut self){self.details=serde_json::Value::Null;self.icon=None;}
}

fn prepared_title(session:&monkey_engine_core::offline_archive::ArchiveSession,id:&str,source:&str,dual:bool)
    ->io::Result<serde_json::Value>{
    let files=session.mounted_title_files().ok_or_else(||io::Error::other("title namespace unavailable"))?;
    let title=session.title_identity().ok_or_else(||io::Error::other("title identity unavailable"))?;
    let reused=session.read_map_reused().ok_or_else(||io::Error::other("read map unavailable"))?;
    Ok(serde_json::json!({"prepared":true,"title_id":id,"source":source,"dual":dual,"files":files,
        "blocks":title.blocks,"map_reused":reused,"verified_read_map_ready":true,"source_bytes_admitted":true,
        "reader_open":false,"native_mount":false,"home_ready":false,"launch_ready":false}))
}

struct ActiveNetworkProfile{
    usb_fill:Option<monkey_engine_core::offline_archive::UsbFill>,
    profile:monkey_engine_core::title_profiles::Profile,
    playgo:bool,
    old_learning:Option<monkey_engine_core::learning::Learning>,
    old_assistance:bool,
    learning_path:Option<PathBuf>,
    initial_learning:Option<monkey_engine_core::learning::LearningReport>,
    initial_blocks:u64,
    learn:bool,
    server:monkey_engine_core::application_network::ServerLearning,
}

/// One event-loop observation. Independent query failures remain visible
/// alongside the runtime snapshot.
#[derive(Debug)]
pub struct LifecyclePoll {
    pub status: RuntimeStatus,
    pub activity_error: Option<io::Error>,
    pub installation_error: Option<io::Error>,
}

impl<P: ActivityProvider, T> NativeApplication<P, T> {
    pub fn new(provider: P, controller: &mut Controller<'_>) -> io::Result<Self> {
        let (runtime, subscription) =
            ApplicationRuntime::new_observed(UnavailableService, controller)?;
        Ok(Self {
            runtime,
            activity: ActivityBridge::attach(provider, subscription),
            last_periodic_poll: None,
            network: monkey_engine_core::application_network::NetworkCatalogue::default(),
            network_policy: None,
            network_service: None,
            profile_path: None,
            active_network_profile: None,
            mounted_identity: None,
            reader_socket_ready: false,
            delivery: Default::default(),
            home_card: HomeCard::default(),
            restart_observation: None,
            mounted_run: None,
            follow_up: None,
            installed_monitor: Default::default(),
        })
    }

}

impl<P: ActivityProvider, T, S: HomeService> NativeApplication<P, T, S> {
    /// Bind an independently supported Home service for already installed
    /// applications. Recovery resolves an identity through that service,
    /// never from an archive or package filename.
    pub fn with_home_service(
        provider: P,
        service: S,
        controller: &mut Controller<'_>,
        private_home_journal: PathBuf,
        resolve: impl FnOnce(&ApplicationId) -> io::Result<Option<ApplicationId>>,
    ) -> io::Result<Self> {
        let (runtime, subscription) = ApplicationRuntime::new_platform_with_recovery(
            service, controller, private_home_journal, resolve,
        )?;
        let recovered=runtime.home_status();
        let restart_observation=recovered.application.map(|id|(id,recovered.generation));
        Ok(Self {
            restart_observation,
            runtime,
            activity: ActivityBridge::attach(provider, subscription),
            last_periodic_poll: None,
            network: monkey_engine_core::application_network::NetworkCatalogue::default(),
            network_policy: None,
            network_service: None,
            profile_path: None,
            active_network_profile: None,
            mounted_identity: None,
            reader_socket_ready: false,
            delivery: Default::default(),
            home_card: HomeCard::default(),
            mounted_run: None,
            follow_up: None,
            installed_monitor: Default::default(),
        })
    }

    /// Request Home registration only for an OS-installed identity. The
    /// supplied Home service must independently resolve and confirm it.
    /// Registration and confirmation are delegated to that service.
    pub fn request_home_registration(
        &mut self,
        controller: &mut Controller<'_>,
        title: &ApplicationId,
    ) -> io::Result<Status> {
        if self.runtime.home_status().state == State::Unavailable {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "platform Home service unavailable"));
        }
        self.tick(controller)?;
        if crate::native_observe::installation_evidence(title.as_str())?
            != InstallationEvidence::NotInstallingPresent
        {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "installed application not confirmed"));
        }
        self.runtime.register_installed(controller, title)?;
        Ok(self.runtime.home_status())
    }

    /// The UI owner calls this on its event loop. Loss and stale observations
    /// retain the existing maintenance veto.
    pub fn tick(&mut self, controller: &mut Controller<'_>) -> io::Result<()> {
        self.activity.poll(&mut self.runtime, controller)?;
        self.installed_monitor.poll(&mut self.runtime,controller)?;
        // A restart hint cannot restore an attachment. Release only this
        // process's observation once the original game is confirmed idle.
        if let Some((id,generation))=&self.restart_observation{
            let home=self.runtime.home_status();
            if home.generation!=*generation||home.application.as_ref()!=Some(id){
                self.restart_observation=None;
            }else if home.state==State::Registered&&home.ownership==monkey_engine_core::home_lifecycle::Ownership::Observed
                &&controller.native_activity()==monkey_engine_core::guard::NativeActivity::Idle
                &&!self.runtime.has_preview()&&!self.runtime.installation_blocks()&&!self.runtime.launch_pending()
                &&!controller.maintenance_blocked(){
                self.runtime.detach_observed(controller)?;
                self.restart_observation=None;
            }
        }
        Ok(())
    }

    pub(crate) fn follow_up_pending(&self)->bool {
        self.follow_up.as_ref().is_some_and(FollowUp::pending)
    }
    pub(crate) fn follow_up_status(&self)->Option<serde_json::Value>{
        let job=self.follow_up.as_ref()?;
        let seconds=job.ready.map(|at|5u64.saturating_sub(at.elapsed().as_secs()));
        Some(serde_json::json!({"title_id":job.title.as_str(),"installation_generation":job.installation,
            "phase":format!("{:?}",job.phase),"pending":job.pending(),"seconds":seconds,"launch_generation":job.launch}))
    }
    pub(crate) fn follow_installation(&mut self,generation:u64,requested:bool){
        self.follow_up=self.runtime.status().installation
            .filter(|s|requested&&s.generation==generation&&s.request_accepted)
            .map(|s|FollowUp{title:s.title,installation:generation,created:std::time::Instant::now(),
                ready:None,phase:Phase::Installing,launch:None});
    }
    pub(crate) fn cancel_follow_up(&mut self,id:&str,generation:u64)->io::Result<()>{
        let job=self.follow_up.as_mut().filter(|j|j.pending()&&j.title.as_str()==id&&j.installation==generation)
            .ok_or_else(||io::Error::other("no matching pending launch"))?;
        job.phase=Phase::Cancelled;
        Ok(())
    }
    pub(crate) fn advance_follow_up(&mut self,c:&mut Controller<'_>,now:std::time::Instant,observed:bool){
        let Some(job)=self.follow_up.as_mut().filter(|j|j.pending()) else{return;};
        if now.duration_since(job.created).as_secs()>=7200{job.phase=Phase::Expired;return;}
        let Some(install)=self.runtime.status().installation.filter(|s|s.request_accepted&&
            s.generation==job.installation&&s.title==job.title) else{job.phase=Phase::Blocked;return;};
        if !install.settled{return;}
        if install.evidence!=InstallationEvidence::NotInstallingPresent{job.phase=Phase::Absent;return;}
        if !observed||c.native_activity()!=monkey_engine_core::guard::NativeActivity::Idle||
            c.maintenance_blocked()||self.runtime.has_preview()||self.runtime.launch_pending()||
            !matches!(self.runtime.home_status().state,State::Unavailable|State::Unregistered){
            job.phase=Phase::Blocked;return;
        }
        let ready=*job.ready.get_or_insert(now);
        job.phase=Phase::Countdown;
        if now.duration_since(ready).as_secs()<5{return;}
        // Consume intent before calling the platform, including on an uncertain return.
        job.phase=Phase::Unconfirmed;
        let title=job.title.clone();
        let previous=self.runtime.status().external_launch.map(|s|s.generation);
        let accepted=self.request_installed_launch(c,&title).is_ok();
        let new=self.runtime.status().external_launch.filter(|s|s.title==title&&Some(s.generation)!=previous);
        if let Some(job)=self.follow_up.as_mut(){
            job.launch=new.map(|s|s.generation);
            if accepted&&job.launch.is_some(){job.phase=Phase::Submitted;}
        }
    }

    /// Refresh the activity and the tracked installation independently.
    /// A failed activity query must not prevent installation observation.
    pub fn poll_lifecycle(&mut self, controller: &mut Controller<'_>) -> LifecyclePoll {
        let activity_error = self.tick(controller).err();
        let installation_error = self.refresh_pending_installation(controller).err();
        self.runtime.sync_guard(controller);
        self.advance_follow_up(controller,std::time::Instant::now(),activity_error.is_none()&&installation_error.is_none());
        LifecyclePoll {
            status: self.runtime.status(),
            activity_error,
            installation_error,
        }
    }

    /// Submit an explicit launch through a connected Home service for the
    /// currently registered installed identity.
    pub fn request_home_launch(
        &mut self,
        controller: &mut Controller<'_>,
        title: &ApplicationId,
    ) -> io::Result<u64> {
        let status = self.runtime.home_status();
        if status.state == State::Unavailable {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "platform Home service unavailable"));
        }
        if status.state != State::Registered || status.application.as_ref() != Some(title) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "registered application differs"));
        }
        self.tick(controller)?;
        if crate::native_observe::installation_evidence(title.as_str())?
            != InstallationEvidence::NotInstallingPresent
        {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "installed application not confirmed"));
        }
        self.runtime.launch_installed(controller)
    }

    pub fn status(&self) -> RuntimeStatus {
        self.runtime.status()
    }

    pub fn provider(&self) -> &P {
        self.activity.provider()
    }

    pub fn enable_install_recovery(
        &mut self,
        controller: &mut Controller<'_>,
        private_journal: PathBuf,
    ) -> io::Result<()> {
        self.runtime
            .enable_install_recovery(controller, private_journal)
    }

    pub fn register_title_dir(&mut self,controller:&mut Controller<'_>,folder:&std::path::Path,
        title:ApplicationId)->io::Result<u64>{
        self.tick(controller)?;
        crate::native_actions::register_title_dir(&mut self.runtime,controller,folder,title)
    }

    /// Explicit standard installation of the currently selected package.
    /// Requires a fresh observation and returns the OS request outcome.
    pub fn request_package(
        &mut self,
        controller: &mut Controller<'_>,
        library: &Library,
        generation: u64,
        candidate: &PackageCandidate,
    ) -> io::Result<u64> {
        self.tick(controller)?;
        crate::native_actions::request_package(
            &mut self.runtime,
            controller,
            library,
            generation,
            candidate,
        )
    }

    /// An already submitted installation must remain observable even
    /// when the activity provider cannot establish Idle.
    pub fn poll_package(
        &mut self,
        controller: &mut Controller<'_>,
        generation: u64,
    ) -> io::Result<InstallationStatus> {
        crate::native_actions::poll_package(&mut self.runtime, controller, generation)
    }

    /// Refresh the one unresolved install, including after a restart.
    /// No new request is sent. A settled or absent job needs no polling.
    pub fn refresh_pending_installation(
        &mut self,
        controller: &mut Controller<'_>,
    ) -> io::Result<Option<InstallationStatus>> {
        let Some(job) = self.runtime.status().installation else {
            return Ok(None);
        };
        if job.settled {
            return Ok(Some(job));
        }
        self.poll_package(controller, job.generation).map(Some)
    }

    /// Read-only status for a selected installed-title identity. This is
    /// separate from package-file metadata and from Home registration.
    /// Installation presence and PlayGo readiness are separate observations.
    pub fn observe_package_title(
        &self,
        title: &ApplicationId,
    ) -> io::Result<crate::native_observe::TitleObservation> {
        crate::native_observe::observe_title(title.as_str())
    }

    /// Submit one launch request for an OS-installed application identity.
    pub fn request_installed_launch(
        &mut self,
        controller: &mut Controller<'_>,
        title: &ApplicationId,
    ) -> io::Result<()> {
        self.tick(controller)?;
        crate::native_actions::request_installed_launch(&mut self.runtime, controller, title)
    }

    pub fn disconnect(&mut self, controller: &mut Controller<'_>) -> io::Result<()> {
        self.activity.disconnect(&mut self.runtime, controller)
    }
}

/// Read-only Monkey archive consumer interface using the existing application
/// owner, runtime and Controller. Native AMPR integration is separate.
impl<P: ActivityProvider, S: HomeService>
    NativeApplication<P, monkey_engine_core::offline_archive::ArchiveSession, S>
{
    pub fn preview_icon(&self,sequence:u64)->Option<&[u8]>{
        if self.home_card.sequence!=sequence{return None;}
        self.home_card.icon.as_deref()
    }
    /// Start the independent Network Settings listener with explicitly
    /// supplied private directories and interface. No native
    /// action or network catalogue scan is implicit at startup.
    pub fn start_network_web(
        &mut self,settings_root:&std::path::Path,map_root:&std::path::Path,
        address:std::net::SocketAddrV4,
    )->io::Result<std::net::SocketAddr>{
        if self.network_service.is_some()||self.runtime.has_preview()||self.network_policy.is_some(){
            return Err(io::Error::new(io::ErrorKind::WouldBlock,"network service or reader already active"));
        }
        let http=network_http::NetworkHttp::bind(address)?;
        let maps=monkey_engine_core::persistent_index::NetworkGenerations::open(map_root)?;
        let mut web=network_web::NetworkWeb::new(settings_root)?;
        let bound=http.local_addr()?;
        web.initialize(self)?;
        self.bind_title_profiles(settings_root)?;
        self.network_service=Some(NetworkService{http,web,maps,media:None});
        Ok(bound)
    }

    #[cfg(target_os="freebsd")]
    pub(crate) fn enable_media_listener(&mut self,bound:std::net::SocketAddr)->io::Result<()>{
        use std::net::{Ipv4Addr,SocketAddrV4};
        let service=self.network_service.as_mut().ok_or_else(||io::Error::other("listener unavailable"))?;
        if bound.ip()!=Ipv4Addr::LOCALHOST{
            service.media=Some(network_http::NetworkHttp::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST,bound.port()))?);
        }
        Ok(())
    }

    /// Bind owner-selected local source roots for the shared library page.
    pub fn bind_web_library_roots(&mut self,roots:Vec<PathBuf>)->io::Result<()>{
        let service=self.network_service.as_mut().ok_or_else(||io::Error::other("web service not started"))?;
        service.web.bind_local_roots(roots)
    }

    /// The main application loop calls this rather than starting a second
    /// engine thread. Observation failure does not fabricate an idle state.
    /// A single HTTP request is handled at most per call.
    pub fn poll_network_event_loop(&mut self,controller:&mut Controller<'_>)->io::Result<(LifecyclePoll,bool)>{
        // RC8 used a periodic inventory; do not walk the kernel process
        // list at the 25 ms HTTP service cadence. Explicit action methods
        // still call tick immediately before the existing runtime guards.
        let periodic=self.last_periodic_poll.is_none_or(|at|at.elapsed()>=std::time::Duration::from_millis(500));
        let lifecycle=if periodic{
            let mut report=self.poll_lifecycle(controller);
            if report.activity_error.is_none()&&report.installation_error.is_none(){
                if let Err(e)=self.poll_mounted_run(controller){report.activity_error=Some(e);}
                report.status=self.runtime.status();
            }
            self.last_periodic_poll=Some(std::time::Instant::now());
            report
        }else{
            self.runtime.sync_guard(controller);
            LifecyclePoll{status:self.runtime.status(),activity_error:None,installation_error:None}
        };
        let handled=if let Some(mut service)=self.network_service.take(){
            let mut result=if service.web.stop_requested(){Ok(false)}else{
                service.http.poll(&mut service.web,self,controller,&service.maps)
            };
            if matches!(result,Ok(false))&&!service.web.stop_requested(){
                if let Some(media)=service.media.as_ref(){
                    result=media.poll(&mut service.web,self,controller,&service.maps);
                }
            }
            if matches!(result,Ok(false))&&!service.web.stop_requested()&&!service.web.folder_active(){
                service.web.recovery_tick(self,controller);
            }
            self.network_service=Some(service);
            result?
        }else{false};
        // Prefer already received blocks. Only an explicit USB helper may
        // schedule a background read, and only on a fresh idle observation.
        if periodic&&!handled&&!self.management_stop_requested()
            &&lifecycle.activity_error.is_none()&&lifecycle.installation_error.is_none()
            &&controller.native_activity()==monkey_engine_core::guard::NativeActivity::Idle
            &&!controller.maintenance_blocked()&&controller.current_settings().local_writes_allowed
            &&controller.server_assistance_enabled()
            &&self.mounted_identity.as_ref().is_some_and(|id|id.source=="network")
            &&self.active_network_profile.as_ref().is_some_and(|p|p.profile.0[6])
            &&controller.cache_snapshot().is_some_and(|s|s.remaining_write_budget>0&&s.remaining_capacity>0)
        {
            if controller.advised_pending()==0{
                if let Some(fill)=self.active_network_profile.as_mut().and_then(|p|p.usb_fill.as_mut()){
                    fill.step(controller);
                }
            }else if let Err(error)=controller.advised_step(){
                controller.set_server_assistance(false);
                eprintln!("SSD assistance paused for this session: {error:?}");
            }
        }
        Ok((lifecycle,handled))
    }

    /// Closing this owner is distinct from ending a native title or changing
    /// the console's foreground state. An unresolved owned operation must settle.
    pub fn can_stop_management(&self)->bool{
        !self.network_service.as_ref().is_some_and(|s|s.web.folder_active())
            &&!self.follow_up_pending()&&!self.runtime.has_preview()&&self.network_policy.is_none()
            &&!self.runtime.installation_blocks()&&!self.runtime.launch_pending()
            &&matches!(self.runtime.home_status().state,State::Unavailable|State::Unregistered)
    }

    /// A UI capability is only a snapshot. Mutation entry points still
    /// refresh native observation and use the runtime's authoritative guard.
    pub fn standard_actions_available(&self,controller:&Controller<'_>)->bool{
        self.can_stop_management()
            &&controller.native_activity()==monkey_engine_core::guard::NativeActivity::Idle
            &&!controller.maintenance_blocked()
    }

    pub fn install_recovery_ready(&self)->bool{self.runtime.install_recovery_enabled()}

    /// The listener is temporarily taken during dispatch; inspect this after poll.
    pub fn management_stop_requested(&self)->bool{
        self.network_service.as_ref().is_some_and(|s|s.web.stop_requested())
    }

    /// Close only the management listener; never silently release a reader.
    pub fn stop_network_web(&mut self)->io::Result<()>{
        if self.network_service.as_ref().is_some_and(|s|s.web.folder_active()){
            return Err(io::Error::other("unmount folder first"));
        }
        if self.runtime.has_preview()||self.network_policy.is_some(){
            return Err(io::Error::new(io::ErrorKind::WouldBlock,"close reader first"));
        }
        self.network_service=None;Ok(())
    }

    /// Application-owned network settings. Configuration cannot replace an
    /// active reader; the UI must complete its existing release checkpoint.
    pub fn configure_network(&mut self,config:monkey_engine_core::application_network::NetworkConfig)->io::Result<()>{
        if self.runtime.has_preview(){return Err(io::Error::new(io::ErrorKind::WouldBlock,"close reader first"));}
        self.network.configure(config)
    }

    pub fn load_network_settings(&mut self,root:&std::path::Path)->io::Result<bool>{
        if let Some(config)=monkey_engine_core::application_network::NetworkConfig::load(root)?{
            self.configure_network(config)?;Ok(true)
        }else{Ok(false)}
    }
    pub fn save_network_settings(&mut self,root:&std::path::Path,config:monkey_engine_core::application_network::NetworkConfig)->io::Result<()>{
        if self.runtime.has_preview(){return Err(io::Error::new(io::ErrorKind::WouldBlock,"close reader first"));}
        config.save(root)?;self.network.configure(config)
    }

    /// The same file is used by the web manager and all source preferences.
    pub fn bind_title_profiles(&mut self,root:&std::path::Path)->io::Result<()>{
        if self.runtime.has_preview()||!std::fs::symlink_metadata(root)?.is_dir(){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"private profile root or active reader"));
        }
        let path=root.join("title-profiles");
        monkey_engine_core::title_profiles::Profiles::load(&path)?;
        self.profile_path=Some(path);Ok(())
    }
    pub fn ssd_learning(&self,id:&str)->io::Result<bool>{
        use monkey_engine_core::title_profiles::Profiles;
        let profiles=if let Some(path)=&self.profile_path{Profiles::load(path)?}else{Profiles::default()};
        profiles.ssd_learning(id)
    }
    pub fn learning_owner(&self)->&'static str{
        match self.active_network_profile.as_ref(){
            Some(p) if p.server.active&&p.learn=>"server-lan-local-usb",
            Some(p) if p.server.active=>"server",
            Some(p) if p.learn=>"local",
            _=>"off",
        }
    }
    pub fn learning_plan(&self,controller:&Controller<'_>)->serde_json::Value{
        let Some(title)=self.runtime.preview().and_then(|s|s.title_identity()) else{return serde_json::Value::Null;};
        let frequent=controller.learning_frequent_blocks(title.index).into_iter().map(|(block,reads,next)|
            serde_json::json!({"block":block,"requests":reads,"likely_next":next})).collect::<Vec<_>>();
        let candidates=controller.learning_problem_blocks(title.index).into_iter().map(|(block,e)|
            serde_json::json!({"block":block,"local_slow":e.local.slow_count(),"lan_slow":e.lan.slow_count()})).collect::<Vec<_>>();
        serde_json::json!({"frequent":frequent,"cache_candidates":candidates})
    }
    pub fn title_profile(&self,id:&str)->io::Result<(monkey_engine_core::title_profiles::Profile,bool)>{
        use monkey_engine_core::title_profiles::{Profiles,valid_id};
        if !valid_id(id){return Err(io::Error::new(io::ErrorKind::InvalidInput,"title ID"));}
        let profiles=if let Some(path)=&self.profile_path{Profiles::load(path)?}else{Profiles::default()};
        Ok((profiles.get(id)?.unwrap_or_default(),profiles.playgo(id)?))
    }
    pub fn active_network_profile(&self)->Option<(monkey_engine_core::title_profiles::Profile,bool)>{
        self.active_network_profile.as_ref().map(|p|(p.profile,p.playgo))
    }

    pub fn network_catalogue(&self)->&monkey_engine_core::application_network::NetworkCatalogue{&self.network}

    pub fn network_test(&self)->io::Result<Vec<u8>>{self.network.test()}

    pub fn network_scan(&mut self)->io::Result<u64>{
        if self.runtime.has_preview(){return Err(io::Error::other("close active reader before rescanning"));}
        self.network.scan()
    }

    /// Select a verified ordinary archive member, not an installed title.
    /// Existing activity and Home guards remain authoritative.
    #[allow(clippy::too_many_arguments)] // Explicit owner-supplied admission and resource bounds.
    pub fn prepare_network_archive(&mut self,controller:&mut Controller<'_>,generation:u64,title:usize,member:u64,
        maps:&monkey_engine_core::persistent_index::NetworkGenerations,
        expected:&std::collections::BTreeMap<u32,monkey_engine_core::disk_cache::Key>,
        replicas:&std::collections::BTreeMap<u32,Vec<monkey_engine_core::storage::CopyEndpoint>>,
        settings:monkey_engine_core::settings::Settings,limits:(usize,usize,usize))->io::Result<()>{
        self.tick(controller)?;
        if controller.maintenance_blocked()||self.runtime.has_preview(){
            return Err(io::Error::new(io::ErrorKind::WouldBlock,"network preparation paused"));
        }
        let id=self.network.title_id(generation,title)?;
        let (profile,playgo)=match id.as_deref(){
            Some(id)=>self.title_profile(id)?,
            None=>(monkey_engine_core::title_profiles::Profile::default(),true),
        };
        // Explicit replica endpoints and independently supplied expected
        // digests remain authoritative. Preferences never relax admission.
        let server=self.network.server_learning();
        let session=self.network.prepare_with_reconnect(generation,title,member,maps,expected,replicas,settings,limits,profile.0[1])?;
        self.publish_title_session(controller,session,(profile,playgo),settings,None,server)
    }

    fn publish_title_session(&mut self,controller:&mut Controller<'_>,session:monkey_engine_core::offline_archive::ArchiveSession,
        (profile,playgo):(monkey_engine_core::title_profiles::Profile,bool),
        settings:monkey_engine_core::settings::Settings,mount:Option<MountedIdentity>,
        server:monkey_engine_core::application_network::ServerLearning)->io::Result<()>{
        // Match the existing host Learning format and policy. A revision,
        // not an address or display title, identifies the advisory evidence.
        let learn=match mount.as_ref(){
            Some(id) if id.ssd_direct()=>self.ssd_learning(&id.title_id)?,
            Some(id) if id.source=="network"&&id.local_replica.is_none()&&server.active=>false,
            None if server.active=>false,
            _=>profile.0[3],
        };
        let mut learning_path=if learn{
            self.profile_path.as_deref().and_then(std::path::Path::parent)
                .zip(session.title_identity()).map(|(root,title)|
                    monkey_engine_core::learning::revision_profile_path(root,&title.index))
        }else{None};
        let learning=if learn{
            use monkey_engine_core::learning::Learning;
            Some(if let Some(path)=&learning_path{
                match Learning::open_profile(path,1024,25_000){
                    Ok(value)=>value,
                    Err(_)=>{learning_path=None;Learning::new(1024,25_000)}
                }
            }else{Learning::new(1024,25_000)})
        }else{None};
        let old=controller.session_policy();
        let config=self.network.config();
        let local=mount.as_ref().is_some_and(|identity|identity.source=="local");
        let bytes=if local{settings.memory_bytes}else{config.ram_mib*1024*1024};
        // The authorized application memory budget remains an upper bound.
        let bytes=if profile.0[2]{controller.bounded_session_ram(bytes,settings.memory_bytes)}else{0};
        controller.configure_session_ram(bytes/4,bytes-bytes/4).map_err(io::Error::other)?;
        controller.set_direct_reader(mount.as_ref().is_some_and(|id|id.direct));
        if !local{
            controller.set_forge_network_lanes(config.workers);
            controller.set_session_disk_limit(Some(config.cache_limit_mib*1024*1024));
        }
        let published=if mount.is_some(){
            if session.mounted_title_files().is_none(){Err(io::Error::other("title reader not prepared"))}
            else{self.runtime.publish_preview(session)}
        }else{self.publish_archive_preview(session)};
        if let Err(e)=published{
            controller.restore_session_policy(old).map_err(io::Error::other)?;
            return Err(e);
        }
        let old_assistance=controller.server_assistance_enabled();
        let old_learning=controller.swap_session_learning(learning);
        let initial_learning=controller.learning_report();
        let initial_blocks=controller.learning_block_changes();
        controller.clear_source_advice();
        controller.set_server_learning(!local&&server.active);
        controller.set_server_assistance(!local&&profile.0[6]&&server.mirror&&settings.local_writes_allowed
            &&controller.title_cache_usage().is_some()&&self.network.config().cache_limit_mib>0);
        self.active_network_profile=Some(ActiveNetworkProfile{usb_fill:None,profile,playgo,old_learning,old_assistance,
            learning_path,initial_learning,initial_blocks,learn,server});
        self.mounted_identity=mount;
        self.network_policy=Some(old);Ok(())
    }

    /// Open a complete source reader in the same owner used by maintenance,
    /// profiles and native lifecycle observations. This is not a native mount.
    pub fn open_network_title(&mut self,controller:&mut Controller<'_>,generation:u64,title:usize,
        maps:&monkey_engine_core::persistent_index::NetworkGenerations)->io::Result<serde_json::Value>{
        self.open_network_with_replica(controller,generation,title,maps,None)
    }

    pub fn open_network_with_replica(&mut self,controller:&mut Controller<'_>,generation:u64,title:usize,
        maps:&monkey_engine_core::persistent_index::NetworkGenerations,local_replica:Option<PathBuf>)->io::Result<serde_json::Value>{
        self.open_network_sources(controller,generation,title,maps,local_replica,false)
    }
    pub fn open_network_sources(&mut self,controller:&mut Controller<'_>,generation:u64,title:usize,
        maps:&monkey_engine_core::persistent_index::NetworkGenerations,local_replica:Option<PathBuf>,helper:bool)->io::Result<serde_json::Value>{
        self.network_title_action(controller,generation,title,maps,local_replica,
            if helper{ReaderAction::Adaptive}else{ReaderAction::Open})
    }
    pub fn network_title_action(&mut self,controller:&mut Controller<'_>,generation:u64,title:usize,
        maps:&monkey_engine_core::persistent_index::NetworkGenerations,local_replica:Option<PathBuf>,action:ReaderAction)
        ->io::Result<serde_json::Value>{
        let helper=action==ReaderAction::Adaptive;
        self.tick(controller)?;
        if controller.maintenance_blocked()||self.runtime.has_preview()||self.network_policy.is_some(){
            return Err(io::Error::new(io::ErrorKind::WouldBlock,"close reader; wait for confirmed idle"));
        }
        let title_id=self.network.title_id(generation,title)?.ok_or_else(||io::Error::other("title identity unavailable"))?;
        let (profile,playgo)=self.title_profile(&title_id)?;
        let server=if action==ReaderAction::Prepare{Default::default()}else{self.network.server_learning()};
        let row=self.network.page(generation,title,1)?.first().ok_or_else(||io::Error::other("title source unavailable"))?;
        let path=row.index.path.rsplit_once('/').map_or("",|(p,_)|p).to_owned();
        let settings=controller.current_settings();
        let plan=if helper{
            let usb=local_replica.as_ref().and_then(|p|p.strip_prefix("/mnt").ok())
                .and_then(|p|p.iter().next()?.to_str()?.strip_prefix("usb"))
                .is_some_and(|s|!s.is_empty()&&s.bytes().all(|b|b.is_ascii_digit()));
            if !usb || !profile.0[6] || !settings.local_writes_allowed || controller.title_cache_usage().is_none()
                || self.network.config().cache_limit_mib==0 || !server.plan{
                return Err(io::Error::other("Requires USB, enabled SSD assistance and active server with mirror_plan_v1"));
            }
            self.network.mirror_plan(generation,title)?
        }else{Vec::new()};
        let mut last=std::time::Instant::now();
        let activity=&mut self.activity;
        let runtime=&mut self.runtime;
        let mut gate=||{
            if last.elapsed()>=std::time::Duration::from_millis(500){
                activity.poll(runtime,controller)?;last=std::time::Instant::now();
            }
            if controller.maintenance_blocked()||runtime.has_preview(){
                return Err(io::Error::new(io::ErrorKind::WouldBlock,"title preparation paused"));
            }
            Ok(())
        };
        if let Some(index)=&local_replica{
            let parent=index.parent().ok_or_else(||io::Error::other("local title root"))?;
            let meta:serde_json::Value=serde_json::from_slice(&monkey_engine_core::title_metadata::param(parent)?)
                .map_err(io::Error::other)?;
            if meta["titleId"].as_str()!=Some(title_id.as_str()){return Err(io::Error::other("local title ID changed"));}
        }
        let (session,mut result)=self.network.prepare_title_mount(generation,title,maps,settings,profile.0[1],&mut gate)?;
        let usb_fill=if helper{
            Some(session.usb_fill(local_replica.as_deref().ok_or_else(||io::Error::other("missing USB index"))?,&plan)?)
        }else{None};
        let local_replica=if helper{None}else{local_replica};
        let mut session=match &local_replica{
            Some(index)=>{
                let dual=session.with_local_replica(index,gate)?;
                monkey_engine_core::application_network::bind_local_map(&dual,maps,index)?;
                dual
            },
            None=>session,
        };
        if result["title_id"].as_str()!=Some(title_id.as_str()){return Err(io::Error::other("source title identity changed"));}
        let card=self.home_card.inspect(&mut session,controller,&title_id)?;
        self.tick(controller)?;
        if controller.maintenance_blocked()||self.runtime.has_preview(){
            return Err(io::Error::new(io::ErrorKind::WouldBlock,"activity changed before reader publication"));
        }
        if action==ReaderAction::Prepare{
            let mut summary=prepared_title(&session,&title_id,"network",local_replica.is_some())?;
            summary["home_preview"]=card.details.clone();self.home_card=card;
            return Ok(summary);
        }
        let identity=MountedIdentity{direct:false,source:"network",title_id,source_key:path,ordinal:Some(title),catalogue_generation:generation,local_replica};
        self.publish_title_session(controller,session,(profile,playgo),settings,Some(identity),server)?;
        self.home_card=card;
        if let Some(p)=self.active_network_profile.as_mut(){p.usb_fill=usb_fill;}
        result["reader_generation"]=serde_json::json!(self.runtime.status().preview_generation);
        result["mounted_title"]=serde_json::json!(self.mounted_title_status());
        Ok(result)
    }

    pub fn open_local_title(&mut self,controller:&mut Controller<'_>,generation:u64,index:&std::path::Path,
        maps:&monkey_engine_core::persistent_index::NetworkGenerations)->io::Result<serde_json::Value>{
        self.open_local_reader(controller,generation,index,maps,false)
    }

    pub fn open_local_reader(&mut self,controller:&mut Controller<'_>,generation:u64,index:&std::path::Path,
        maps:&monkey_engine_core::persistent_index::NetworkGenerations,force_direct:bool)->io::Result<serde_json::Value>{
        self.local_title_action(controller,generation,index,maps,if force_direct{LocalAction::Direct}else{LocalAction::Open})
    }
    pub fn local_title_action(&mut self,controller:&mut Controller<'_>,generation:u64,index:&std::path::Path,
        maps:&monkey_engine_core::persistent_index::NetworkGenerations,action:LocalAction)->io::Result<serde_json::Value>{
        let direct=action==LocalAction::Direct||internal_storage(index);
        self.tick(controller)?;
        if controller.maintenance_blocked()||self.runtime.has_preview()||self.network_policy.is_some(){
            return Err(io::Error::new(io::ErrorKind::WouldBlock,"close reader; wait for confirmed idle"));
        }
        let settings=controller.current_settings();
        let activity=&mut self.activity;
        let runtime=&mut self.runtime;
        let mut last=std::time::Instant::now();
        let (mut session,title_id)=monkey_engine_core::application_network::prepare_local_title_mount(index,maps,settings,||{
            if last.elapsed()>=std::time::Duration::from_millis(500){
                activity.poll(runtime,controller)?;last=std::time::Instant::now();
            }
            if controller.maintenance_blocked()||runtime.has_preview(){
                return Err(io::Error::new(io::ErrorKind::WouldBlock,"title preparation paused"));
            }
            Ok(())
        })?;
        let card=self.home_card.inspect(&mut session,controller,&title_id)?;
        self.tick(controller)?;
        if controller.maintenance_blocked()||self.runtime.has_preview(){
            return Err(io::Error::new(io::ErrorKind::WouldBlock,"activity changed before reader publication"));
        }
        if action==LocalAction::Prepare{
            let mut summary=prepared_title(&session,&title_id,"local",false)?;
            summary["home_preview"]=card.details.clone();self.home_card=card;
            return Ok(summary);
        }
        let (profile,playgo)=self.title_profile(&title_id)?;
        let identity=MountedIdentity{direct,source:"local",title_id,source_key:index.to_string_lossy().into_owned(),ordinal:None,catalogue_generation:generation,local_replica:None};
        self.publish_title_session(controller,session,(profile,playgo),settings,Some(identity),Default::default())?;
        self.home_card=card;
        Ok(serde_json::json!({"reader_open":true,"reader_generation":self.runtime.status().preview_generation,
            "mounted_title":self.mounted_title_status(),"verified_read_map_ready":true,"source_bytes_admitted":true,
            "native_mount":false,"launch_ready":false}))
    }

    /// The status is derived from the actual live resource and the last
    /// authoritative provider confirmation, never the requested selection.
    pub fn mounted_title_status(&self)->Option<serde_json::Value>{
        use monkey_engine_core::title_mount::AttachmentState;
        let active=self.mounted_identity.as_ref()?;
        let files=self.runtime.preview()?.mounted_title_files()?;
        let reused=self.runtime.preview()?.read_map_reused()?;
        let runtime=self.runtime.status();
        let attached=self.runtime.archive_attachment_status().filter(|a|
            a.binding.reader_generation==runtime.preview_generation&&a.binding.application.as_str()==active.title_id.as_str());
        let native_mount=self.runtime.archive_home_available()&&attached.is_some_and(|a|a.state==AttachmentState::Confirmed);
        let home_ready=native_mount&&self.mounted_run.is_none()&&runtime.home.state==State::Registered&&runtime.home.application.as_ref()
            .is_some_and(|id|id.as_str()==active.title_id.as_str());
        Some(serde_json::json!({"source":active.source,"title_id":active.title_id,"home_preview":self.home_card.details,"path":active.source_key,"source_key":active.source_key,
            "learning_owner":self.learning_owner(),"direct_reader":active.direct,"ssd_learning":active.ssd_direct()&&self.active_network_profile.as_ref().is_some_and(|p|p.learn),"map_reused":reused,"ordinal":active.ordinal,"catalogue_generation":active.catalogue_generation,
            "usb_fill":self.active_network_profile.as_ref().and_then(|p|p.usb_fill.as_ref()).map(|f|f.status()),
            "local_replica":active.local_replica,"copy_mode":self.archive_source_status().and_then(|s|s.mode).map(|m|format!("{m:?}")),
            "reader_generation":runtime.preview_generation,"files":files,
            "reader_open":true,"native_mount":native_mount,"home_ready":home_ready,
            "mounted_run":self.mounted_run.as_ref().map(|run|serde_json::json!({
                "reader_generation":run.reader,"launch_generation":run.launch,"sequence":run.sequence,
                "release":format!("{:?}",run.release)})),
            "home_state":format!("{:?}",runtime.home.state),
            "attachment_state":attached.map(|a|format!("{:?}",a.state)),
            "reader_delivery":self.delivery.status(runtime.preview_generation),
            "local_reader_socket":self.reader_socket_ready,"native_provider_available":self.runtime.archive_home_available()}))
    }

    pub fn archive_home_available(&self)->bool{self.runtime.archive_home_available()}

    pub fn check_home_reader(&mut self,controller:&mut Controller<'_>,generation:u64)->io::Result<serde_json::Value>{
        let active=self.mounted_identity.as_ref().ok_or_else(||io::Error::other("title reader not open"))?;
        let title=ApplicationId::new(&active.title_id)?;
        self.tick(controller)?;
        self.runtime.check_archive_reader(controller,generation,&title)?;
        Ok(serde_json::json!({"reader_generation":generation,"title_id":title.as_str(),
            "mount_environment":crate::native_observe::mount_environment(),
            "metadata_matched":true,"boot_sample_read":true,"native_provider_available":self.archive_home_available(),
            "native_mount":false,"launch_requested":false}))
    }

    /// Attach only the selected prepared title through a provider that can
    /// prove it is actually serving this owner's generation. The ordinary
    /// installed-app launch service cannot supply that proof.
    pub fn request_mounted_home(&mut self,controller:&mut Controller<'_>,generation:u64)->io::Result<serde_json::Value>{
        if !self.archive_home_available(){return Err(io::Error::new(io::ErrorKind::Unsupported,"native archive attachment service unavailable"));}
        let active=self.mounted_identity.as_ref().ok_or_else(||io::Error::other("title reader not open"))?;
        let title=ApplicationId::new(&active.title_id)?;
        if self.runtime.status().preview_generation!=generation{return Err(io::Error::other("title reader generation changed"));}
        self.tick(controller)?;
        // First registration starts from a confirmed absence. An active
        // install or an inconclusive inventory must never be treated as absence.
        match crate::native_observe::installation_evidence(title.as_str())?{
            InstallationEvidence::NotInstallingPresent|InstallationEvidence::NotInstallingAbsent=>{},
            _=>return Err(io::Error::new(io::ErrorKind::WouldBlock,"installation state unresolved")),
        }
        // The provider independently confirms the attachment, then checks
        // Home ownership. Existing registrations remain observed only.
        if self.mounted_run.is_some(){return Err(io::Error::other("previous mounted session still held"));}
        self.runtime.mount_archive_home(controller,generation,&title)?;
        Ok(serde_json::json!({"mounted_title":self.mounted_title_status()}))
    }
    /// One explicit action against the already prepared generation. Do not
    /// replay an attachment or infer that OS presence identifies this reader.
    pub fn mount_and_launch(&mut self,c:&mut Controller<'_>,generation:u64,id:&str)->io::Result<serde_json::Value>{
        if self.mounted_identity.as_ref().is_none_or(|m|m.title_id!=id)||
            self.runtime.status().preview_generation!=generation||
            self.runtime.archive_attachment_status().is_some()||self.mounted_run.is_some(){
            return Err(io::Error::other("select the current unattached reader"));
        }
        self.request_mounted_home(c,generation)?;
        // A missing or ambiguous observation after registration leaves the
        // attachment held. A later launch must be explicitly requested.
        self.launch_mounted_home(c,generation)
    }

    pub fn launch_mounted_home(&mut self,controller:&mut Controller<'_>,generation:u64)->io::Result<serde_json::Value>{
        if !self.archive_home_available(){return Err(io::Error::new(io::ErrorKind::Unsupported,"native archive attachment service unavailable"));}
        let active=self.mounted_identity.as_ref().ok_or_else(||io::Error::other("title reader not open"))?;
        let title=ApplicationId::new(&active.title_id)?;
        if self.runtime.status().preview_generation!=generation{return Err(io::Error::other("title reader generation changed"));}
        self.tick(controller)?;
        if crate::native_observe::installation_evidence(title.as_str())?!=InstallationEvidence::NotInstallingPresent{
            return Err(io::Error::new(io::ErrorKind::WouldBlock,"installed application not confirmed"));
        }
        if self.mounted_run.is_some(){return Err(io::Error::other("previous mounted session still held"));}
        let launch_generation=self.runtime.launch_archive_home(controller,generation)?;
        self.mounted_run=Some(MountedRun::new(generation,launch_generation));
        Ok(serde_json::json!({"accepted":true,"title_id":title.as_str(),"started_verified":false,"launch_generation":launch_generation,"state":"launch-requested",
            "mounted_title":self.mounted_title_status()}))
    }

    /// Trusted provider events only, not web actions. The provider must
    /// correlate the exact native title and lifecycle generation.
    pub fn observe_mounted_home_start(&mut self,controller:&mut Controller<'_>,title:&ApplicationId)->io::Result<u64>{
        if self.mounted_run.is_some(){return Err(io::Error::other("mounted session already tracked"));}
        let reader=self.runtime.status().preview_generation;
        self.runtime.confirm_archive_attachment(controller,reader)?;
        let launch=self.runtime.observe_home_start(controller,title)?;
        self.mounted_run=Some(MountedRun::new(reader,launch));
        Ok(launch)
    }
    pub fn observe_mounted_home_event(&mut self,controller:&mut Controller<'_>,title:&ApplicationId,
        generation:u64,sequence:u64,event:monkey_engine_core::home_lifecycle::Event)->io::Result<State>{
        use monkey_engine_core::home_lifecycle::Event;
        let run=self.mounted_run.as_ref().filter(|r|r.launch==generation&&r.release==Release::InUse&&
            r.reader==self.runtime.status().preview_generation&&r.sequence.checked_add(1)==Some(sequence))
            .ok_or_else(||io::Error::other("stale mounted lifecycle event"))?;
        if self.runtime.archive_attachment_status().is_none_or(|a|a.binding.application!=*title||
            a.binding.reader_generation!=run.reader){return Err(io::Error::other("mounted identity mismatch"));}
        if matches!(event,Event::Started|Event::Resumed){
            self.runtime.confirm_archive_attachment(controller,run.reader)?;
        }
        let state=self.runtime.observe_ordered(controller,title,generation,sequence,event)?;
        if let Some(run)=self.mounted_run.as_mut(){
            run.sequence=sequence;
            if event==Event::Exited{run.release=Release::WaitingForIdle;}
        }
        if event==Event::LaunchFailed{self.mounted_run=None;}
        Ok(state)
    }
    pub(crate) fn poll_mounted_run(&mut self,c:&mut Controller<'_>)->io::Result<()>{
        use monkey_engine_core::{guard::NativeActivity as A,home_lifecycle::Event};
        use crate::native_observe::{foreground_evidence,foreground_title,ForegroundEvidence};
        let Some(run)=self.mounted_run.as_ref() else{return Ok(());};
        let status=self.runtime.status();
        let reader=run.reader;
        let attachment=self.runtime.archive_attachment_status().filter(|a|
            reader==status.preview_generation&&status.preview_open&&a.binding.reader_generation==reader&&
            self.mounted_identity.as_ref().is_some_and(|m|m.title_id==a.binding.application.as_str()))
            .ok_or_else(||io::Error::other("mounted reader changed"))?;
        // Detach can release Home tracking before the provider confirms absence.
        // Leave the reader held for explicit reconciliation without polling a
        // retired Home generation or resubmitting the detach.
        if run.release==Release::RetryRequired{return Ok(());}
        if run.launch!=status.home.generation||status.home.application.as_ref()!=Some(&attachment.binding.application){
            return Err(io::Error::other("mounted session changed"));
        }
        let activity=c.native_activity();
        if run.release==Release::InUse{
            let title=status.home.application.as_ref().ok_or_else(||io::Error::other("missing mounted title"))?;
            let (event,pid)=match (status.home.state,activity){
                (State::LaunchRequested|State::Suspended,A::Running)=>{
                    let ForegroundEvidence::Running(pid)=foreground_evidence()? else{return Ok(());};
                    if run.foreground.is_some_and(|last|last!=pid)||foreground_title(pid)?.as_deref()!=Some(title.as_str())||
                        foreground_evidence()?!=ForegroundEvidence::Running(pid){return Ok(());}
                    (if status.home.state==State::LaunchRequested{Event::Started}else{Event::Resumed},Some(pid))
                }
                (State::Active,A::Suspended)=>(Event::Suspended,None),
                (State::Active|State::Suspended,A::Idle)=>(Event::Exited,None),
                _=>return Ok(()),
            };
            let seq=run.sequence.checked_add(1).ok_or_else(||io::Error::other("event counter exhausted"))?;
            self.observe_mounted_home_event(c,title,run.launch,seq,event)?;
            if let (Some(pid),Some(run))=(pid,self.mounted_run.as_mut()){run.foreground=Some(pid);}
        }
        if activity==A::Idle&&self.mounted_run.as_ref().is_some_and(|r|r.release==Release::WaitingForIdle){
            if let Err(e)=self.close_mounted_title(c,reader){
                if let Some(run)=self.mounted_run.as_mut(){run.release=Release::RetryRequired;}
                return Err(e);
            }
        }
        Ok(())
    }

    /// Scoped in-process consumer interface for the actual read-only overlay
    /// namespace (stat, directory and bounded path reads).
    pub fn title_port<'a,'s>(&'a mut self,controller:&'a mut Controller<'s>,generation:u64)
        ->io::Result<monkey_engine_core::title_mount::TitlePort<'a,'s,S>>{
        if self.mounted_identity.is_none(){return Err(io::Error::other("title reader not open"));}
        monkey_engine_core::title_mount::TitlePort::open(&mut self.runtime,controller,generation)
    }
    pub fn read_mounted_title_file(&mut self,controller:&mut Controller<'_>,generation:u64,
        path:&str,offset:u64,length:usize,pressure:bool)->io::Result<Vec<u8>>{
        self.title_port(controller,generation)?.read(path,offset,length,pressure)
    }

    /// An installed copy is independent of the archive. Keep the reader
    /// on preflight failure. Never detach a native attachment implicitly.
    pub fn launch_installed_from_reader(&mut self,controller:&mut Controller<'_>,generation:u64,id:&str)->io::Result<u64>{
        use monkey_engine_core::guard::NativeActivity;
        if self.runtime.status().preview_generation!=generation||
            self.mounted_identity.as_ref().is_none_or(|m|m.title_id!=id)||
            self.runtime.archive_attachment_status().is_some()||!self.runtime.has_preview(){
            return Err(io::Error::other("select the current unattached reader"));
        }
        let title=ApplicationId::new(id)?;
        self.tick(controller)?;
        if controller.native_activity()!=NativeActivity::Idle||controller.maintenance_blocked()||
            self.runtime.installation_blocks()||self.runtime.launch_pending()||
            !matches!(self.runtime.home_status().state,State::Unregistered|State::Unavailable){
            return Err(io::Error::other("wait for confirmed idle before closing the reader"));
        }
        if crate::native_observe::installation_evidence(id)?!=InstallationEvidence::NotInstallingPresent{
            return Err(io::Error::other("installed copy not confirmed; reader remains open"));
        }
        self.close_mounted_title(controller,generation)?;
        // Reobserve the OS identity and activity after the learning checkpoint.
        self.request_installed_launch(controller,&title)?;
        self.runtime.status().external_launch.filter(|j|j.title==title).map(|j|j.generation)
            .ok_or_else(||io::Error::other("launch tracking unavailable"))
    }

    /// Detach while retaining the admitted reader for browsing or remount.
    pub fn unmount_keep_reader(&mut self,controller:&mut Controller<'_>,generation:u64)->io::Result<()>{
        if self.runtime.status().preview_generation!=generation||self.mounted_identity.is_none()||
            self.runtime.archive_attachment_status().is_none(){
            return Err(io::Error::other("no matching native attachment"));
        }
        self.tick(controller)?;
        self.checkpoint_network_learning(controller)?;
        self.runtime.detach_archive_home(controller,generation)?;
        self.mounted_run=None;Ok(())
    }

    /// Release native attachment before releasing the corresponding map and
    /// handles. A failed checkpoint or ambiguous native detach holds the
    /// reader. A reader without a native attachment still closes normally.
    pub fn close_mounted_title(&mut self,controller:&mut Controller<'_>,generation:u64)->io::Result<()>{
        if self.runtime.status().preview_generation!=generation||self.mounted_title_status().is_none(){
            return Err(io::Error::other("title reader generation changed"));
        }
        if self.runtime.archive_attachment_status().is_some(){
            self.unmount_keep_reader(controller,generation)?;
        }
        if self.network_policy.is_some(){self.release_network_preview(controller,||Ok(()))?;}
        else{self.runtime.release_preview_after(||Ok(()))?;controller.clear_source_advice();controller.release_title_cache();controller.clear_ram();}
        self.mounted_identity=None;self.home_card.clear();Ok(())
    }

    /// One maintenance path for local and network sources. Consume a temporary
    /// archive session without publishing a reader or staging loose assets.
    pub fn maintain_title_map(&mut self,controller:&mut Controller<'_>,maps:&monkey_engine_core::persistent_index::NetworkGenerations,
        source:MapSource<'_>,rebuild:bool)->io::Result<serde_json::Value>{
        self.tick(controller)?;
        if controller.maintenance_blocked()||self.runtime.has_preview(){
            return Err(io::Error::new(io::ErrorKind::WouldBlock,"close reader; wait for confirmed idle"));
        }

        let activity=&mut self.activity;
        let runtime=&mut self.runtime;
        let mut last=None::<std::time::Instant>;
        let gate=|controller:&mut Controller<'_>|->io::Result<()>{
            if last.is_none_or(|t|t.elapsed()>=std::time::Duration::from_millis(500)){
                activity.poll(runtime,controller)?;last=Some(std::time::Instant::now());
            }
            if controller.maintenance_blocked()||runtime.has_preview(){
                return Err(io::Error::new(io::ErrorKind::WouldBlock,"read map maintenance paused"));
            }
            Ok(())
        };
        match source{
            MapSource::Local(index)=>monkey_engine_core::application_network::maintain_local_map(index,maps,controller,rebuild,gate),
            MapSource::Network(g,t)=>self.network.maintain_map(g,t,maps,controller,rebuild,gate),
        }
    }

    /// Verify or rebuild the private source preparation using the selected
    /// archive and its ordinary loose files. No native state is changed.
    pub fn network_stage_metadata(&mut self,controller:&mut Controller<'_>,generation:u64,title:usize,
        maps:&monkey_engine_core::persistent_index::NetworkGenerations,rebuild:bool)->io::Result<serde_json::Value>{
        self.tick(controller)?;
        if controller.maintenance_blocked()||self.runtime.has_preview(){
            return Err(io::Error::new(io::ErrorKind::WouldBlock,"close reader; wait for confirmed idle"));
        }
        // Loose-file preparation remains separate from map maintenance.
        let limit=controller.current_settings().disk_bytes;
        let mut last=std::time::Instant::now();
        let activity=&mut self.activity;
        let runtime=&mut self.runtime;
        self.network.prepare_source_cache(generation,title,maps,rebuild,limit,||{
            if last.elapsed()>=std::time::Duration::from_millis(500){
                activity.poll(runtime,controller)?;last=std::time::Instant::now();
            }
            if controller.maintenance_blocked()||runtime.has_preview(){
                return Err(io::Error::new(io::ErrorKind::WouldBlock,"source preparation paused"));
            }
            Ok(())
        })
    }

    pub fn reconnect_enabled(&self)->bool{
        self.network.config().enabled&&self.network.config().reconnect&&
            self.mounted_identity.as_ref().is_none_or(|id|id.source=="network")&&self.active_network_profile.as_ref()
            .is_some_and(|p|p.profile.0[0]&&p.profile.0[1])
    }

    /// One cooperative recovery step; never bypass source admission.
    /// Automatic recovery respects the operator's reconnect preference.
    pub fn network_recover(
        &mut self,controller:&mut Controller<'_>,automatic:bool,
    )->io::Result<Option<monkey_engine_core::storage::CopyRefresh>>{
        if automatic&&(!self.network.config().reconnect||self.active_network_profile.as_ref().is_some_and(|p|!p.profile.0[0]||!p.profile.0[1])){return Ok(None);}
        self.tick(controller)?;
        let result=monkey_engine_core::platform::background_step(&mut self.runtime,controller,|runtime,_|{
            let session=runtime.preview_mut().ok_or_else(||io::Error::other("archive not prepared"))?;
            if session.network_index().is_none(){return Err(io::Error::other("not a network preview"));}
            Ok(session.recover_missing_source())
        })?;
        Ok(result.flatten())
    }

    /// Check the current network reader's verified source availability.
    pub fn archive_source_status(&self)->Option<monkey_engine_core::offline_archive::TitleSourceStatus>{
        self.runtime.preview().and_then(|s|s.title_source_status())
    }
    /// Metadata-only preparation for an explicitly selected local archive.
    /// The caller validates the current owner-scoped catalogue selection.
    pub fn local_stage_metadata(&mut self,controller:&mut Controller<'_>,index:&std::path::Path,
        private_root:&std::path::Path,rebuild:bool)->io::Result<serde_json::Value>{
        self.tick(controller)?;
        if controller.maintenance_blocked()||self.runtime.has_preview(){
            return Err(io::Error::new(io::ErrorKind::WouldBlock,"close reader; wait for confirmed idle"));
        }
        if rebuild&&controller.title_cache_usage().is_none(){
            return Err(io::Error::new(io::ErrorKind::Unsupported,"private title cache unavailable"));
        }
        let session=self.open_local_catalogue(index,private_root)?;
        let identity=session.title_identity().ok_or_else(||io::Error::other("title geometry unavailable"))?;
        let before=controller.title_cached_blocks(identity);
        if rebuild{
            self.tick(controller)?;
            controller.invalidate_title_cache(identity).map_err(io::Error::other)?;
        }
        let staged=session.disk_index().ok_or_else(||io::Error::other("missing staged index"))?;
        Ok(serde_json::json!({"index_verified":true,"catalogue_verified":true,"index_bytes":staged.bytes,
            "reused":staged.reused,"rebuilt":rebuild&&before.is_some_and(|n|n>0),
            "reset_requested":rebuild,"blocks_before":before,"blocks_after":controller.title_cached_blocks(identity),
            "payload_verified":false,"launch_ready":false}))
    }
    /// Open the same checked, private on-disk catalogue used by metadata
    /// preparation. The web owner supplies a current, scoped source path.
    pub fn open_local_catalogue(&self,index:&std::path::Path,private_root:&std::path::Path)
        ->io::Result<monkey_engine_core::offline_archive::ArchiveSession>{
        let root=private_root.join("local-indexes-v1");
        match std::fs::create_dir(&root){Ok(())=>{},Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>{},Err(e)=>return Err(e)}
        if !std::fs::symlink_metadata(&root)?.is_dir(){return Err(io::Error::other("private local index root"));}
        let mut session=monkey_engine_core::offline_archive::ArchiveSession::open(index)?;
        session.prepare_disk_catalogue(&root,250_000,4_000_000)?;
        Ok(session)
    }

    pub fn network_source_status(&self)->Option<monkey_engine_core::offline_archive::TitleSourceStatus>{
        self.runtime.preview().filter(|s|s.network_index().is_some()).and_then(|s|s.title_source_status())
    }

    /// Explicit title cache rebuild. Existing cache bytes, source data and
    /// persistent write-budget charges are preserved by the Controller.
    pub fn network_rebuild_cache(&mut self,controller:&mut Controller<'_>)->io::Result<()>{
        self.tick(controller)?;
        let title=self.runtime.preview().filter(|s|s.network_index().is_some())
            .and_then(|s|s.title_identity()).ok_or_else(||io::Error::other("network title not prepared"))?;
        controller.invalidate_title_cache(title).map_err(io::Error::other)
    }

    /// The map namespace is held by the same application owner. Preview is
    /// read-only. Reclamation requires a fresh idle observation and no reader.
    pub fn network_old_cache(
        &mut self,controller:&mut Controller<'_>,
        maps:&monkey_engine_core::persistent_index::NetworkGenerations,clear:bool,
    )->io::Result<(usize,u64)>{
        if clear{
            self.tick(controller)?;
            if self.runtime.has_preview()||controller.maintenance_blocked(){
                return Err(io::Error::new(io::ErrorKind::WouldBlock,"close reader before maintenance"));
            }
        }
        if clear{
            // Check both namespaces before making either destructive change.
            maps.maintain_old(false)?;
            monkey_engine_core::application_network::maintain_source_preparation(maps,false)?;
        }
        let (indexes,index_bytes)=maps.maintain_old(clear)?;
        let (prepared,prepared_bytes)=monkey_engine_core::application_network::maintain_source_preparation(maps,clear)?;
        Ok((indexes.checked_add(prepared).ok_or_else(||io::Error::other("cache count overflow"))?,
            index_bytes.checked_add(prepared_bytes).ok_or_else(||io::Error::other("cache size overflow"))?))
    }

    pub fn network_pending_cache(
        &mut self,controller:&mut Controller<'_>,
        maps:&monkey_engine_core::persistent_index::NetworkGenerations,clear:bool,
    )->io::Result<(usize,u64)>{
        if clear{
            self.tick(controller)?;
            if self.runtime.has_preview()||controller.maintenance_blocked(){
                return Err(io::Error::new(io::ErrorKind::WouldBlock,"close reader before maintenance"));
            }
        }
        monkey_engine_core::persistent_index::maintain_pending(maps.indexes(),clear)
    }

    /// At most one explicit idle prefetch window, using the existing verified
    /// cache and reader. No worker/scheduler or foreground delay is introduced.
    /// A UI/event-loop owner must call this after its foreground response.
    pub fn network_prefetch_step(
        &mut self,controller:&mut Controller<'_>,
        selection:monkey_engine_core::application_data::Selection,offset:u64,length:usize,
    )->io::Result<bool>{
        if !self.network.config().prefetch||self.active_network_profile.as_ref().is_some_and(|p|!p.profile.0[2]){return Ok(false);}
        if !(1..=monkey_engine_core::application_data::MAX_READ).contains(&length)||
            offset.checked_add(length as u64).is_none_or(|end|end>selection.length){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"prefetch range"));
        }
        self.tick(controller)?;
        let result=monkey_engine_core::platform::background_step(&mut self.runtime,controller,|runtime,c|{
            if monkey_engine_core::application_data::selection(runtime)?!=selection{
                return Err(io::Error::other("selection changed"));
            }
            let session=runtime.preview_mut().ok_or_else(||io::Error::other("archive not prepared"))?;
            if session.network_index().is_none()||session.prepared_mode().is_none(){
                return Err(io::Error::other("network packed member not prepared"));
            }
            let bytes=c.warm_verified_ram(|c|session.read_selected(c,offset,length,false)).map_err(io::Error::other)?;
            if bytes.len()!=length{return Err(io::Error::other("incomplete prefetch"));}
            Ok(())
        })?;
        Ok(result.is_some())
    }

    /// Prepare a local archive preview through the shared engine and publish
    /// only after the selected member has been prepared.
    pub fn prepare_local_archive(
        &mut self,
        path: &std::path::Path,
        ordinal: u64,
        settings: monkey_engine_core::settings::Settings,
        limits: (usize, usize, usize),
    ) -> io::Result<()> {
        monkey_engine_core::application_data::prepare_local_preview(
            &mut self.runtime, path, ordinal, settings, limits.0, limits.1, limits.2,
        )
    }

    pub fn archive_preparation_status(
        &self,
    ) -> monkey_engine_core::application_data::PreparationStatus {
        monkey_engine_core::application_data::preparation_status(&self.runtime)
    }

    pub fn publish_archive_preview(
        &mut self,
        session: monkey_engine_core::offline_archive::ArchiveSession,
    ) -> io::Result<()> {
        if self.mounted_identity.is_some(){return Err(io::Error::other("close active title reader first"));}
        if session.selected().is_none()
            || session.prepared_member_identity().is_none()
            || (session.prepared_mode().is_none() && !session.loose_prepared())
        {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "archive member not prepared"));
        }
        self.runtime.publish_preview(session)
    }

    /// Publish an explicitly approved immutable Forge archive, after the
    /// existing title geometry and source admission have completed.
    /// Ordinary preview publication retains its verified-read policy.
    pub fn publish_forge_archive_preview(
        &mut self,
        mut session: monkey_engine_core::offline_archive::ArchiveSession,
    ) -> io::Result<()> {
        session.enable_forge_runtime().map_err(io::Error::other)?;
        self.publish_archive_preview(session)
    }

    /// Service an ordinary archive read batch through the current owner.
    pub fn read_archive_members(
        &mut self,
        controller: &mut Controller<'_>,
        generation: u64,
        requests: &[monkey_engine_core::offline_archive::MemberRead],
        config: &monkey_engine_core::offline_archive::MemberBatchConfig<'_>,
    ) -> io::Result<Vec<Vec<u8>>> {
        monkey_engine_core::application_data::read_members(
            &mut self.runtime, controller, generation, requests, config,
        )
    }

    pub fn archive_read_port<'a, 's>(
        &'a mut self,
        controller: &'a mut Controller<'s>,
    ) -> io::Result<monkey_engine_core::application_port::ReadPort<'a, 's, S>> {
        monkey_engine_core::application_port::ReadPort::open(&mut self.runtime, controller)
    }

    pub fn release_archive_preview(
        &mut self,
        checkpoint: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        if self.network_policy.is_some(){return Err(io::Error::other("use network release with controller"));}
        self.runtime.release_preview_after(checkpoint)?;
        self.mounted_identity=None;self.home_card.clear();Ok(())
    }

    /// Persist changed advisory observations only. An unavailable or invalid
    /// profile remains session-only and is never silently overwritten.
    pub fn checkpoint_network_learning(&mut self,controller:&Controller<'_>)->io::Result<bool>{
        let Some(active)=self.active_network_profile.as_mut()else{return Ok(false);};
        let Some(path)=active.learning_path.as_ref()else{return Ok(false);};
        let report=controller.learning_report();
        let blocks=controller.learning_block_changes();
        if report==active.initial_learning&&blocks==active.initial_blocks{return Ok(false);}
        controller.save_learning_state(path)?;
        active.initial_learning=report;active.initial_blocks=blocks;
        Ok(true)
    }
    pub fn persistent_network_learning(&self)->bool{
        self.active_network_profile.as_ref().is_some_and(|p|p.learning_path.is_some())
    }

    /// Release a profiled reader and restore the preceding session policy.
    /// Checkpoint failure leaves both the reader and its policy intact.
    pub fn release_network_preview(&mut self,controller:&mut Controller<'_>,checkpoint:impl FnOnce()->io::Result<()>)->io::Result<()>{
        let old=self.network_policy.ok_or_else(||io::Error::other("no network session policy"))?;
        self.checkpoint_network_learning(controller)?;
        self.runtime.release_preview_after(checkpoint)?;
        controller.clear_source_advice();controller.release_title_cache();controller.clear_ram();
        controller.restore_session_policy(old).map_err(io::Error::other)?;
        if let Some(profile)=self.active_network_profile.take(){
            controller.swap_session_learning(profile.old_learning);
            controller.set_server_assistance(profile.old_assistance);
        }
        self.network_policy=None;self.mounted_identity=None;self.home_card.clear();Ok(())
    }
}

#[cfg(test)]
#[test]
fn direct_io_does_not_select_ssd_preferences_for_usb(){
    let mut id=MountedIdentity{direct:true,source:"local",title_id:"PPSA12345".into(),source_key:String::new(),
        ordinal:None,catalogue_generation:1,local_replica:None};
    for (path,expected) in [("/data/game",true),("/user/game",true),("/mnt/usb0/game",false),("/database/game",false)]{
        id.source_key=path.into();
        assert_eq!(id.ssd_direct(),expected);
    }
    id.source_key="/data/game".into();
    id.source="network";
    assert!(!id.ssd_direct());
}
