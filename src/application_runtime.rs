// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared ordinary-data preview ownership and supported installed-application
//! lifecycle coordination for prepared archive previews and installed applications.
use crate::{controller::Controller,home_lifecycle::{ApplicationId,Event,HomeLifecycle,HomeService,State,Status}};
use crate::platform_activity::{ActivityMonitor,ActivityStatus,Observation,Subscription};
use crate::guard::NativeActivity;
use crate::title_mount::{Attachment,AttachmentState,AttachmentStatus,Presence};
use crate::{home_recovery::RestartHint,install_recovery::InstallHint};
use std::{io,path::PathBuf,time::Duration};

/// Default maximum age of a complete native activity snapshot.
/// A supported provider must refresh more frequently than this limit.
pub const PLATFORM_OBSERVATION_TIMEOUT:Duration=Duration::from_secs(5);

/// Read-only observations from the selected title's native install service.
/// Presence and content readiness are independent observations.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum InstallationEvidence{
    Unknown,
    Installing{raw_progress:Option<u32>},
    NotInstallingPresent,
    NotInstallingAbsent,
}
#[derive(Debug)]
pub enum InstallationRequestError{
    Rejected(io::Error),
    Uncertain(io::Error),
}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct InstallationStatus{
    pub generation:u64,
    pub title:ApplicationId,
    pub evidence:InstallationEvidence,
    pub request_accepted:bool,
    pub saw_active:bool,
    pub settled:bool,
}

/// Request lifecycle only; the OS owns actual process startup.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum LaunchOutcome{Accepted,Uncertain,Rejected,Started,Finished}
#[derive(Debug)]
pub enum LaunchRequestError{Rejected(io::Error),Uncertain(io::Error)}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct ExternalLaunchStatus{
    pub generation:u64,
    pub title:ApplicationId,
    pub outcome:LaunchOutcome,
}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct RuntimeStatus{
    pub preview_open:bool,
    /// Process-local observation counter, not a platform event credential.
    pub preview_generation:u64,
    pub home:Status,
    pub native_activity:Option<ActivityStatus>,
    pub installation:Option<InstallationStatus>,
    pub external_launch:Option<ExternalLaunchStatus>,
}

/// A process-local snapshot for a verified ordinary source replacement.
/// Valid for the current process and source replacement only.
#[derive(Debug,PartialEq,Eq)]
pub struct SourceChange{
    status:RuntimeStatus,
    source_generation:u64,
}

