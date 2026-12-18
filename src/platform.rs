// SPDX-License-Identifier: GPL-3.0-or-later
//! Platform capability boundary. No firmware modifications, executable
//! overlays, process discovery, or installation implementation.
//! The portable controller remains the sole owner of ordinary data work.
use crate::{application_runtime::ApplicationRuntime,controller::Controller,
    guard::NativeActivity,home_lifecycle::HomeService,platform_activity::{Observation,Subscription}};
use std::io;

/// Availability is declared by an actual supported platform implementation,
/// never inferred from an SDK link, library name, or user preference.
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub struct Capabilities{
    pub installed_home:bool,
    pub native_activity:bool,
    pub safe_device_removal:bool,
    pub native_input:bool,
}
impl Capabilities{
    /// Home actions require a complete activity provider as well as a service.
    pub fn home_ready(self)->bool{self.installed_home&&self.native_activity}
}

/// Read-only complete activity snapshots from a supported provider.
/// Unknown must be returned when a full snapshot cannot be established.
pub trait ActivityProvider{
    fn complete_activity(&mut self)->io::Result<NativeActivity>;
}

/// One owner of the provider and observation sequence. The application
/// event loop invokes poll; no background thread or second guard is created.
pub struct ActivityBridge<P>{
    provider:P,
    subscription:Option<Subscription>,
    sequence:u64,
}
impl<P:ActivityProvider> ActivityBridge<P>{
    pub fn new(provider:P)->Self{Self{provider,subscription:None,sequence:0}}
    /// Adopt the fresh subscription returned by new_observed/new_platform.
    /// No earlier observation may have been published on this subscription.
    pub fn attach(provider:P,subscription:Subscription)->Self{
        Self{provider,subscription:Some(subscription),sequence:0}
    }
    /// Provider diagnostics only. Historical evidence may be stale; the
    /// runtime observation monitor remains authoritative for guard state.
    pub fn provider(&self)->&P{&self.provider}
    pub fn poll<S:HomeService,T>(&mut self,runtime:&mut ApplicationRuntime<S,T>,
        controller:&mut Controller<'_>)->io::Result<()>{
        runtime.sync_guard(controller);
        // A runtime action can invalidate the bridge subscription (for
        // example a standard OS launch request). Do not query against that
        // stale subscription or revoke a newer owner's observation.
        if runtime.native_observation_expired()||self.subscription.is_some_and(|s|runtime.status().native_activity.is_none_or(|a|a.subscription!=s)){
            self.subscription=None;
        }
        let subscription=match self.subscription{
            Some(s)=>s,
            None=>{
                let s=runtime.begin_native_observation(controller)?;
                self.subscription=Some(s);self.sequence=0;s
            }
        };
        let activity=match self.provider.complete_activity(){
            Ok(a)=>a,
            Err(e)=>{
                self.subscription=None;
                runtime.native_observation_lost(controller,subscription)?;
                return Err(e);
            }
        };
        let Some(sequence)=self.sequence.checked_add(1)else{
            self.subscription=None;
            runtime.native_observation_lost(controller,subscription)?;
            return Err(io::Error::other("native activity sequence exhausted"));
        };
        let result=runtime.observe_native_activity(controller,Observation{subscription,sequence,activity});
        if let Err(e)=result{
            self.subscription=None;
            runtime.native_observation_lost(controller,subscription)?;
            return Err(e);
        }
        self.sequence=sequence;
        Ok(())
    }
    pub fn disconnect<S:HomeService,T>(&mut self,runtime:&mut ApplicationRuntime<S,T>,
        controller:&mut Controller<'_>)->io::Result<()>{
        // An accepted launch can invalidate the subscription before the
        // owner disconnects. Never revoke a newer owner's observation.
        if let Some(subscription)=self.subscription.take(){
            if runtime.status().native_activity.is_some_and(|a|a.subscription==subscription){
                runtime.native_observation_lost(controller,subscription)?;
            }
        }
        runtime.sync_guard(controller);
        Ok(())
    }
}

