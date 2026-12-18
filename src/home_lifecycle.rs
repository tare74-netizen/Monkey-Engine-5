// SPDX-License-Identifier: GPL-3.0-or-later
//! Application-side Home lifecycle contract. A platform adapter must use
//! the platform's supported installed-application registration and launch
//! services. Installation, executable preparation and platform storage
//! access belong to separate layers.
use std::io;

#[derive(Clone,Debug,PartialEq,Eq)]
pub struct ApplicationId(String);
impl ApplicationId{
    pub fn new(id:&str)->io::Result<Self>{
        if id.is_empty()||id.len()>128||!id.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'-'|b'_'|b'.')){
            return Err(invalid("invalid application identifier"));
        }
        Ok(Self(id.to_owned()))
    }
    pub fn as_str(&self)->&str{&self.0}
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum State{Unavailable,Unregistered,Registered,RegistrationUnknown,LaunchRequested,Active,Suspended}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum Ownership{None,Owned,Observed,Unknown}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum Event{Started,Suspended,Resumed,Exited,LaunchFailed}
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct Status{pub state:State,pub application:Option<ApplicationId>,pub generation:u64,pub ownership:Ownership}
fn invalid(message:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidInput,message)}
fn unavailable()->io::Error{io::Error::new(io::ErrorKind::Unsupported,"platform Home service unavailable")}

/// Resolve installed applications through the platform service. A provider
/// supporting first registration must validate its exact native attachment
/// and prepared directory before registering a currently absent title.
/// Calls return success only upon confirmation.
/// Never substitute an archive name, package header or filesystem path for
/// a platform-installed application identity.
pub trait HomeService{
    fn available(&self)->bool;
    fn is_registered(&mut self,app:&ApplicationId)->io::Result<bool>;
    fn register(&mut self,app:&ApplicationId)->io::Result<()>;
    fn unregister(&mut self,app:&ApplicationId)->io::Result<()>;
    /// An error must mean a definite rejection; an uncertain asynchronous
    /// request must remain pending until an authenticated lifecycle event.
    fn request_launch(&mut self,app:&ApplicationId)->io::Result<()>;

    /// Opt in only with a real, authorized filesystem/data provider which
    /// routes this exact attachment to the owning TitlePort and revokes it
    /// if the owner exits. Ordinary installed-title services do not qualify.
    fn archive_attachment_available(&self)->bool{false}
    fn observe_archive_attachment(&mut self,_:&crate::title_mount::Attachment)
        ->io::Result<crate::title_mount::Presence>{Err(unavailable())}
    fn attach_archive(&mut self,_:&crate::title_mount::Attachment)->io::Result<()>{Err(unavailable())}
    fn detach_archive(&mut self,_:&crate::title_mount::Attachment)->io::Result<()>{Err(unavailable())}
    /// A native adapter must recheck the exact attachment at submission.
    /// Never fall back to launching the unrelated installed copy. As with
    /// request_launch, Err must indicate definite rejection; uncertain
    /// asynchronous acceptance remains pending until correlated observation.
    fn request_archive_launch(&mut self,_:&crate::title_mount::Attachment)->io::Result<()>{Err(unavailable())}
}
/// No native service is linked in the portable build.
pub struct UnavailableService;
impl HomeService for UnavailableService{
    fn available(&self)->bool{false}
    fn is_registered(&mut self,_:&ApplicationId)->io::Result<bool>{Err(unavailable())}
    fn register(&mut self,_:&ApplicationId)->io::Result<()>{Err(unavailable())}
    fn unregister(&mut self,_:&ApplicationId)->io::Result<()>{Err(unavailable())}
    fn request_launch(&mut self,_:&ApplicationId)->io::Result<()>{Err(unavailable())}
}