/// A single owner of ordinary read-session resources and Home state.
/// Ordinary previews and Home are exclusive unless an authorized native
/// adapter confirms the exact prepared archive attachment.
pub struct ApplicationRuntime<S,T>{
    home:HomeLifecycle<S>,
    preview:Option<T>,
    preview_generation:u64,
    activity:ActivityMonitor,
    home_hint:Option<PathBuf>,
    installation:Option<InstallationStatus>,
    installation_generation:u64,
    accepted_directory:Option<u64>,
    installation_hint:Option<PathBuf>,
    installation_recovery_failed:bool,
    external_launch:Option<ExternalLaunchStatus>,
    launch_generation:u64,
    archive_attachment:Option<AttachmentStatus>,
}
fn busy()->io::Error{io::Error::new(io::ErrorKind::WouldBlock,"finish current application or preview first")}
impl<S:HomeService,T> ApplicationRuntime<S,T>{
    pub fn new(service:S)->Self{
        Self{home:HomeLifecycle::new(service),preview:None,preview_generation:0,activity:ActivityMonitor::default(),home_hint:None,installation:None,installation_generation:0,accepted_directory:None,installation_hint:None,installation_recovery_failed:false,external_launch:None,launch_generation:0,archive_attachment:None}
    }
    /// Entry point for a supported platform service. Native activity is
    /// unknown until the adapter supplies a complete snapshot.
    /// No platform service is fabricated by this constructor.
    pub fn new_platform(service:S,c:&mut Controller<'_>)->io::Result<(Self,Subscription)>{
        if !service.available(){
            c.set_native_activity(NativeActivity::Unknown);
            return Err(io::Error::new(io::ErrorKind::Unsupported,"platform Home service unavailable"));
        }
        Self::new_observed(service,c)
    }
    /// Native observation can run before Home is implemented. Start with
    /// Unknown, never infer Idle from an absent Home service or foreground
    /// query. This constructor does not make Home available.
    pub fn new_observed(service:S,c:&mut Controller<'_>)->io::Result<(Self,Subscription)>{
        c.set_native_activity(NativeActivity::Unknown);
        let mut runtime=Self::new(service);
        runtime.activity=ActivityMonitor::with_timeout(PLATFORM_OBSERVATION_TIMEOUT)?;
        let subscription=runtime.begin_native_observation(c)?;
        Ok((runtime,subscription))
    }
    /// Start with a private identity hint. The trusted platform resolver must
    /// return the same installed identity or confirmed absence; the hint
    /// itself never proves installation or ownership. This does not launch.
    pub fn new_platform_with_recovery(
        service:S,c:&mut Controller<'_>,path:PathBuf,
        resolve:impl FnOnce(&ApplicationId)->io::Result<Option<ApplicationId>>,
    )->io::Result<(Self,Subscription)>{
        let (mut runtime,subscription)=Self::new_platform(service,c)?;
        if let Some(hint)=RestartHint::load(&path)?{
            match resolve(hint.application())?{
                Some(app) if &app==hint.application()=>{
                    let status=runtime.recover_observed(c,&app)?;
                    if status.state==State::Unregistered{hint.clear_matching(&path)?;}
                }
                Some(_)=>return Err(io::Error::new(io::ErrorKind::InvalidData,"resolved Home identity differs from restart hint")),
                None=>{hint.clear_matching(&path)?;}
            }
        }
        runtime.home_hint=Some(path);
        Ok((runtime,subscription))
    }
    /// Configure a distinct private installation journal before any requests.
    /// A recovered identity keeps maintenance blocked but never replays a request.
    /// The caller must exclusively own the journal path.
    pub fn enable_install_recovery(&mut self,c:&mut Controller<'_>,path:PathBuf)->io::Result<()>{
        if self.installation.is_some()||self.installation_hint.is_some(){return Err(busy());}
        // Keep the hold across controller replacement even if the private
        // journal cannot be read. The owner may retry recovery explicitly.
        let hint=match (||->io::Result<Option<InstallHint>>{
            let parent=path.parent().filter(|p|!p.as_os_str().is_empty())
                .ok_or_else(||io::Error::other("private installation journal parent required"))?;
            if !std::fs::symlink_metadata(parent)?.is_dir(){
                return Err(io::Error::other("private installation journal parent must be a directory"));
            }
            InstallHint::load(&path)
        })(){
            Ok(hint)=>hint,
            Err(e)=>{
                self.installation_recovery_failed=true;
                self.sync_guard(c);
                return Err(e);
            }
        };
        self.installation_recovery_failed=false;
        if let Some(hint)=hint{
            self.track_installation(c,hint.application().clone())?;
        }
        self.installation_hint=Some(path);
        self.sync_guard(c);
        Ok(())
    }
    pub fn install_recovery_enabled(&self)->bool{
        self.installation_hint.is_some()&&!self.installation_recovery_failed
    }
    fn clear_install_hint(&self,title:&ApplicationId)->io::Result<()>{
        if let Some(path)=&self.installation_hint{
            InstallHint::new(title.clone()).clear_matching(path)?;
        }
        Ok(())
    }
    pub fn status(&self)->RuntimeStatus{
        RuntimeStatus{preview_open:self.preview.is_some(),preview_generation:self.preview_generation,home:self.home.status(),native_activity:self.activity.status(),installation:self.installation.clone(),external_launch:self.external_launch.clone()}
    }
    pub fn home_status(&self)->Status{self.home.status()}
    pub fn preview(&self)->Option<&T>{self.preview.as_ref()}
    pub fn preview_mut(&mut self)->Option<&mut T>{self.preview.as_mut()}
    pub fn has_preview(&self)->bool{self.preview.is_some()}
    fn preview_allowed(&self)->io::Result<()>{
        if self.archive_attachment.is_none()&&matches!(self.home.status().state,State::Unavailable|State::Unregistered){Ok(())}else{Err(busy())}
    }
    /// The caller stages and validates the ordinary resource before publishing.
    /// Replacing it drops the old resource only after the gate succeeds.
    pub fn publish_preview(&mut self,prepared:T)->io::Result<()>{
        self.preview_allowed()?;
        if self.installation_blocks()||self.launch_pending(){return Err(busy());}
        let next=self.preview_generation.checked_add(1)
            .ok_or_else(||io::Error::other("preview generation exhausted"))?;
        self.preview=Some(prepared);
        self.preview_generation=next;Ok(())
    }
    /// Run the caller's existing persistence checkpoint before releasing any
    /// live resource. Failure preserves the preview and generation.
    /// This does not remove a platform registration or delete user data.
    pub fn release_preview_after(&mut self,checkpoint:impl FnOnce()->io::Result<()>)->io::Result<()>{
        self.preview_allowed()?;
        let next=if self.preview.is_some(){
            self.preview_generation.checked_add(1)
                .ok_or_else(||io::Error::other("preview generation exhausted"))?
        }else{self.preview_generation};
        checkpoint()?;
        if self.preview.take().is_some(){self.preview_generation=next;}
        Ok(())
    }
    /// Use only after the owner has already completed its checkpoint.
    pub fn release_preview(&mut self)->io::Result<()>{
        self.release_preview_after(||Ok(()))
    }
    fn activity_blocks(&self)->bool{
        self.activity.status().is_some_and(|s|s.activity!=NativeActivity::Idle)
    }
    fn require_idle(&self,c:&mut Controller<'_>)->io::Result<()>{
        self.sync_guard(c);
        if self.preview.is_some()||self.home.maintenance_blocked()||
            self.activity_blocks()||c.maintenance_blocked(){Err(busy())}else{Ok(())}
    }
    fn source_change_allowed(&self,c:&Controller<'_>)->io::Result<()>{
        self.preview_allowed()?;
        if !self.has_preview()||self.activity_blocks()||self.installation_blocks()||self.launch_pending()||c.maintenance_blocked(){
            return Err(busy());
        }
        Ok(())
    }
    /// Begin a replacement of an existing ordinary preview. The caller
    /// must separately validate identity and source bytes, then publish
    /// using the same controller and unchanged observation snapshot.
    pub fn begin_source_change(&self,c:&Controller<'_>)->io::Result<SourceChange>{
        self.source_change_allowed(c)?;
        Ok(SourceChange{status:self.status(),source_generation:c.source_generation()})
    }
    /// Consume the snapshot only after successful candidate verification.
    /// No source files, platform registrations or cache contents are removed.
    pub fn commit_source_change(&mut self,c:&Controller<'_>,change:SourceChange,prepared:T)->io::Result<()>{
        self.source_change_allowed(c)?;
        if change.status!=self.status()||change.source_generation!=c.source_generation(){
            return Err(io::Error::other("source change snapshot is stale"));
        }
        self.publish_preview(prepared)
    }
    /// Refresh before maintenance or source operations in the platform loop,
    /// including when no event arrives. This propagates an expired snapshot
    /// as Unknown without requiring the failed provider to send a message.
    pub fn sync_guard(&self,c:&mut Controller<'_>){
        c.sync_home_lifecycle(&self.home);
        c.set_installation_busy(self.installation_blocks());
        c.set_launch_pending(self.launch_pending()||self.archive_attachment.is_some());
        if let Some(state)=self.activity.status(){c.set_native_activity(state.activity);}
    }
    pub fn installation_blocks(&self)->bool{
        self.installation_recovery_failed||self.installation.as_ref().is_some_and(|s|!s.settled)
    }
    /// Track an explicitly selected installation before it can affect the
    /// background scheduler. Never replace an unresolved operation.
    pub fn track_installation(&mut self,c:&mut Controller<'_>,title:ApplicationId)->io::Result<u64>{
        self.sync_guard(c);
        if self.installation_blocks(){return Err(busy());}
        if !crate::title_profiles::valid_id(title.as_str()){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"invalid installation title ID"));
        }
        let generation=self.installation_generation.checked_add(1)
            .ok_or_else(||io::Error::other("installation generation exhausted"))?;
        self.installation_generation=generation;
        self.accepted_directory=None;
        self.installation=Some(InstallationStatus{generation,title,evidence:InstallationEvidence::Unknown,request_accepted:false,saw_active:false,settled:false});
        self.sync_guard(c);
        Ok(generation)
    }
    /// Refresh one tracked install using a synchronous authoritative query.
    /// No disappearance, progress value, or initial idle sample alone can
    /// prove an accepted request has finished. Unknown preserves the hold.
    pub fn poll_installation(&mut self,c:&mut Controller<'_>,generation:u64,
        query:impl FnOnce(&ApplicationId)->io::Result<InstallationEvidence>)->io::Result<InstallationStatus>{
        self.sync_guard(c);
        let state=self.installation.as_mut().filter(|s|s.generation==generation&&!s.settled)
            .ok_or_else(||io::Error::other("stale or settled installation"))?;
        let result=query(&state.title);
        state.evidence=result.as_ref().copied().unwrap_or(InstallationEvidence::Unknown);
        if matches!(state.evidence,InstallationEvidence::Installing{..}){state.saw_active=true;}
        let terminal=(state.saw_active&&matches!(state.evidence,
            InstallationEvidence::NotInstallingPresent|InstallationEvidence::NotInstallingAbsent))
            ||(self.accepted_directory==Some(generation)&&state.request_accepted&&
                state.evidence==InstallationEvidence::NotInstallingPresent);
        let title=state.title.clone();
        if terminal{
            self.clear_install_hint(&title)?;
            if let Some(state)=self.installation.as_mut(){state.settled=true;}
        }
        self.sync_guard(c);
        result.map(|_|self.installation.as_ref().expect("tracked install").clone())
    }
    /// Single application-owner Install action for the currently selected
    /// standard package. Uses the existing journal and runtime lifecycle.
    pub fn request_selected_installation(&mut self,c:&mut Controller<'_>,
        library:&crate::library_manager::Library,generation:u64,
        candidate:&crate::library_manager::PackageCandidate,
        request:impl FnOnce(&std::path::Path,&ApplicationId)->Result<(),InstallationRequestError>)->io::Result<u64>{
        library.validate_package_selection(generation,candidate)?;
        self.request_installation(c,candidate,request)
    }
    /// Submit an installation request to the platform service.
    /// Package acceptance is determined by the service.
    /// A failed or ambiguous service call leaves a tracked hold.
    pub fn request_installation(&mut self,c:&mut Controller<'_>,
        candidate:&crate::library_manager::PackageCandidate,
        request:impl FnOnce(&std::path::Path,&ApplicationId)->Result<(),InstallationRequestError>)->io::Result<u64>{
        self.require_idle(c)?;
        if !self.activity.status().is_some_and(|s|s.activity==NativeActivity::Idle){
            return Err(busy());
        }
        let metadata=candidate.metadata.as_ref().ok_or_else(||io::Error::other("package header unavailable"))?;
        let title=ApplicationId::new(metadata.title_id.as_deref().ok_or_else(||io::Error::other("package title unavailable"))?)?;
        if !candidate.path.is_absolute()||candidate.recheck()!=crate::library_manager::PackageState::HeaderMatched{
            return Err(io::Error::other("package source changed or invalid"));
        }
        // Header work can take time; recheck the activity veto immediately
        // before handing an explicit request to the platform service.
        self.require_idle(c)?;
        self.submit_installation(c,title,|id|request(&candidate.path,id))
    }
    /// Submit a directory that the platform owner has already validated.
    /// The callback returns true only for immediate, verified OS completion.
    pub fn register_local_directory(&mut self,c:&mut Controller<'_>,title:ApplicationId,
        request:impl FnOnce(&ApplicationId)->Result<bool,InstallationRequestError>)->io::Result<u64>{
        self.require_idle(c)?;
        if !self.install_recovery_enabled()||!crate::title_profiles::valid_id(title.as_str())||
            !self.activity.status().is_some_and(|s|s.activity==NativeActivity::Idle){return Err(busy());}
        let mut confirmed=false;
        let generation=self.submit_installation(c,title,|id|{
            confirmed=request(id)?;Ok(())
        })?;
        self.accepted_directory=Some(generation);
        if confirmed{
            self.reconcile_installation(c,generation,|_|Ok(Some(InstallationEvidence::NotInstallingPresent)))?;
        }
        Ok(generation)
    }
    fn submit_installation(&mut self,c:&mut Controller<'_>,title:ApplicationId,
        request:impl FnOnce(&ApplicationId)->Result<(),InstallationRequestError>)->io::Result<u64>{
        let generation=self.track_installation(c,title.clone())?;
        if let Some(path)=&self.installation_hint{
            // A failed persistence call prevents any native request.
            // Retain the hold because publication may have succeeded.
            InstallHint::new(title.clone()).save(path)?;
        }
        // Persistence may have taken longer than the observation lifetime.
        // No service request has been sent yet. Do not reuse expired Idle.
        if !self.activity.status().is_some_and(|s|s.activity==NativeActivity::Idle){
            self.clear_install_hint(&title)?;
            if let Some(state)=self.installation.as_mut(){state.settled=true;}
            self.sync_guard(c);
            return Err(busy());
        }
        match request(&title){
            Ok(())=>{
                if let Some(state)=self.installation.as_mut(){state.request_accepted=true;}
                Ok(generation)
            }
            Err(InstallationRequestError::Rejected(e))=>{
                // The adapter guarantees no native install request was sent.
                // Keep no artificial hold; never infer installation evidence.
                self.clear_install_hint(&title)?;
                if let Some(state)=self.installation.as_mut(){state.settled=true;}
                self.sync_guard(c);Err(e)
            }
            Err(InstallationRequestError::Uncertain(e))=>Err(e),
        }
    }
    /// Resolve a tracked install using a trusted terminal result from the
    /// OS's job service. This is separate from a title-presence query;
    /// the provider must correlate the exact request, including after restart.
    /// Unknown or nonterminal evidence cannot clear the durable hint.
    pub fn reconcile_installation(&mut self,c:&mut Controller<'_>,generation:u64,
        terminal:impl FnOnce(&ApplicationId)->io::Result<Option<InstallationEvidence>>)->io::Result<bool>{
        self.sync_guard(c);
        let state=self.installation.as_ref().filter(|s|s.generation==generation&&!s.settled)
            .ok_or_else(||io::Error::other("stale or settled installation"))?;
        let title=state.title.clone();
        let Some(evidence)=terminal(&title)?else{return Ok(false);};
        if !matches!(evidence,InstallationEvidence::NotInstallingPresent|InstallationEvidence::NotInstallingAbsent){
            return Err(io::Error::other("nonterminal installation result"));
        }
        self.clear_install_hint(&title)?;
        if let Some(state)=self.installation.as_mut(){state.evidence=evidence;state.settled=true;}
        self.sync_guard(c);
        Ok(true)
    }
    pub fn launch_pending(&self)->bool{
        self.external_launch.as_ref().is_some_and(|s|matches!(s.outcome,LaunchOutcome::Accepted|LaunchOutcome::Uncertain|LaunchOutcome::Started))
    }
    /// Explicit standard launch of an OS-installed application, independent
    /// of the original package path and extension. A fresh query confirms
    /// presence before submitting the launch request to the OS.
    pub fn request_observed_installed_launch(&mut self,c:&mut Controller<'_>,title:&ApplicationId,
        observe:impl FnOnce(&ApplicationId)->io::Result<InstallationEvidence>,
        request:impl FnOnce(&ApplicationId)->Result<(),LaunchRequestError>)->io::Result<()>{
        self.require_idle(c)?;
        if !self.activity.status().is_some_and(|s|s.activity==NativeActivity::Idle)||
            !crate::title_profiles::valid_id(title.as_str()){
            return Err(busy());
        }
        if observe(title)?!=InstallationEvidence::NotInstallingPresent{
            return Err(io::Error::other("installed title not confirmed"));
        }
        // Rechecks the existing guard after observation, then invalidates
        // Idle before the actual OS request. Never retries automatically.
        self.request_external_launch(c,title,request)
    }
    /// Launch an already installed title through an ordinary OS service.
    /// No Home registration is created, and success is only request
    /// acceptance. The platform may replace this process on success.
    /// A tracked Home application must use its own lifecycle instead.
    pub fn request_external_launch(&mut self,c:&mut Controller<'_>,title:&ApplicationId,
        request:impl FnOnce(&ApplicationId)->Result<(),LaunchRequestError>)->io::Result<()>{
        self.require_idle(c)?;
        if !matches!(self.home.status().state,State::Unavailable|State::Unregistered)||
            !self.activity.status().is_some_and(|s|s.activity==NativeActivity::Idle)||
            !crate::title_profiles::valid_id(title.as_str()){
            return Err(busy());
        }
        // Invalidate Idle before the service can start a new application.
        // Only a new authoritative observation may permit maintenance.
        let generation=self.launch_generation.checked_add(1)
            .ok_or_else(||io::Error::other("launch generation exhausted"))?;
        self.begin_native_observation(c)?;
        self.launch_generation=generation;
        self.external_launch=Some(ExternalLaunchStatus{generation,title:title.clone(),outcome:LaunchOutcome::Uncertain});
        self.sync_guard(c);
        let (outcome,result)=match request(title){
            Ok(())=>(LaunchOutcome::Accepted,Ok(())),
            Err(LaunchRequestError::Rejected(e))=>(LaunchOutcome::Rejected,Err(e)),
            Err(LaunchRequestError::Uncertain(e))=>(LaunchOutcome::Uncertain,Err(e)),
        };
        if let Some(state)=self.external_launch.as_mut(){state.outcome=outcome;}
        self.sync_guard(c);
        result
    }
    /// An authoritative service must correlate the exact request. An
    /// idle sample or an unrelated foreground application is insufficient.
    /// No request is replayed. A started application holds maintenance
    /// until its correlated exit or terminal failure is confirmed.
    pub fn reconcile_external_launch(&mut self,c:&mut Controller<'_>,title:&ApplicationId,generation:u64,
        outcome:LaunchOutcome)->io::Result<()>{
        self.sync_guard(c);
        let state=self.external_launch.as_mut().filter(|s|s.generation==generation&&s.title==*title)
            .ok_or_else(||io::Error::other("stale launch result"))?;
        let valid=matches!((state.outcome,outcome),
            (LaunchOutcome::Accepted|LaunchOutcome::Uncertain,LaunchOutcome::Started|LaunchOutcome::Rejected|LaunchOutcome::Finished)|
            (LaunchOutcome::Started,LaunchOutcome::Finished));
        if !valid{return Err(io::Error::other("invalid launch transition"));}
        state.outcome=outcome;
        self.sync_guard(c);
        Ok(())
    }
    pub fn native_observation_expired(&self)->bool{self.activity.expired()}
    pub fn begin_native_observation(&mut self,c:&mut Controller<'_>)->io::Result<Subscription>{
        let result=self.activity.begin();self.sync_guard(c);result
    }
    pub fn observe_native_activity(&mut self,c:&mut Controller<'_>,observation:Observation)->io::Result<()>{
        let result=self.activity.observe(observation);self.sync_guard(c);result
    }
    pub fn native_observation_lost(&mut self,c:&mut Controller<'_>,subscription:Subscription)->io::Result<()>{
        let result=self.activity.disconnected(subscription);self.sync_guard(c);result
    }
    /// A trusted adapter must independently resolve the persisted hint to a
    /// currently installed ID before calling this read-only recovery method.
    /// Recovery never restores ownership or triggers launch.
    pub fn recover_observed(&mut self,c:&mut Controller<'_>,app:&ApplicationId)->io::Result<Status>{
        if self.preview.is_some(){return Err(busy());}
        let result=self.home.recover_observed(app);self.sync_guard(c);result
    }
    /// Only a supported service resolving an already installed application
    /// may supply this identity. The browser does not call this interface.
    pub fn register_installed(&mut self,c:&mut Controller<'_>,app:&ApplicationId)->io::Result<()>{
        self.require_idle(c)?;
        self.register_home_with_hint(c,app)
    }
    fn register_home_with_hint(&mut self,c:&mut Controller<'_>,app:&ApplicationId)->io::Result<()>{
        // Persist an identity-only intent before a potentially uncertain
        // service mutation. A failed checkpoint prevents the service call.
        if self.home.status().state==State::Unregistered{
            if let Some(path)=&self.home_hint{
                let hint=RestartHint::new(app.clone());
                match RestartHint::load(path)?{
                    Some(existing) if existing!=hint=>return Err(io::Error::other("unresolved different Home identity")),
                    Some(_)=>{},
                    None=>hint.save(path)?,
                }
            }
        }
        let result=self.home.register(app);self.sync_guard(c);
        if self.home.status().state==State::Unregistered{
            self.clear_home_hint(Some(app.clone()))?;
        }
        result
    }
    pub fn launch_installed(&mut self,c:&mut Controller<'_>)->io::Result<u64>{
        self.require_idle(c)?;
        let app=self.home.status().application;
        let result=self.home.request_launch();self.sync_guard(c);
        if self.home.status().state==State::Unregistered{self.clear_home_hint(app)?;}
        result
    }
    pub fn unregister_installed(&mut self,c:&mut Controller<'_>)->io::Result<()>{
        self.require_idle(c)?;
        let app=self.home.status().application;
        let result=self.home.unregister();self.sync_guard(c);result?;
        self.clear_home_hint(app)
    }
    fn clear_home_hint(&self,app:Option<ApplicationId>)->io::Result<()>{
        if let (Some(path),Some(app))=(&self.home_hint,app){
            RestartHint::new(app).clear_matching(path)?;
        }
        Ok(())
    }
    pub fn detach_observed(&mut self,c:&mut Controller<'_>)->io::Result<()>{
        self.require_idle(c)?;
        let app=self.home.status().application;
        let result=self.home.detach_existing();self.sync_guard(c);result?;
        self.clear_home_hint(app)
    }
    /// Recovery and trusted events must remain possible while maintenance is
    /// paused. Synchronize the Home veto even after a failed service mutation.
    pub fn reconcile_registration(&mut self,c:&mut Controller<'_>)->io::Result<Status>{
        let app=self.home.status().application;
        let result=self.home.reconcile_registration();self.sync_guard(c);
        let status=result?;
        if status.state==State::Unregistered{self.clear_home_hint(app)?;}
        Ok(status)
    }
    pub fn observe_home_start(&mut self,c:&mut Controller<'_>,app:&ApplicationId)->io::Result<u64>{
        if self.preview.is_some()&&!self.archive_attachment.as_ref().is_some_and(|a|
            a.state==AttachmentState::Confirmed&&a.binding.application==*app&&a.binding.reader_generation==self.preview_generation){
            return Err(busy());
        }
        let result=self.home.observe_home_start(app);self.sync_guard(c);result
    }
    pub fn observe(&mut self,c:&mut Controller<'_>,app:&ApplicationId,generation:u64,event:Event)->io::Result<State>{
        let result=self.home.observe(app,generation,event);self.sync_guard(c);result
    }
    /// Platform adapter path for consecutive lifecycle observations.
    /// Always refresh the existing guard, including rejected events.
    pub fn observe_ordered(&mut self,c:&mut Controller<'_>,app:&ApplicationId,generation:u64,
        sequence:u64,event:Event)->io::Result<State>{
        let result=self.home.observe_ordered(app,generation,sequence,event);
        self.sync_guard(c);result
    }
}