/// A single bounded cooperative step. The owner calls this after its
/// activity poll; a blocked step never invokes the supplied work. No
/// extra scheduler, worker pool, or queue is created. Foreground data
/// reads remain separate. Already running work must finish on the owner
/// thread before this boundary can be reached.
pub fn background_step<'s,S:HomeService,T,R,E>(
    runtime:&mut ApplicationRuntime<S,T>,
    controller:&mut Controller<'s>,
    work:impl FnOnce(&mut ApplicationRuntime<S,T>,&mut Controller<'s>)->Result<R,E>,
)->Result<Option<R>,E>{
    runtime.sync_guard(controller);
    if controller.maintenance_blocked(){return Ok(None);}
    work(runtime,controller).map(Some)
}

/// Single portable operation for closing a reader, whether the user is
/// finished reading or preparing OS-managed device removal. This is not a
/// device eject; the platform must independently check all other users.
pub fn release_reader<S:HomeService,T>(runtime:&mut ApplicationRuntime<S,T>,
    checkpoint:impl FnOnce()->io::Result<()>)->io::Result<()>{
    runtime.release_preview_after(checkpoint)
}

/// Identity of one observed mount, not a persistent device serial.
/// The slot, filesystem ID and reported source must all match.
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct MountIdentity{
    pub slot:u32,
    pub filesystem_id:[u8;8],
    pub source:Vec<u8>,
}
#[derive(Clone,Debug,PartialEq,Eq)]
pub enum MountEvidence{Present(MountIdentity),Absent,Unknown}
pub const USB_SLOTS:usize=8;