/// One application lifecycle at a time. Status never performs platform I/O.
/// Events are accepted only from the platform adapter for the active
/// application and generation. An accepted launch request is not a start.
pub struct HomeLifecycle<S>{
    service:S,state:State,app:Option<ApplicationId>,generation:u64,ownership:Ownership,
    ordered_event:Option<(u64,u64)>,
    legacy_event_generation:Option<u64>,
}
impl<S:HomeService> HomeLifecycle<S>{
    pub fn new(service:S)->Self{
        let state=if service.available(){State::Unregistered}else{State::Unavailable};
        Self{service,state,app:None,generation:0,ownership:Ownership::None,ordered_event:None,legacy_event_generation:None}
    }
    pub fn status(&self)->Status{
        Status{state:self.state,application:self.app.clone(),generation:self.generation,ownership:self.ownership}
    }
    pub(crate) fn archive_attachment_available(&self)->bool{
        self.service.available()&&self.service.archive_attachment_available()
    }
    pub(crate) fn observe_archive_attachment(&mut self,binding:&crate::title_mount::Attachment)
        ->io::Result<crate::title_mount::Presence>{
        if !self.archive_attachment_available(){return Err(unavailable());}
        self.service.observe_archive_attachment(binding)
    }
    pub(crate) fn attach_archive(&mut self,binding:&crate::title_mount::Attachment)->io::Result<()>{
        if !self.archive_attachment_available(){return Err(unavailable());}
        self.service.attach_archive(binding)
    }
    pub(crate) fn detach_archive(&mut self,binding:&crate::title_mount::Attachment)->io::Result<()>{
        if !self.archive_attachment_available(){return Err(unavailable());}
        self.service.detach_archive(binding)
    }
    fn require_service(&self)->io::Result<()>{
        if !self.service.available(){return Err(unavailable());}Ok(())
    }
    fn next_generation(&self)->io::Result<u64>{
        self.generation.checked_add(1).ok_or_else(||invalid("application generation exhausted"))
    }
    fn clear_registration(&mut self,generation:u64){
        self.app=None;self.generation=generation;self.state=State::Unregistered;self.ownership=Ownership::None;
    }
    fn uncertain(&mut self,app:ApplicationId,generation:u64){
        self.app=Some(app);self.generation=generation;self.state=State::RegistrationUnknown;self.ownership=Ownership::Unknown;
    }
    /// Idempotent for a single installed application; other registrations
    /// are never implicitly removed or replaced. Existing platform
    /// registrations are observed, not implicitly claimed as our own.
    pub fn register(&mut self,app:&ApplicationId)->io::Result<()>{
        self.require_service()?;
        if self.state==State::Registered&&self.app.as_ref()==Some(app){return Ok(());}
        if self.state!=State::Unregistered{return Err(invalid("finish the current application first"));}
        let generation=self.next_generation()?;
        if self.service.is_registered(app)?{
            self.app=Some(app.clone());self.generation=generation;
            self.state=State::Registered;self.ownership=Ownership::Observed;return Ok(());
        }
        if let Err(e)=self.service.register(app){
            self.uncertain(app.clone(),generation);return Err(e);
        }
        match self.service.is_registered(app){
            Ok(true)=>{
                self.app=Some(app.clone());self.generation=generation;
                self.state=State::Registered;self.ownership=Ownership::Owned;Ok(())
            }
            Ok(false)=>{
                self.clear_registration(generation);
                Err(io::Error::other("Home registration not confirmed"))
            }
            Err(e)=>{self.uncertain(app.clone(),generation);Err(e)}
        }
    }
    /// Read-only startup reconciliation of a service-resolved installed ID.
    /// Persisted hints cannot establish ownership; an existing registration
    /// is observed. No registration is created, replaced or removed.
    pub fn recover_observed(&mut self,app:&ApplicationId)->io::Result<Status>{
        self.require_service()?;
        if self.state!=State::Unregistered{return Err(invalid("finish the current application first"));}
        let generation=self.next_generation()?;
        match self.service.is_registered(app){
            Ok(true)=>{
                self.app=Some(app.clone());self.generation=generation;
                self.state=State::Registered;self.ownership=Ownership::Observed;
            }
            Ok(false)=>self.clear_registration(generation),
            Err(e)=>{self.uncertain(app.clone(),generation);return Err(e);}
        }
        Ok(self.status())
    }
    pub fn request_launch(&mut self)->io::Result<u64>{
        self.request_launch_with(|service,app|service.request_launch(app))
    }
    pub(crate) fn request_archive_launch(&mut self,binding:&crate::title_mount::Attachment)->io::Result<u64>{
        if !self.archive_attachment_available()||self.app.as_ref()!=Some(&binding.application){return Err(unavailable());}
        self.request_launch_with(|service,_|service.request_archive_launch(binding))
    }
    fn request_launch_with(&mut self,submit:impl FnOnce(&mut S,&ApplicationId)->io::Result<()>)->io::Result<u64>{
        self.require_service()?;
        if self.state!=State::Registered{return Err(invalid("application not registered or already active"));}
        let app=self.app.clone().ok_or_else(||invalid("no application"))?;
        let generation=self.next_generation()?;
        match self.service.is_registered(&app){
            Ok(true)=>{},
            Ok(false)=>{self.clear_registration(generation);return Err(io::Error::other("Home registration lost"));}
            Err(e)=>{self.uncertain(app,generation);return Err(e);}
        }
        submit(&mut self.service,&app)?;
        self.generation=generation;self.state=State::LaunchRequested;Ok(generation)
    }
    /// An actual start notification from the native Home service can arrive
    /// without an in-application launch request. The adapter is responsible
    /// for authenticating and correlating this notification.
    pub fn observe_home_start(&mut self,app:&ApplicationId)->io::Result<u64>{
        self.require_service()?;
        if self.state!=State::Registered||self.app.as_ref()!=Some(app){return Err(invalid("unexpected Home start"));}
        let generation=self.next_generation()?;
        self.generation=generation;self.state=State::Active;Ok(generation)
    }
    /// Application-side maintenance gate. Preserve independent pressure and
    /// pause flags in the caller; this is only an additional reason to defer.
    pub fn maintenance_blocked(&self)->bool{
        matches!(self.state,State::RegistrationUnknown|State::LaunchRequested|State::Active|State::Suspended)
    }
    /// Ordered adapter path. Sequence begins at one for each launch
    /// generation; a gap, duplicate or reordered event is not a transition.
    /// The provider must reconcile a lost stream before sending new events.
    pub fn observe_ordered(&mut self,app:&ApplicationId,generation:u64,sequence:u64,event:Event)->io::Result<State>{
        if self.legacy_event_generation==Some(generation){
            return Err(invalid("cannot switch observation modes mid-generation"));
        }
        let expected=match self.ordered_event{
            Some((g,last)) if g==generation=>last.checked_add(1).ok_or_else(||invalid("event sequence exhausted"))?,
            _=>1,
        };
        if sequence!=expected{return Err(invalid("nonconsecutive application event"));}
        let next=self.apply_event(app,generation,event)?;
        self.ordered_event=Some((generation,sequence));
        Ok(next)
    }
    /// Legacy in-process observation. Once ordered events are in use for
    /// this generation, do not allow an unsequenced event to bypass them.
    pub fn observe(&mut self,app:&ApplicationId,generation:u64,event:Event)->io::Result<State>{
        if self.ordered_event.is_some_and(|(g,_)|g==generation){
            return Err(invalid("ordered application event required"));
        }
        let next=self.apply_event(app,generation,event)?;
        self.legacy_event_generation=Some(generation);
        Ok(next)
    }
    fn apply_event(&mut self,app:&ApplicationId,generation:u64,event:Event)->io::Result<State>{
        self.require_service()?;
        if self.app.as_ref()!=Some(app)||self.generation!=generation{return Err(invalid("stale application event"));}
        let next=match (self.state,event){
            (State::LaunchRequested,Event::Started)=>State::Active,
            (State::LaunchRequested,Event::LaunchFailed|Event::Exited)=>State::Registered,
            (State::Active,Event::Suspended)=>State::Suspended,
            (State::Suspended,Event::Resumed)=>State::Active,
            (State::Active|State::Suspended,Event::Exited)=>State::Registered,
            _=>return Err(invalid("unexpected application event")),
        };
        self.state=next;Ok(next)
    }
    /// Explicitly remove only the application's registration. Neither this
    /// coordinator nor its service contract removes any source/cache/save data.
    pub fn unregister(&mut self)->io::Result<()>{
        self.require_service()?;
        if self.state!=State::Registered||self.ownership!=Ownership::Owned{
            return Err(invalid("application must be inactive and registration owned"));
        }
        let app=self.app.clone().ok_or_else(||invalid("no application"))?;
        let generation=self.next_generation()?;
        let result=(||->io::Result<bool>{
            if self.service.is_registered(&app)?{self.service.unregister(&app)?;}
            self.service.is_registered(&app)
        })();
        match result{
            Ok(false)=>{self.clear_registration(generation);Ok(())}
            Ok(true)=>{
                self.uncertain(app,generation);Err(io::Error::other("Home removal not confirmed"))
            }
            Err(e)=>{self.uncertain(app,generation);Err(e)}
        }
    }
    /// Only observe after an ambiguous mutation. A matching registration is
    /// not sufficient proof that we own it; never automatically remove it.
    pub fn reconcile_registration(&mut self)->io::Result<Status>{
        self.require_service()?;
        if self.state!=State::RegistrationUnknown{return Err(invalid("registration recovery not required"));}
        let app=self.app.clone().ok_or_else(||invalid("no application"))?;
        let generation=self.next_generation()?;
        if self.service.is_registered(&app)?{
            self.generation=generation;self.state=State::Registered;self.ownership=Ownership::Observed;
        }else{self.clear_registration(generation);}
        Ok(self.status())
    }
    /// Stop tracking an inactive external registration without changing it.
    pub fn detach_existing(&mut self)->io::Result<()>{
        if self.state!=State::Registered||self.ownership!=Ownership::Observed{
            return Err(invalid("no inactive external registration"));
        }
        let generation=self.next_generation()?;self.clear_registration(generation);Ok(())
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    #[derive(Default)]
    struct TestService{registered:Option<ApplicationId>,register_calls:usize,fail_launch:bool,confirm:bool,ambiguous_register:bool,ambiguous_remove:bool,query_failure:bool}
    impl HomeService for TestService{
        fn available(&self)->bool{true}
        fn is_registered(&mut self,app:&ApplicationId)->io::Result<bool>{
            if self.query_failure{return Err(io::Error::other("test query failed"));}
            Ok(self.registered.as_ref()==Some(app))
        }
        fn register(&mut self,app:&ApplicationId)->io::Result<()>{
            self.register_calls+=1;
            if self.confirm{self.registered=Some(app.clone());}
            if self.ambiguous_register{return Err(io::Error::other("test ambiguous registration"));}
            Ok(())
        }
        fn unregister(&mut self,app:&ApplicationId)->io::Result<()>{
            if self.ambiguous_remove{return Err(io::Error::other("test ambiguous removal"));}
            if self.registered.as_ref()==Some(app){self.registered=None;}Ok(())
        }
        fn request_launch(&mut self,_:&ApplicationId)->io::Result<()>{
            if self.fail_launch{Err(io::Error::other("test launch rejected"))}else{Ok(())}
        }
    }
    #[test]fn unavailable_never_claims_registration(){
        let mut h=HomeLifecycle::new(UnavailableService);
        assert!(h.register(&ApplicationId::new("sample.app").unwrap()).is_err());
        assert_eq!(h.status().state,State::Unavailable);
        assert!(h.request_launch().is_err());
        assert!(h.unregister().is_err());
    }
    #[test]fn confirmation_and_generation_are_required(){
        let app=ApplicationId::new("sample.app").unwrap();
        let other=ApplicationId::new("other.app").unwrap();
        let mut h=HomeLifecycle::new(TestService::default());
        assert!(h.register(&app).is_err());
        assert_eq!(h.status().state,State::Unregistered);
        h.service.confirm=true;
        h.register(&app).unwrap();h.register(&app).unwrap();
        assert_eq!(h.service.register_calls,2);
        assert!(h.register(&other).is_err());
        h.service.fail_launch=true;
        assert!(h.request_launch().is_err());
        assert_eq!(h.status().state,State::Registered);
        h.service.fail_launch=false;
        let g=h.request_launch().unwrap();
        assert_eq!(h.status().state,State::LaunchRequested);
        assert!(h.observe(&other,g,Event::Started).is_err());
        assert!(h.observe(&app,g-1,Event::Started).is_err());
        assert!(h.unregister().is_err());
        assert_eq!(h.observe(&app,g,Event::Started).unwrap(),State::Active);
        assert_eq!(h.observe(&app,g,Event::Suspended).unwrap(),State::Suspended);
        assert_eq!(h.observe(&app,g,Event::Resumed).unwrap(),State::Active);
        assert_eq!(h.observe(&app,g,Event::Exited).unwrap(),State::Registered);
        let g2=h.request_launch().unwrap();assert!(g2>g);
        assert!(h.observe(&app,g,Event::Exited).is_err());
        h.observe(&app,g2,Event::LaunchFailed).unwrap();
        h.unregister().unwrap();assert_eq!(h.status().state,State::Unregistered);
    }
    #[test]fn external_registration_is_not_owned_or_removed(){
        let app=ApplicationId::new("sample.app").unwrap();
        let mut h=HomeLifecycle::new(TestService{registered:Some(app.clone()),..TestService::default()});
        h.register(&app).unwrap();assert_eq!(h.status().ownership,Ownership::Observed);
        assert!(h.unregister().is_err());assert_eq!(h.service.registered,Some(app.clone()));
        let generation=h.observe_home_start(&app).unwrap();
        assert!(h.detach_existing().is_err());
        h.observe(&app,generation,Event::Exited).unwrap();
        h.detach_existing().unwrap();
        assert_eq!(h.status().state,State::Unregistered);assert_eq!(h.service.registered,Some(app));
    }
    #[test]fn ambiguous_registration_blocks_until_read_only_reconciliation(){
        let app=ApplicationId::new("sample.app").unwrap();
        let other=ApplicationId::new("other.app").unwrap();
        let mut h=HomeLifecycle::new(TestService{confirm:true,ambiguous_register:true,..TestService::default()});
        assert!(h.register(&app).is_err());
        assert_eq!(h.status().state,State::RegistrationUnknown);assert!(h.maintenance_blocked());
        assert!(h.register(&other).is_err());assert!(h.request_launch().is_err());assert!(h.unregister().is_err());
        h.service.query_failure=true;
        assert!(h.reconcile_registration().is_err());assert!(h.maintenance_blocked());
        h.service.query_failure=false;
        assert_eq!(h.reconcile_registration().unwrap().ownership,Ownership::Observed);
        assert!(h.unregister().is_err());assert!(!h.maintenance_blocked());
        h.detach_existing().unwrap();
        assert_eq!(h.service.registered,Some(app.clone()));
        let mut h=HomeLifecycle::new(TestService{confirm:true,ambiguous_remove:true,..TestService::default()});
        h.register(&app).unwrap();assert_eq!(h.status().ownership,Ownership::Owned);
        assert!(h.unregister().is_err());assert!(h.maintenance_blocked());
        h.service.registered=None;
        assert_eq!(h.reconcile_registration().unwrap().state,State::Unregistered);
        assert!(!h.maintenance_blocked());
    }
    #[test]fn external_home_start_and_exit(){
        let app=ApplicationId::new("sample.app").unwrap();
        let other=ApplicationId::new("other.app").unwrap();
        let mut h=HomeLifecycle::new(TestService{confirm:true,..TestService::default()});
        h.register(&app).unwrap();
        assert!(!h.maintenance_blocked());
        assert!(h.observe_home_start(&other).is_err());
        let g=h.observe_home_start(&app).unwrap();
        assert!(h.maintenance_blocked());
        assert!(h.observe_home_start(&app).is_err());
        h.observe(&app,g,Event::Suspended).unwrap();
        assert!(h.maintenance_blocked());
        h.observe(&app,g,Event::Resumed).unwrap();
        h.observe(&app,g,Event::Exited).unwrap();
        assert!(!h.maintenance_blocked());
    }
    #[test]fn lifecycle_bridge_preserves_independent_controller_vetoes(){
        use crate::{controller::Controller,settings::Settings,source_catalog::SourceCatalog,guard::NativeActivity};
        let app=ApplicationId::new("sample.app").unwrap();
        let mut home=HomeLifecycle::new(TestService{confirm:true,..TestService::default()});
        let mut c=Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap();
        home.register(&app).unwrap();
        c.sync_home_lifecycle(&home);
        assert!(!c.maintenance_blocked());
        let generation=home.request_launch().unwrap();
        c.sync_home_lifecycle(&home);assert!(c.maintenance_blocked());
        home.observe(&app,generation,Event::Started).unwrap();
        c.sync_home_lifecycle(&home);assert!(c.maintenance_blocked());
        home.observe(&app,generation,Event::Suspended).unwrap();
        c.sync_home_lifecycle(&home);assert!(c.maintenance_blocked());
        home.observe(&app,generation,Event::Resumed).unwrap();
        c.set_native_activity(NativeActivity::Running);
        home.observe(&app,generation,Event::Exited).unwrap();
        c.sync_home_lifecycle(&home);assert!(c.maintenance_blocked());
        c.set_maintenance_paused(true);
        c.set_native_activity(NativeActivity::Idle);assert!(c.maintenance_blocked());
        c.set_maintenance_paused(false);assert!(!c.maintenance_blocked());
    }
    #[test]fn ordered_events_reject_gaps_replays_and_unsequenced_exit(){
        let app=ApplicationId::new("sample.app").unwrap();
        let mut h=HomeLifecycle::new(TestService{confirm:true,..TestService::default()});
        h.register(&app).unwrap();
        let g=h.request_launch().unwrap();
        assert!(h.observe_ordered(&app,g,2,Event::Started).is_err());
        assert_eq!(h.observe_ordered(&app,g,1,Event::Started).unwrap(),State::Active);
        assert!(h.observe_ordered(&app,g,3,Event::Exited).is_err());
        assert!(h.observe(&app,g,Event::Exited).is_err());
        assert!(h.maintenance_blocked());
        assert_eq!(h.observe_ordered(&app,g,2,Event::Suspended).unwrap(),State::Suspended);
        assert!(h.observe_ordered(&app,g,2,Event::Resumed).is_err());
        assert_eq!(h.observe_ordered(&app,g,3,Event::Resumed).unwrap(),State::Active);
        assert_eq!(h.observe_ordered(&app,g,4,Event::Exited).unwrap(),State::Registered);
        let g2=h.request_launch().unwrap();
        assert!(h.observe_ordered(&app,g,5,Event::Exited).is_err());
        assert_eq!(h.observe_ordered(&app,g2,1,Event::Started).unwrap(),State::Active);
        h.observe_ordered(&app,g2,2,Event::Exited).unwrap();
        let g3=h.request_launch().unwrap();
        h.observe(&app,g3,Event::Started).unwrap();
        assert!(h.observe_ordered(&app,g3,1,Event::Exited).is_err());
        assert!(h.maintenance_blocked());
        h.observe(&app,g3,Event::Exited).unwrap();
    }
    #[test]fn rejects_paths_and_empty_ids(){
        for id in ["","../app","a/b","a b","a\\b"]{assert!(ApplicationId::new(id).is_err());}
    }
}