impl<S:HomeService> ApplicationRuntime<S,crate::offline_archive::ArchiveSession>{
    pub fn archive_home_available(&self)->bool{self.home.archive_attachment_available()}
    pub fn archive_attachment_status(&self)->Option<&AttachmentStatus>{self.archive_attachment.as_ref()}

    /// Check the exact reader without asking the platform to change Home.
    pub fn check_archive_reader(&mut self,c:&mut Controller<'_>,generation:u64,app:&ApplicationId)->io::Result<()>{
        if self.archive_attachment.is_some(){return Err(busy());}
        self.sync_guard(c);
        self.attached_idle()?;
        self.archive_binding(c,generation,app).map(|_|())
    }

    fn archive_binding(&mut self,c:&mut Controller<'_>,generation:u64,app:&ApplicationId)->io::Result<Attachment>{
        use crate::title_mount::TitlePort;
        // Identity comes from the actual prepared namespace, never a browser
        // path or an independently chosen installed title.
        let title=self.preview().and_then(|p|p.title_identity()).ok_or_else(||io::Error::other("title identity unavailable"))?;
        let mut port=TitlePort::open(self,c,generation)?;
        crate::monkey_vfs::check_home(&mut port,app.as_str())?;
        Ok(Attachment{application:app.clone(),reader_generation:generation,title})
    }
    fn attached_idle(&self)->io::Result<()>{
        if !self.activity.status().is_some_and(|s|s.activity==NativeActivity::Idle)||
            self.installation_blocks()||self.launch_pending()||self.home.maintenance_blocked(){
            return Err(busy());
        }
        Ok(())
    }
    /// Confirmed native attach and Home registration are distinct steps.
    /// No default backend can claim support; the provider must independently
    /// resolve the installed identity and confirm its filesystem attachment.
    pub fn mount_archive_home(&mut self,c:&mut Controller<'_>,generation:u64,app:&ApplicationId)->io::Result<Status>{
        if !self.archive_home_available(){return Err(io::Error::new(io::ErrorKind::Unsupported,"native archive attachment service unavailable"));}
        self.sync_guard(c);
        self.attached_idle()?;
        let binding=self.archive_binding(c,generation,app)?;
        self.sync_guard(c);self.attached_idle()?;
        if let Some(active)=&self.archive_attachment{
            if active.binding!=binding||active.state!=AttachmentState::Confirmed{return Err(busy());}
        }else{
            if c.maintenance_blocked()||self.home.status().state!=State::Unregistered{return Err(busy());}
            if self.home.observe_archive_attachment(&binding)?!=Presence::Absent{
                return Err(io::Error::other("existing or foreign native attachment"));
            }
            self.attached_idle()?;
            // Once a mutation is attempted, retain the reader even when its
            // outcome is ambiguous. Explicit close/reconciliation is required.
            self.archive_attachment=Some(AttachmentStatus{binding:binding.clone(),state:AttachmentState::Uncertain});
            self.sync_guard(c);
            self.home.attach_archive(&binding)?;
        }
        if !matches!(self.home.observe_archive_attachment(&binding),Ok(Presence::Exact)){
            if let Some(a)=self.archive_attachment.as_mut(){a.state=AttachmentState::Uncertain;}
            return Err(io::Error::other("native archive attachment not confirmed"));
        }
        if let Some(a)=self.archive_attachment.as_mut(){a.state=AttachmentState::Confirmed;}
        self.attached_idle()?;
        self.register_home_with_hint(c,app)?;
        Ok(self.home.status())
    }
    /// Recheck the live provider before attributing foreground evidence.
    pub fn confirm_archive_attachment(&mut self,c:&mut Controller<'_>,generation:u64)->io::Result<()>{
        let active=self.archive_attachment.as_ref().filter(|a|
            a.binding.reader_generation==generation&&generation==self.preview_generation)
            .ok_or_else(||io::Error::other("confirmed archive attachment required"))?;
        if !matches!(self.home.observe_archive_attachment(&active.binding),Ok(Presence::Exact)){
            if let Some(a)=self.archive_attachment.as_mut(){a.state=AttachmentState::Uncertain;}
            self.sync_guard(c);
            return Err(io::Error::other("native archive attachment not confirmed"));
        }
        if let Some(a)=self.archive_attachment.as_mut(){a.state=AttachmentState::Confirmed;}
        Ok(())
    }
    /// Launch must use the exact still-attached reader, never fall back to
    /// unrelated installed-title launch or claim that a request is a start.
    pub fn launch_archive_home(&mut self,c:&mut Controller<'_>,generation:u64)->io::Result<u64>{
        self.attached_idle()?;
        let active=self.archive_attachment.clone().filter(|a|a.state==AttachmentState::Confirmed&&
            a.binding.reader_generation==generation&&generation==self.preview_generation)
            .ok_or_else(||io::Error::other("confirmed archive attachment required"))?;
        let home=self.home.status();
        if home.state!=State::Registered||home.application.as_ref()!=Some(&active.binding.application){return Err(busy());}
        if self.archive_binding(c,generation,&active.binding.application)?!=active.binding{
            return Err(io::Error::other("prepared reader identity changed"));
        }
        self.confirm_archive_attachment(c,generation)?;
        self.attached_idle()?;
        let result=self.home.request_archive_launch(&active.binding);
        self.sync_guard(c);
        if self.home.status().state==State::Unregistered{self.clear_home_hint(Some(active.binding.application))?;}
        result
    }
    /// Explicit unmount: keep the prepared reader and all source/cache files
    /// until Home is inactive and the provider confirms attachment absence.
    /// An observed external Home registration must never be removed.
    pub fn detach_archive_home(&mut self,c:&mut Controller<'_>,generation:u64)->io::Result<()>{
        let active=self.archive_attachment.clone().filter(|a|a.binding.reader_generation==generation&&
            generation==self.preview_generation).ok_or_else(||io::Error::other("stale archive attachment"))?;
        if !self.activity.status().is_some_and(|s|s.activity==NativeActivity::Idle)||
            self.installation_blocks()||self.launch_pending(){return Err(busy());}
        let mut home=self.home.status();
        if home.application.as_ref().is_some_and(|id|id!=&active.binding.application){return Err(busy());}
        // Check ownership before touching Home. A provider restart can
        // replace a binding while keeping the same installed title ID.
        match self.home.observe_archive_attachment(&active.binding){
            Ok(Presence::Exact|Presence::Absent)=>{},
            other=>{
                if let Some(a)=self.archive_attachment.as_mut(){a.state=AttachmentState::Uncertain;}
                self.sync_guard(c);
                return Err(other.err().unwrap_or_else(||io::Error::other("foreign attachment; Home unchanged")));
            }
        }
        if home.state==State::RegistrationUnknown{
            let observed=self.home.reconcile_registration();self.sync_guard(c);
            home=observed?;
        }
        self.attached_idle()?;
        match home.state{
            State::Registered=>{
                let result=match home.ownership{
                    crate::home_lifecycle::Ownership::Owned=>self.home.unregister(),
                    crate::home_lifecycle::Ownership::Observed=>self.home.detach_existing(),
                    _=>Err(busy()),
                };
                self.sync_guard(c);result?;
            }
            State::Unregistered=>{},
            _=>return Err(busy()),
        }
        self.clear_home_hint(Some(active.binding.application.clone()))?;
        if let Some(a)=self.archive_attachment.as_mut(){a.state=AttachmentState::Uncertain;}
        let observed=self.home.observe_archive_attachment(&active.binding)?;
        match observed{
            Presence::Absent=>{},
            Presence::Exact=>{
                self.attached_idle()?;
                // A failed reply can follow an effective detach. Read back once
                // without replaying the mutation or trusting an unrelated binding.
                let request=self.home.detach_archive(&active.binding);
                match self.home.observe_archive_attachment(&active.binding){
                    Ok(Presence::Absent)=>{},
                    Err(e)=>return Err(e),
                    Ok(Presence::Foreign)=>return Err(io::Error::other("foreign attachment; not removed")),
                    Ok(Presence::Exact)=>return Err(request.err().unwrap_or_else(||
                        io::Error::other("native archive detach not confirmed"))),
                }
            }
            Presence::Foreign=>return Err(io::Error::other("foreign attachment; not removed")),
        }
        self.archive_attachment=None;self.sync_guard(c);Ok(())
    }
}