/// Bounded diagnostic inventory. A failed query or inconsistent identity
/// is Unknown for that slot, not a claim that the device is absent.
pub fn mount_inventory(mut observe:impl FnMut(u32)->io::Result<MountEvidence>)->[MountEvidence;USB_SLOTS]{
    std::array::from_fn(|i|{
        match observe(i as u32){
            Ok(MountEvidence::Present(id)) if id.slot==i as u32&&!id.source.is_empty()=>MountEvidence::Present(id),
            Ok(MountEvidence::Absent)=>MountEvidence::Absent,
            _=>MountEvidence::Unknown,
        }
    })
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum RemovalPreparation{
    ReaderReleasedMountUnchanged,
    ReaderReleasedMountChanged,
}

/// Release only Monkey's reader after an explicit mount selection.
/// Recheck identity before and after the existing checkpoint/close.
/// The OS still owns physical removal and checks all other device users.
/// This is not a permission token or a guarantee against later replacement.
pub fn prepare_device_removal<S:HomeService,T>(
    runtime:&mut ApplicationRuntime<S,T>,
    expected:&MountIdentity,
    mut observe:impl FnMut(u32)->io::Result<MountEvidence>,
    checkpoint:impl FnOnce()->io::Result<()>,
)->io::Result<RemovalPreparation>{
    if expected.slot>=USB_SLOTS as u32||expected.source.is_empty(){
        return Err(io::Error::new(io::ErrorKind::InvalidInput,"invalid selected mount identity"));
    }
    // A native installation may still be consuming an external source.
    // Do not encourage its removal even when Monkey's reader is idle.
    if runtime.installation_blocks()||runtime.launch_pending(){
        return Err(io::Error::new(io::ErrorKind::WouldBlock,"installation or launch state unresolved"));
    }
    if observe(expected.slot)?!=MountEvidence::Present(expected.clone()){
        return Err(io::Error::other("selected mount absent, changed or uncertain"));
    }
    release_reader(runtime,checkpoint)?;
    // A failed post-check must not imply the reader remains open.
    Ok(match observe(expected.slot){
        Ok(MountEvidence::Present(actual)) if actual==*expected=>RemovalPreparation::ReaderReleasedMountUnchanged,
        _=>RemovalPreparation::ReaderReleasedMountChanged,
    })
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum EjectSubmission{
    Accepted,
    ReaderClosedMountChanged,
    ReaderClosedGuardChanged,
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum EjectObservation{StillMounted,MountAbsent,ChangedOrUnknown}

/// Explicit ordinary OS eject request. The application owner must
/// serialize the entire operation and independently ensure no other
/// Monkey-owned resource retains the selected device. The OS remains
/// responsible for rejecting a busy device. Success is acceptance only.
pub fn request_device_eject<S:HomeService,T>(
    runtime:&mut ApplicationRuntime<S,T>,
    controller:&mut Controller<'_>,
    expected:&MountIdentity,
    observe:impl FnMut(u32)->io::Result<MountEvidence>,
    checkpoint:impl FnOnce()->io::Result<()>,
    request:impl FnOnce(&MountIdentity)->io::Result<()>,
)->io::Result<EjectSubmission>{
    runtime.sync_guard(controller);
    if controller.maintenance_blocked()||
        !runtime.status().native_activity.is_some_and(|s|s.activity==NativeActivity::Idle){
        return Err(io::Error::new(io::ErrorKind::WouldBlock,"fresh native idle evidence required"));
    }
    if prepare_device_removal(runtime,expected,observe,checkpoint)?!=RemovalPreparation::ReaderReleasedMountUnchanged{
        return Ok(EjectSubmission::ReaderClosedMountChanged);
    }
    // A checkpoint can outlive the observation lifetime. Never reuse
    // expired idle evidence or imply the already closed reader is open.
    runtime.sync_guard(controller);
    if controller.maintenance_blocked()||
        !runtime.status().native_activity.is_some_and(|s|s.activity==NativeActivity::Idle){
        return Ok(EjectSubmission::ReaderClosedGuardChanged);
    }
    request(expected)?;
    Ok(EjectSubmission::Accepted)
}

/// Read-only follow-up: a replacement is not successful removal, and an
/// absent mount does not prove that the physical device was disconnected.
pub fn observe_eject(expected:&MountIdentity,observe:impl FnOnce(u32)->io::Result<MountEvidence>)->EjectObservation{
    match observe(expected.slot){
        Ok(MountEvidence::Present(actual)) if actual==*expected=>EjectObservation::StillMounted,
        Ok(MountEvidence::Absent)=>EjectObservation::MountAbsent,
        _=>EjectObservation::ChangedOrUnknown,
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use crate::{home_lifecycle::UnavailableService,settings::Settings,source_catalog::SourceCatalog};
    struct Provider{fail:bool}
    impl ActivityProvider for Provider{
        fn complete_activity(&mut self)->io::Result<NativeActivity>{
            if self.fail{Err(io::Error::other("provider disconnected"))}else{Ok(NativeActivity::Idle)}
        }
    }
    #[test]fn bridge_reuses_guard_and_recovers_only_on_fresh_snapshot(){
        let mut c=Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap();
        let mut runtime=ApplicationRuntime::<_,u8>::new(UnavailableService);
        let mut bridge=ActivityBridge::new(Provider{fail:false});
        bridge.poll(&mut runtime,&mut c).unwrap();
        assert!(!c.maintenance_blocked());
        bridge.provider.fail=true;
        assert!(bridge.poll(&mut runtime,&mut c).is_err());
        assert!(c.maintenance_blocked());
        bridge.provider.fail=false;
        c.set_maintenance_paused(true);
        bridge.poll(&mut runtime,&mut c).unwrap();
        assert!(c.maintenance_blocked());
        c.set_maintenance_paused(false);
        assert!(!c.maintenance_blocked());
        bridge.disconnect(&mut runtime,&mut c).unwrap();
        assert!(c.maintenance_blocked());
    }
    #[test]fn bridge_restarts_after_runtime_invalidates_subscription(){
        let mut c=Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap();
        let (mut runtime,initial)=ApplicationRuntime::<_,u8>::new_observed(UnavailableService,&mut c).unwrap();
        let mut bridge=ActivityBridge::attach(Provider{fail:false},initial);
        bridge.poll(&mut runtime,&mut c).unwrap();
        let title=crate::home_lifecycle::ApplicationId::new("PPSA12345").unwrap();
        runtime.request_external_launch(&mut c,&title,|_|Ok(())).unwrap();
        let invalidated=runtime.status().native_activity.unwrap().subscription;
        assert_ne!(initial,invalidated);
        assert!(c.maintenance_blocked());
        bridge.provider.fail=true;
        assert!(bridge.poll(&mut runtime,&mut c).is_err());
        assert!(c.maintenance_blocked());
        bridge.provider.fail=false;
        bridge.poll(&mut runtime,&mut c).unwrap();
        let status=runtime.status().native_activity.unwrap();
        assert_ne!(status.subscription,initial);
        assert_eq!(status.last_sequence,Some(1));
        assert_eq!(status.activity,NativeActivity::Idle);
        assert!(c.maintenance_blocked());
        let launch=runtime.status().external_launch.unwrap();
        runtime.reconcile_external_launch(&mut c,&title,launch.generation,crate::application_runtime::LaunchOutcome::Finished).unwrap();
        assert!(!c.maintenance_blocked());
    }
    #[test]fn bridge_disconnect_after_invalidation_preserves_current_observation(){
        let mut c=Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap();
        let (mut runtime,initial)=ApplicationRuntime::<_,u8>::new_observed(UnavailableService,&mut c).unwrap();
        let mut bridge=ActivityBridge::attach(Provider{fail:false},initial);
        bridge.poll(&mut runtime,&mut c).unwrap();
        let replacement=runtime.begin_native_observation(&mut c).unwrap();
        assert_ne!(replacement,initial);
        bridge.disconnect(&mut runtime,&mut c).unwrap();
        assert!(c.maintenance_blocked());
        assert_eq!(runtime.status().native_activity.unwrap().subscription,replacement);
        let mut current=ActivityBridge::attach(Provider{fail:false},replacement);
        current.poll(&mut runtime,&mut c).unwrap();
        let observed=runtime.status().native_activity;
        bridge.disconnect(&mut runtime,&mut c).unwrap();
        assert_eq!(runtime.status().native_activity,observed);
        current.disconnect(&mut runtime,&mut c).unwrap();
        assert!(c.maintenance_blocked());
    }
    #[test]fn observed_start_uses_one_subscription_without_home(){
        let mut c=Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap();
        let (mut runtime,subscription)=ApplicationRuntime::<_,u8>::new_observed(UnavailableService,&mut c).unwrap();
        let mut bridge=ActivityBridge::attach(Provider{fail:false},subscription);
        assert!(c.maintenance_blocked());
        bridge.poll(&mut runtime,&mut c).unwrap();
        let status=runtime.status().native_activity.unwrap();
        assert_eq!(status.subscription,subscription);
        assert_eq!(status.last_sequence,Some(1));
        assert!(!c.maintenance_blocked());
        bridge.disconnect(&mut runtime,&mut c).unwrap();
        assert!(c.maintenance_blocked());
        bridge.poll(&mut runtime,&mut c).unwrap();
        assert_ne!(runtime.status().native_activity.unwrap().subscription,subscription);
        assert!(!c.maintenance_blocked());
    }
    #[test]fn usb_inventory_distinguishes_absence_from_query_failure_and_wrong_slot(){
        let result=mount_inventory(|slot|match slot{
            0=>Ok(MountEvidence::Present(MountIdentity{slot,filesystem_id:[1;8],source:b"device-a".to_vec()})),
            1=>Ok(MountEvidence::Absent),
            2=>Err(io::Error::other("service unavailable")),
            3=>Ok(MountEvidence::Present(MountIdentity{slot:4,filesystem_id:[2;8],source:b"device-b".to_vec()})),
            4=>Ok(MountEvidence::Present(MountIdentity{slot,filesystem_id:[0;8],source:Vec::new()})),
            _=>Ok(MountEvidence::Unknown),
        });
        assert!(matches!(&result[0],MountEvidence::Present(id) if id.slot==0));
        assert_eq!(result[1],MountEvidence::Absent);
        assert!(result[2..].iter().all(|e|*e==MountEvidence::Unknown));
    }
    #[test]fn explicit_eject_requires_idle_and_distinguishes_acceptance_from_absence(){
        let mut c=Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap();
        let (mut runtime,sub)=ApplicationRuntime::<_,u8>::new_observed(UnavailableService,&mut c).unwrap();
        runtime.publish_preview(7).unwrap();
        let id=MountIdentity{slot:0,filesystem_id:[1;8],source:b"device-a".to_vec()};
        assert!(request_device_eject(&mut runtime,&mut c,&id,|_|panic!("no idle"),||panic!("no checkpoint"),|_|panic!("no request")).is_err());
        assert_eq!(runtime.preview(),Some(&7));
        runtime.observe_native_activity(&mut c,Observation{subscription:sub,sequence:1,activity:NativeActivity::Idle}).unwrap();
        assert!(request_device_eject(&mut runtime,&mut c,&id,|_|Ok(MountEvidence::Present(id.clone())),
            ||Err(io::Error::other("checkpoint failed")),|_|panic!("no request")).is_err());
        assert_eq!(runtime.preview(),Some(&7));
        let mut calls=0;
        let result=request_device_eject(&mut runtime,&mut c,&id,|_|{
            calls+=1;
            if calls==1{Ok(MountEvidence::Present(id.clone()))}else{Ok(MountEvidence::Unknown)}
        },||Ok(()),|_|panic!("mount changed")).unwrap();
        assert_eq!(result,EjectSubmission::ReaderClosedMountChanged);
        assert!(!runtime.has_preview());
        runtime.publish_preview(8).unwrap();
        let result=request_device_eject(&mut runtime,&mut c,&id,|_|Ok(MountEvidence::Present(id.clone())),
            ||Ok(()),|actual|{assert_eq!(actual,&id);Ok(())}).unwrap();
        assert_eq!(result,EjectSubmission::Accepted);
        assert!(!runtime.has_preview());
        assert_eq!(observe_eject(&id,|_|Ok(MountEvidence::Present(id.clone()))),EjectObservation::StillMounted);
        assert_eq!(observe_eject(&id,|_|Ok(MountEvidence::Absent)),EjectObservation::MountAbsent);
        assert_eq!(observe_eject(&id,|_|Err(io::Error::other("lost service"))),EjectObservation::ChangedOrUnknown);
        let mut different=id.clone();different.filesystem_id=[2;8];
        assert_eq!(observe_eject(&id,|_|Ok(MountEvidence::Present(different))),EjectObservation::ChangedOrUnknown);
    }
    #[test]fn device_preparation_defers_unresolved_installation(){
        let mut c=Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap();
        let mut runtime=ApplicationRuntime::new(UnavailableService);
        runtime.publish_preview(7u8).unwrap();
        let id=MountIdentity{slot:0,filesystem_id:[1;8],source:b"device-a".to_vec()};
        let g=runtime.track_installation(&mut c,crate::home_lifecycle::ApplicationId::new("PPSA12345").unwrap()).unwrap();
        assert!(prepare_device_removal(&mut runtime,&id,|_|panic!("must not observe"),||panic!("must not close")).is_err());
        assert_eq!(runtime.preview(),Some(&7));
        runtime.reconcile_installation(&mut c,g,|_|Ok(Some(crate::application_runtime::InstallationEvidence::NotInstallingPresent))).unwrap();
        assert!(prepare_device_removal(&mut runtime,&id,|_|Ok(MountEvidence::Present(id.clone())),||Ok(())).is_ok());
        assert!(!runtime.has_preview());
    }
    #[test]fn device_preparation_rechecks_identity_and_preserves_checkpoint(){
        let mut runtime=ApplicationRuntime::new(UnavailableService);
        runtime.publish_preview(7u8).unwrap();
        let id=MountIdentity{slot:0,filesystem_id:[1;8],source:b"device-a".to_vec()};
        let other=MountIdentity{filesystem_id:[2;8],..id.clone()};
        assert!(prepare_device_removal(&mut runtime,&id,|_|Ok(MountEvidence::Present(other.clone())),||panic!("must not checkpoint")).is_err());
        assert_eq!(runtime.preview(),Some(&7));
        let different_source=MountIdentity{source:b"device-b".to_vec(),..id.clone()};
        assert!(prepare_device_removal(&mut runtime,&id,|_|Ok(MountEvidence::Present(different_source.clone())),||panic!("must not checkpoint")).is_err());
        assert!(prepare_device_removal(&mut runtime,&id,|_|Ok(MountEvidence::Unknown),||panic!("must not checkpoint")).is_err());
        assert_eq!(runtime.preview(),Some(&7));
        assert!(prepare_device_removal(&mut runtime,&id,|_|Ok(MountEvidence::Present(id.clone())),||Err(io::Error::other("checkpoint failed"))).is_err());
        assert_eq!(runtime.preview(),Some(&7));
        let mut calls=0;
        let result=prepare_device_removal(&mut runtime,&id,|slot|{
            assert_eq!(slot,0);calls+=1;
            Ok(MountEvidence::Present(if calls==1{id.clone()}else{other.clone()}))
        },||Ok(())).unwrap();
        assert_eq!(result,RemovalPreparation::ReaderReleasedMountChanged);
        assert!(!runtime.has_preview());
        runtime.publish_preview(8).unwrap();
        let result=prepare_device_removal(&mut runtime,&id,|_|Ok(MountEvidence::Present(id.clone())),||Ok(())).unwrap();
        assert_eq!(result,RemovalPreparation::ReaderReleasedMountUnchanged);
        assert!(!runtime.has_preview());
    }
    #[test]fn background_step_yields_without_invoking_work_until_confirmed_idle(){
        let mut c=Controller::new(Settings::default(),SourceCatalog::new(1),None).unwrap();
        let (mut runtime,sub)=ApplicationRuntime::<_,u8>::new_observed(UnavailableService,&mut c).unwrap();
        let blocked=|_: &mut ApplicationRuntime<UnavailableService,u8>,_: &mut Controller<'_>|->io::Result<u8>{
            panic!("blocked background work must not run")
        };
        assert_eq!(background_step(&mut runtime,&mut c,blocked).unwrap(),None);
        runtime.observe_native_activity(&mut c,Observation{subscription:sub,sequence:1,activity:NativeActivity::Running}).unwrap();
        assert_eq!(background_step(&mut runtime,&mut c,blocked).unwrap(),None);
        runtime.observe_native_activity(&mut c,Observation{subscription:sub,sequence:2,activity:NativeActivity::Suspended}).unwrap();
        assert_eq!(background_step(&mut runtime,&mut c,blocked).unwrap(),None);
        let g=runtime.track_installation(&mut c,crate::home_lifecycle::ApplicationId::new("PPSA12345").unwrap()).unwrap();
        runtime.observe_native_activity(&mut c,Observation{subscription:sub,sequence:3,activity:NativeActivity::Idle}).unwrap();
        assert_eq!(background_step(&mut runtime,&mut c,blocked).unwrap(),None);
        runtime.reconcile_installation(&mut c,g,|_|Ok(Some(crate::application_runtime::InstallationEvidence::NotInstallingPresent))).unwrap();
        c.set_maintenance_paused(true);
        assert_eq!(background_step(&mut runtime,&mut c,blocked).unwrap(),None);
        c.set_maintenance_paused(false);
        assert_eq!(background_step(&mut runtime,&mut c,|_,_|Ok::<_,io::Error>(7)).unwrap(),Some(7));
        runtime.native_observation_lost(&mut c,sub).unwrap();
        assert_eq!(background_step(&mut runtime,&mut c,blocked).unwrap(),None);
    }
    #[test]fn capabilities_do_not_infer_home_support(){
        assert!(!Capabilities::default().home_ready());
        assert!(!Capabilities{installed_home:true,..Capabilities::default()}.home_ready());
        assert!(Capabilities{installed_home:true,native_activity:true,..Capabilities::default()}.home_ready());
    }
    #[test]fn release_uses_existing_checkpoint_and_keeps_reader_on_failure(){
        let mut runtime=ApplicationRuntime::new(UnavailableService);
        runtime.publish_preview(1u8).unwrap();
        assert!(release_reader(&mut runtime,||Err(io::Error::other("checkpoint failed"))).is_err());
        assert_eq!(runtime.preview(),Some(&1));
        release_reader(&mut runtime,||Ok(())).unwrap();
        assert!(!runtime.has_preview());
    }
}