#[cfg(test)]
mod tests{
    #[test]
    fn observations_can_start_without_home_and_preserve_veto(){
        use crate::{home_lifecycle::UnavailableService,settings::Settings,source_catalog::SourceCatalog};
        let mut c=Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap();
        let (mut r,sub)=ApplicationRuntime::<_,u8>::new_observed(UnavailableService,&mut c).unwrap();
        assert_eq!(r.home_status().state,State::Unavailable);
        assert!(c.maintenance_blocked());
        r.observe_native_activity(&mut c,Observation{subscription:sub,sequence:1,activity:NativeActivity::Running}).unwrap();
        assert!(c.maintenance_blocked());
        r.native_observation_lost(&mut c,sub).unwrap();
        assert!(c.maintenance_blocked());
        assert!(r.observe_native_activity(&mut c,Observation{subscription:sub,sequence:2,activity:NativeActivity::Idle}).is_err());
        assert!(c.maintenance_blocked());
        let next=r.begin_native_observation(&mut c).unwrap();
        r.observe_native_activity(&mut c,Observation{subscription:next,sequence:1,activity:NativeActivity::Idle}).unwrap();
        assert!(!c.maintenance_blocked());
        assert_eq!(r.home_status().state,State::Unavailable);
    }

    use super::*;
    use crate::{home_lifecycle::{Ownership,UnavailableService},settings::Settings,source_catalog::SourceCatalog};
    use std::{cell::Cell,rc::Rc};
    struct Resource(Rc<Cell<usize>>);
    impl Drop for Resource{fn drop(&mut self){self.0.set(self.0.get()+1);}}
    #[derive(Default)]
    struct Service{registered:Option<ApplicationId>,ambiguous:bool}
    impl HomeService for Service{
        fn available(&self)->bool{true}
        fn is_registered(&mut self,app:&ApplicationId)->io::Result<bool>{Ok(self.registered.as_ref()==Some(app))}
        fn register(&mut self,app:&ApplicationId)->io::Result<()>{
            self.registered=Some(app.clone());
            if self.ambiguous{Err(io::Error::other("uncertain registration"))}else{Ok(())}
        }
        fn unregister(&mut self,app:&ApplicationId)->io::Result<()>{
            if self.registered.as_ref()==Some(app){self.registered=None;}Ok(())
        }
        fn request_launch(&mut self,_:&ApplicationId)->io::Result<()>{Ok(())}
    }
    fn controller()->Controller<'static>{
        Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap()
    }
    #[test]fn preview_checkpoint_and_replacement_release_exactly_once(){
        let mut runtime=ApplicationRuntime::new(UnavailableService);
        let dropped=Rc::new(Cell::new(0));
        runtime.publish_preview(Resource(dropped.clone())).unwrap();
        let before=runtime.status();
        assert!(runtime.release_preview_after(||Err(io::Error::other("checkpoint failed"))).is_err());
        assert_eq!(runtime.status(),before);assert_eq!(dropped.get(),0);
        runtime.publish_preview(Resource(dropped.clone())).unwrap();
        assert_eq!(dropped.get(),1);assert_eq!(runtime.status().preview_generation,2);
        runtime.release_preview().unwrap();runtime.release_preview().unwrap();
        assert_eq!(dropped.get(),2);assert_eq!(runtime.status().preview_generation,3);
        assert!(!runtime.has_preview());
        let mut c=controller();let app=ApplicationId::new("sample.app").unwrap();
        assert!(runtime.register_installed(&mut c,&app).is_err());
        assert_eq!(runtime.home_status().state,State::Unavailable);
    }
    #[test]fn installation_tracking_holds_across_unknown_and_controller_replacement(){
        let mut c=controller();
        let mut runtime=ApplicationRuntime::<_,u8>::new(UnavailableService);
        let title=ApplicationId::new("PPSA12345").unwrap();
        let generation=runtime.track_installation(&mut c,title.clone()).unwrap();
        assert!(c.installation_busy());
        assert!(runtime.publish_preview(1).is_err());
        let s=runtime.poll_installation(&mut c,generation,|id|{
            assert_eq!(id,&title);Ok(InstallationEvidence::NotInstallingAbsent)
        }).unwrap();
        assert!(!s.settled);assert!(c.maintenance_blocked());
        assert!(runtime.poll_installation(&mut c,generation+1,|_|panic!("stale query")).is_err());
        runtime.poll_installation(&mut c,generation,|_|Ok(InstallationEvidence::Installing{raw_progress:Some(12)})).unwrap();
        assert!(runtime.poll_installation(&mut c,generation,|_|Err(io::Error::other("service lost"))).is_err());
        let mut c=controller();runtime.sync_guard(&mut c);
        assert!(c.installation_busy());
        c.set_maintenance_paused(true);
        let s=runtime.poll_installation(&mut c,generation,|_|Ok(InstallationEvidence::NotInstallingPresent)).unwrap();
        assert!(s.settled);assert!(!c.installation_busy());assert!(c.maintenance_blocked());
        c.set_maintenance_paused(false);assert!(!c.maintenance_blocked());
        assert!(runtime.poll_installation(&mut c,generation,|_|panic!("settled query")).is_err());
    }
    #[test]fn installation_recovery_never_replays_and_requires_terminal_evidence(){
        let root=std::env::temp_dir().join(format!("monkey-install-recovery-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&root).unwrap();
        let path=root.join("install");
        let title=ApplicationId::new("PPSA12345").unwrap();
        InstallHint::new(title.clone()).save(&path).unwrap();
        let mut c=controller();
        let mut runtime=ApplicationRuntime::<_,u8>::new(UnavailableService);
        runtime.enable_install_recovery(&mut c,path.clone()).unwrap();
        let status=runtime.status().installation.unwrap();
        assert_eq!(status.title,title);
        assert!(!status.request_accepted);
        assert!(c.installation_busy());
        let g=status.generation;
        assert!(!runtime.poll_installation(&mut c,g,|_|Ok(InstallationEvidence::NotInstallingPresent)).unwrap().settled);
        assert!(!runtime.reconcile_installation(&mut c,g,|_|Ok(None)).unwrap());
        assert!(runtime.reconcile_installation(&mut c,g,|_|Ok(Some(InstallationEvidence::Unknown))).is_err());
        assert!(path.exists());
        assert!(runtime.reconcile_installation(&mut c,g,|id|{
            assert_eq!(id,&title);Ok(Some(InstallationEvidence::NotInstallingPresent))
        }).unwrap());
        assert!(!path.exists());
        assert!(!c.installation_busy());
        std::fs::write(&path,b"invalid").unwrap();
        let mut r=ApplicationRuntime::<_,u8>::new(UnavailableService);
        assert!(r.enable_install_recovery(&mut c,path.clone()).is_err());
        let mut c=controller();
        r.sync_guard(&mut c);
        assert!(c.installation_busy());
        std::fs::remove_file(path).unwrap();std::fs::remove_dir(root).unwrap();
    }
    #[test]fn invalid_install_journal_parent_blocks_and_can_be_retried(){
        let root=std::env::temp_dir().join(format!("monkey-install-parent-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&root).unwrap();
        let private=root.join("private");
        let path=private.join("install");
        let mut c=controller();
        let mut runtime=ApplicationRuntime::<_,u8>::new(UnavailableService);
        assert!(runtime.enable_install_recovery(&mut c,path.clone()).is_err());
        assert!(!runtime.install_recovery_enabled());
        assert!(c.installation_busy());
        let mut c=controller();runtime.sync_guard(&mut c);
        assert!(c.installation_busy());
        std::fs::create_dir(&private).unwrap();
        runtime.enable_install_recovery(&mut c,path).unwrap();
        assert!(runtime.install_recovery_enabled());
        assert!(!c.installation_busy());
        assert!(runtime.track_installation(&mut c,ApplicationId::new("INVALID00").unwrap()).is_err());
        assert!(!c.installation_busy());
        std::fs::remove_dir(private).unwrap();std::fs::remove_dir(root).unwrap();
    }
    #[test]fn accepted_install_request_is_not_completion(){
        use crate::{library_manager::PackageCandidate,package_metadata};
        let root=std::env::temp_dir().join(format!("monkey-native-install-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&root).unwrap();
        let path=root.join("sample.pkg");
        let mut bytes=vec![0u8;0x164+16];
        bytes[..4].copy_from_slice(b"\x7fFIH");
        bytes[0x58..0x60].copy_from_slice(&0x100u64.to_le_bytes());
        bytes[0x100..0x104].copy_from_slice(b"\x7fCNT");
        let id=b"EP0000-PPSA12345_00-TEST000000000000";
        bytes[0x140..0x140+id.len()].copy_from_slice(id);
        std::fs::write(&path,&bytes).unwrap();
        let candidate=PackageCandidate{path:path.clone(),bytes:bytes.len()as u64,metadata:Some(package_metadata::inspect(&path).unwrap())};
        let mut c=controller();
        let mut runtime=ApplicationRuntime::<_,u8>::new(UnavailableService);
        let journal=root.join("install-hint");
        runtime.enable_install_recovery(&mut c,journal.clone()).unwrap();
        assert!(runtime.request_installation(&mut c,&candidate,|_,_|panic!("missing idle")).is_err());
        let sub=runtime.begin_native_observation(&mut c).unwrap();
        runtime.observe_native_activity(&mut c,Observation{subscription:sub,sequence:1,activity:NativeActivity::Idle}).unwrap();
        assert!(runtime.request_installation(&mut c,&candidate,|_,_|Err(InstallationRequestError::Rejected(io::Error::other("preflight refused")))).is_err());
        assert!(!c.installation_busy());
        assert!(!journal.exists());
        let mut library=crate::library_manager::Library::open(vec![root.clone()],
            crate::library_inventory::Limits{max_depth:1,max_entries:16}).unwrap();
        library.select(&path).unwrap();
        let stale=library.generation();
        library.refresh().unwrap();
        assert!(runtime.request_selected_installation(&mut c,&library,stale,&candidate,
            |_,_|panic!("stale selection submitted")).is_err());
        assert!(!journal.exists());
        library.clear_selection();
        assert!(runtime.request_selected_installation(&mut c,&library,library.generation(),&candidate,
            |_,_|panic!("missing selection submitted")).is_err());
        library.select(&path).unwrap();
        let generation=runtime.request_selected_installation(&mut c,&library,library.generation(),&candidate,|p,title|{
            assert_eq!(p,path.as_path());assert_eq!(title.as_str(),"PPSA12345");
            assert_eq!(InstallHint::load(&journal).unwrap().unwrap().application(),title);Ok(())
        }).unwrap();
        assert!(runtime.status().installation.unwrap().request_accepted);
        assert!(c.installation_busy());
        assert!(!runtime.poll_installation(&mut c,generation,|_|Ok(InstallationEvidence::NotInstallingPresent)).unwrap().settled);
        assert!(c.maintenance_blocked());
        runtime.poll_installation(&mut c,generation,|_|Ok(InstallationEvidence::Installing{raw_progress:None})).unwrap();
        assert!(runtime.poll_installation(&mut c,generation,|_|Ok(InstallationEvidence::NotInstallingPresent)).unwrap().settled);
        assert!(!c.maintenance_blocked());
        assert!(!journal.exists());
        assert_eq!(std::fs::read(&path).unwrap(),bytes);
        std::fs::remove_file(path).unwrap();std::fs::remove_dir(root).unwrap();
    }
    #[test]fn package_extensions_share_standard_install_and_observed_launch(){
        use crate::{library_manager::Library,library_inventory::Limits,package_metadata};
        let root=std::env::temp_dir().join(format!("monkey-package-flow-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&root).unwrap();
        for ext in ["pkg","fpkg"]{
            // Header fixture only: never a real installable or executable package.
            let path=root.join(format!("sample.{ext}"));
            let mut bytes=vec![0u8;0x164+16];
            bytes[..4].copy_from_slice(b"\x7fFIH");
            bytes[0x58..0x60].copy_from_slice(&0x100u64.to_le_bytes());
            bytes[0x100..0x104].copy_from_slice(b"\x7fCNT");
            let id=b"EP0000-PPSA12345_00-TEST000000000000";
            bytes[0x140..0x140+id.len()].copy_from_slice(id);
            std::fs::write(&path,&bytes).unwrap();
            let mut library=Library::open(vec![root.clone()],Limits{max_depth:1,max_entries:16}).unwrap();
            library.select(&path).unwrap();
            let candidate=library.packages(16).unwrap().into_iter().find(|p|p.path==path).unwrap();
            assert_eq!(candidate.metadata,Some(package_metadata::inspect(&path).unwrap()));
            let title=ApplicationId::new("PPSA12345").unwrap();
            let mut c=controller();
            let mut runtime=ApplicationRuntime::<_,u8>::new(UnavailableService);
            let journal=root.join("install-hint");
            runtime.enable_install_recovery(&mut c,journal.clone()).unwrap();
            let sub=runtime.begin_native_observation(&mut c).unwrap();
            runtime.observe_native_activity(&mut c,Observation{subscription:sub,sequence:1,activity:NativeActivity::Idle}).unwrap();
            let generation=runtime.request_selected_installation(&mut c,&library,library.generation(),&candidate,|p,t|{
                assert_eq!(p,path.as_path());assert_eq!(t,&title);assert!(journal.is_file());Ok(())
            }).unwrap();
            assert!(runtime.request_observed_installed_launch(&mut c,&title,
                |_|panic!("install still pending"),|_|panic!("premature launch")).is_err());
            runtime.poll_installation(&mut c,generation,|_|Ok(InstallationEvidence::Installing{raw_progress:None})).unwrap();
            assert!(runtime.poll_installation(&mut c,generation,|_|Ok(InstallationEvidence::NotInstallingPresent)).unwrap().settled);
            assert!(!journal.exists());
            assert!(runtime.request_observed_installed_launch(&mut c,&title,
                |_|Ok(InstallationEvidence::Unknown),|_|panic!("unknown installation")).is_err());
            assert!(!runtime.launch_pending());
            // Installed identity no longer depends on the catalogue selection.
            library.clear_selection();
            runtime.request_observed_installed_launch(&mut c,&title,|t|{
                assert_eq!(t,&title);Ok(InstallationEvidence::NotInstallingPresent)
            },|t|{assert_eq!(t,&title);Ok(())}).unwrap();
            assert!(runtime.launch_pending());
            assert_eq!(runtime.status().external_launch.unwrap().outcome,LaunchOutcome::Accepted);
            assert_eq!(std::fs::read(&path).unwrap(),bytes);
            std::fs::remove_file(path).unwrap();
        }
        std::fs::remove_dir(root).unwrap();
    }
    #[test]fn external_launch_requires_fresh_idle_and_invalidates_it_before_request(){
        let mut c=controller();
        let mut runtime=ApplicationRuntime::<_,u8>::new(UnavailableService);
        let title=ApplicationId::new("PPSA12345").unwrap();
        assert!(runtime.request_external_launch(&mut c,&title,|_|panic!("missing observation")).is_err());
        let sub=runtime.begin_native_observation(&mut c).unwrap();
        runtime.observe_native_activity(&mut c,Observation{subscription:sub,sequence:1,activity:NativeActivity::Idle}).unwrap();
        let mut calls=0;
        runtime.request_external_launch(&mut c,&title,|app|{assert_eq!(app,&title);calls+=1;Ok(())}).unwrap();
        assert_eq!(calls,1);
        assert!(c.maintenance_blocked());
        assert_eq!(c.native_activity(),NativeActivity::Unknown);
        assert!(runtime.observe_native_activity(&mut c,Observation{subscription:sub,sequence:2,activity:NativeActivity::Idle}).is_err());
        assert_eq!(runtime.home_status().state,State::Unavailable);
    }
    #[test]fn definite_launch_preflight_rejection_does_not_leave_pending_request(){
        let mut c=controller();
        let mut runtime=ApplicationRuntime::<_,u8>::new(UnavailableService);
        let title=ApplicationId::new("PPSA12345").unwrap();
        let sub=runtime.begin_native_observation(&mut c).unwrap();
        runtime.observe_native_activity(&mut c,Observation{subscription:sub,sequence:1,activity:NativeActivity::Idle}).unwrap();
        assert!(runtime.request_external_launch(&mut c,&title,|_|Err(LaunchRequestError::Rejected(io::Error::other("not installed")))).is_err());
        assert_eq!(runtime.status().external_launch.unwrap().outcome,LaunchOutcome::Rejected);
        assert!(!runtime.launch_pending());
        assert!(c.maintenance_blocked());
        let sub=runtime.begin_native_observation(&mut c).unwrap();
        runtime.observe_native_activity(&mut c,Observation{subscription:sub,sequence:1,activity:NativeActivity::Idle}).unwrap();
        assert!(!c.maintenance_blocked());
        assert!(runtime.request_external_launch(&mut c,&title,|_|Err(LaunchRequestError::Uncertain(io::Error::other("service lost")))).is_err());
        assert!(runtime.launch_pending());
    }
    #[test]fn pending_launch_survives_idle_snapshot_and_controller_replacement(){
        let mut c=controller();
        let mut runtime=ApplicationRuntime::<_,u8>::new(UnavailableService);
        let title=ApplicationId::new("PPSA12345").unwrap();
        let sub=runtime.begin_native_observation(&mut c).unwrap();
        runtime.observe_native_activity(&mut c,Observation{subscription:sub,sequence:1,activity:NativeActivity::Idle}).unwrap();
        runtime.request_external_launch(&mut c,&title,|_|Ok(())).unwrap();
        let state=runtime.status().external_launch.unwrap();
        assert_eq!(state.outcome,LaunchOutcome::Accepted);
        let sub=runtime.begin_native_observation(&mut c).unwrap();
        runtime.observe_native_activity(&mut c,Observation{subscription:sub,sequence:1,activity:NativeActivity::Idle}).unwrap();
        let mut c=controller();runtime.sync_guard(&mut c);
        assert!(c.maintenance_blocked());
        assert!(runtime.publish_preview(1).is_err());
        assert!(runtime.request_external_launch(&mut c,&title,|_|panic!("duplicate launch")).is_err());
        assert!(runtime.reconcile_external_launch(&mut c,&title,state.generation+1,LaunchOutcome::Finished).is_err());
        runtime.reconcile_external_launch(&mut c,&title,state.generation,LaunchOutcome::Started).unwrap();
        assert!(c.maintenance_blocked());
        c.set_maintenance_paused(true);
        runtime.reconcile_external_launch(&mut c,&title,state.generation,LaunchOutcome::Finished).unwrap();
        assert!(c.maintenance_blocked());
        c.set_maintenance_paused(false);
        assert!(!c.maintenance_blocked());
    }
    #[test]fn ordered_home_events_preserve_native_and_manual_vetoes(){
        let mut c=controller();
        let mut runtime=ApplicationRuntime::<_,u8>::new(Service::default());
        let app=ApplicationId::new("sample.app").unwrap();
        runtime.register_installed(&mut c,&app).unwrap();
        let generation=runtime.launch_installed(&mut c).unwrap();
        assert_eq!(runtime.observe_ordered(&mut c,&app,generation,1,Event::Started).unwrap(),State::Active);
        assert!(runtime.observe_ordered(&mut c,&app,generation,3,Event::Exited).is_err());
        assert!(runtime.observe(&mut c,&app,generation,Event::Exited).is_err());
        assert!(c.maintenance_blocked());
        assert_eq!(runtime.observe_ordered(&mut c,&app,generation,2,Event::Suspended).unwrap(),State::Suspended);
        let subscription=runtime.begin_native_observation(&mut c).unwrap();
        runtime.observe_native_activity(&mut c,Observation{subscription,sequence:1,activity:NativeActivity::Running}).unwrap();
        assert_eq!(runtime.observe_ordered(&mut c,&app,generation,3,Event::Exited).unwrap(),State::Registered);
        assert!(c.maintenance_blocked());
        c.set_maintenance_paused(true);
        runtime.observe_native_activity(&mut c,Observation{subscription,sequence:2,activity:NativeActivity::Idle}).unwrap();
        assert!(c.maintenance_blocked());
        c.set_maintenance_paused(false);
        assert!(!c.maintenance_blocked());
    }
    #[test]fn installed_lifecycle_preserves_independent_guard_and_rejects_preview(){
        let mut runtime=ApplicationRuntime::<_,u8>::new(Service::default());
        let mut c=controller();let app=ApplicationId::new("sample.app").unwrap();
        runtime.publish_preview(7).unwrap();
        assert!(runtime.register_installed(&mut c,&app).is_err());
        assert_eq!(runtime.preview(),Some(&7));
        runtime.release_preview().unwrap();
        runtime.register_installed(&mut c,&app).unwrap();
        assert!(runtime.publish_preview(8).is_err());
        assert_eq!(runtime.home_status().ownership,Ownership::Owned);
        let g=runtime.launch_installed(&mut c).unwrap();
        assert!(c.maintenance_blocked());
        assert!(runtime.observe(&mut c,&app,g-1,Event::Started).is_err());
        assert!(runtime.unregister_installed(&mut c).is_err());
        runtime.observe(&mut c,&app,g,Event::Started).unwrap();
        runtime.observe(&mut c,&app,g,Event::Suspended).unwrap();
        runtime.observe(&mut c,&app,g,Event::Resumed).unwrap();
        c.set_maintenance_paused(true);
        runtime.observe(&mut c,&app,g,Event::Exited).unwrap();
        assert!(c.maintenance_blocked());
        c.set_maintenance_paused(false);assert!(!c.maintenance_blocked());
        runtime.unregister_installed(&mut c).unwrap();
        runtime.publish_preview(9).unwrap();
        assert_eq!(runtime.preview(),Some(&9));
    }
    #[test]fn home_intent_is_not_overwritten_and_confirmed_lost_registration_clears_hint(){
        struct ExternalService(Rc<Cell<bool>>);
        impl HomeService for ExternalService{
            fn available(&self)->bool{true}
            fn is_registered(&mut self,_:&ApplicationId)->io::Result<bool>{Ok(self.0.get())}
            fn register(&mut self,_:&ApplicationId)->io::Result<()>{self.0.set(true);Ok(())}
            fn unregister(&mut self,_:&ApplicationId)->io::Result<()>{panic!("must not unregister")}
            fn request_launch(&mut self,_:&ApplicationId)->io::Result<()>{panic!("lost registration must not launch")}
        }
        let root=std::env::temp_dir().join(format!("monkey-home-intent-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&root).unwrap();let path=root.join("home");
        let app=ApplicationId::new("PPSA12345").unwrap();
        let other=ApplicationId::new("PPSA54321").unwrap();
        let registered=Rc::new(Cell::new(false));
        let mut c=controller();
        let (mut runtime,_)=ApplicationRuntime::<_,u8>::new_platform_with_recovery(
            ExternalService(registered.clone()),&mut c,path.clone(),|_|panic!("no hint yet")).unwrap();
        // Keep filesystem latency independent of the snapshot lifetime.
        let now=std::time::Instant::now();
        runtime.activity.set_test_time(now);
        let sub=runtime.begin_native_observation(&mut c).unwrap();
        runtime.observe_native_activity(&mut c,Observation{subscription:sub,sequence:1,activity:NativeActivity::Idle}).unwrap();
        RestartHint::new(other.clone()).save(&path).unwrap();
        assert!(runtime.register_installed(&mut c,&app).is_err());
        assert!(!registered.get());
        assert_eq!(RestartHint::load(&path).unwrap().unwrap().application(),&other);
        RestartHint::new(other).clear_matching(&path).unwrap();
        runtime.register_installed(&mut c,&app).unwrap();
        assert!(path.exists());assert!(registered.get());
        registered.set(false);
        runtime.activity.set_test_time(now+PLATFORM_OBSERVATION_TIMEOUT);
        assert!(runtime.native_observation_expired());
        assert_eq!(runtime.launch_installed(&mut c).unwrap_err().kind(),io::ErrorKind::WouldBlock);
        assert_eq!(runtime.home_status().state,State::Registered);
        assert_eq!(RestartHint::load(&path).unwrap().unwrap().application(),&app);
        let fresh=runtime.begin_native_observation(&mut c).unwrap();
        runtime.observe_native_activity(&mut c,Observation{subscription:fresh,sequence:1,activity:NativeActivity::Idle}).unwrap();
        assert!(runtime.launch_installed(&mut c).is_err());
        assert_eq!(runtime.home_status().state,State::Unregistered);
        assert!(!path.exists());
        std::fs::remove_dir(root).unwrap();
    }
    #[test]fn restart_hint_and_native_observation_preserve_independent_vetoes(){
        use crate::guard::NativeActivity;
        let app=ApplicationId::new("sample.app").unwrap();
        let mut runtime=ApplicationRuntime::<_,u8>::new(Service{registered:Some(app.clone()),..Service::default()});
        let mut c=controller();
        let a=runtime.begin_native_observation(&mut c).unwrap();
        assert!(c.maintenance_blocked());
        assert_eq!(runtime.recover_observed(&mut c,&app).unwrap().ownership,Ownership::Observed);
        assert!(runtime.launch_installed(&mut c).is_err());
        runtime.observe_native_activity(&mut c,Observation{subscription:a,sequence:1,activity:NativeActivity::Idle}).unwrap();
        assert!(!c.maintenance_blocked());assert!(runtime.unregister_installed(&mut c).is_err());
        runtime.observe_native_activity(&mut c,Observation{subscription:a,sequence:2,activity:NativeActivity::Running}).unwrap();
        assert!(c.maintenance_blocked());
        let mut replacement=controller();runtime.sync_guard(&mut replacement);assert!(replacement.maintenance_blocked());
        runtime.native_observation_lost(&mut replacement,a).unwrap();
        assert!(runtime.observe_native_activity(&mut replacement,Observation{subscription:a,sequence:3,activity:NativeActivity::Idle}).is_err());
        assert!(replacement.maintenance_blocked());
        let b=runtime.begin_native_observation(&mut replacement).unwrap();
        replacement.set_maintenance_paused(true);
        runtime.observe_native_activity(&mut replacement,Observation{subscription:b,sequence:0,activity:NativeActivity::Idle}).unwrap();
        assert!(replacement.maintenance_blocked());
        replacement.set_maintenance_paused(false);assert!(!replacement.maintenance_blocked());
        runtime.detach_observed(&mut replacement).unwrap();
        assert_eq!(runtime.home_status().state,State::Unregistered);
    }
    #[test]fn ambiguous_registration_blocks_until_reconciled(){
        let mut runtime=ApplicationRuntime::<_,u8>::new(Service{ambiguous:true,..Service::default()});
        let mut c=controller();let app=ApplicationId::new("sample.app").unwrap();
        assert!(runtime.register_installed(&mut c,&app).is_err());
        assert!(c.maintenance_blocked());
        assert!(runtime.publish_preview(1).is_err());
        assert!(runtime.launch_installed(&mut c).is_err());
        assert_eq!(runtime.reconcile_registration(&mut c).unwrap().ownership,Ownership::Observed);
        assert!(!c.maintenance_blocked());
        assert!(runtime.unregister_installed(&mut c).is_err());
        runtime.detach_observed(&mut c).unwrap();
        runtime.publish_preview(2).unwrap();
    }

    #[test]fn ordinary_source_change_preserves_preview_on_pause_or_stale_snapshot(){
        let mut runtime=ApplicationRuntime::new(UnavailableService);
        let mut c=controller();
        runtime.publish_preview(1u8).unwrap();
        let change=runtime.begin_source_change(&c).unwrap();
        c.set_maintenance_paused(true);
        assert!(runtime.commit_source_change(&c,change,2).is_err());
        assert_eq!(runtime.preview(),Some(&1));
        c.set_maintenance_paused(false);
        let change=runtime.begin_source_change(&c).unwrap();
        runtime.publish_preview(3).unwrap();
        assert!(runtime.commit_source_change(&c,change,4).is_err());
        assert_eq!(runtime.preview(),Some(&3));
        let change=runtime.begin_source_change(&c).unwrap();
        let subscription=runtime.begin_native_observation(&mut c).unwrap();
        runtime.observe_native_activity(&mut c,Observation{
            subscription,sequence:1,activity:NativeActivity::Idle
        }).unwrap();
        assert!(runtime.commit_source_change(&c,change,5).is_err());
        assert_eq!(runtime.preview(),Some(&3));
        let change=runtime.begin_source_change(&c).unwrap();
        runtime.commit_source_change(&c,change,6).unwrap();
        assert_eq!(runtime.preview(),Some(&6));
    }
    #[test]fn native_veto_survives_unsynchronized_controller_replacement(){
        let mut runtime=ApplicationRuntime::<_,u8>::new(Service::default());
        let mut c=controller();
        let app=ApplicationId::new("sample.app").unwrap();
        let sub=runtime.begin_native_observation(&mut c).unwrap();
        runtime.observe_native_activity(&mut c,Observation{
            subscription:sub,sequence:1,activity:NativeActivity::Running
        }).unwrap();
        let mut replacement=controller();
        assert!(!replacement.maintenance_blocked());
        assert!(runtime.register_installed(&mut replacement,&app).is_err());
        assert!(replacement.maintenance_blocked());
        assert_eq!(runtime.home_status().state,State::Unregistered);
        runtime.publish_preview(1).unwrap();
        assert!(runtime.begin_source_change(&replacement).is_err());
        runtime.native_observation_lost(&mut replacement,sub).unwrap();
        assert!(replacement.maintenance_blocked());
        assert!(runtime.begin_source_change(&replacement).is_err());
        let next=runtime.begin_native_observation(&mut replacement).unwrap();
        runtime.observe_native_activity(&mut replacement,Observation{
            subscription:next,sequence:1,activity:NativeActivity::Idle
        }).unwrap();
        let change=runtime.begin_source_change(&replacement).unwrap();
        runtime.commit_source_change(&replacement,change,2).unwrap();
        assert_eq!(runtime.preview(),Some(&2));
    }

    #[test]fn platform_start_requires_authoritative_idle_and_available_service(){
        let mut c=controller();
        assert!(ApplicationRuntime::<_,u8>::new_platform(UnavailableService,&mut c).is_err());
        assert!(c.maintenance_blocked());
        let (mut runtime,sub)=ApplicationRuntime::<_,u8>::new_platform(Service::default(),&mut c).unwrap();
        let app=ApplicationId::new("sample.app").unwrap();
        assert!(runtime.register_installed(&mut c,&app).is_err());
        runtime.observe_native_activity(&mut c,Observation{
            subscription:sub,sequence:1,activity:NativeActivity::Idle
        }).unwrap();
        runtime.register_installed(&mut c,&app).unwrap();
        let g=runtime.launch_installed(&mut c).unwrap();
        runtime.observe(&mut c,&app,g,Event::Started).unwrap();
        runtime.native_observation_lost(&mut c,sub).unwrap();
        runtime.observe(&mut c,&app,g,Event::Exited).unwrap();
        assert!(c.maintenance_blocked());
        assert!(runtime.unregister_installed(&mut c).is_err());
        let next=runtime.begin_native_observation(&mut c).unwrap();
        runtime.observe_native_activity(&mut c,Observation{
            subscription:next,sequence:1,activity:NativeActivity::Idle
        }).unwrap();
        runtime.unregister_installed(&mut c).unwrap();
    }

    #[test]fn private_home_hint_recovers_only_observed_and_clears_after_detach(){
        let dir=std::env::temp_dir().join(format!("monkey-runtime-hint-{}",std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path=dir.join("hint");
        let app=ApplicationId::new("sample.app").unwrap();
        let mut c=controller();
        let (mut runtime,sub)=ApplicationRuntime::<_,u8>::new_platform_with_recovery(
            Service::default(),&mut c,path.clone(),|_|panic!("missing hint must not resolve")
        ).unwrap();
        runtime.observe_native_activity(&mut c,Observation{
            subscription:sub,sequence:1,activity:NativeActivity::Idle
        }).unwrap();
        runtime.register_installed(&mut c,&app).unwrap();
        assert_eq!(RestartHint::load(&path).unwrap().unwrap().application(),&app);
        drop(runtime);
        let (mut recovered,sub)=ApplicationRuntime::<_,u8>::new_platform_with_recovery(
            Service{registered:Some(app.clone()),..Service::default()},&mut c,path.clone(),
            |hint|Ok(Some(hint.clone()))
        ).unwrap();
        assert_eq!(recovered.home_status().ownership,Ownership::Observed);
        assert!(c.maintenance_blocked());
        recovered.observe_native_activity(&mut c,Observation{
            subscription:sub,sequence:1,activity:NativeActivity::Idle
        }).unwrap();
        assert!(recovered.unregister_installed(&mut c).is_err());
        recovered.detach_observed(&mut c).unwrap();
        assert_eq!(RestartHint::load(&path).unwrap(),None);
        std::fs::remove_dir(dir).unwrap();
    }
}
