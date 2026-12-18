// SPDX-License-Identifier: GPL-3.0-or-later
//! Native activity observations supplied by an authorized platform adapter.
//! No platform hooks, process discovery, or synthetic native events.
use crate::guard::NativeActivity;
use std::{io,time::{Duration,Instant},sync::atomic::{AtomicU64,Ordering}};
static NEXT_SUBSCRIPTION:AtomicU64=AtomicU64::new(1);

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Subscription(u64);
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Observation{
    pub subscription:Subscription,
    pub sequence:u64,
    pub activity:NativeActivity,
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct ActivityStatus{
    pub subscription:Subscription,
    pub last_sequence:Option<u64>,
    pub activity:NativeActivity,
}
/// Process-local ordering only. Authentication, event delivery and complete
/// system-wide activity snapshots are the adapter's responsibility.
#[derive(Default)]
pub struct ActivityMonitor{
    status:Option<ActivityStatus>,
    timeout:Option<Duration>,
    refreshed:Option<Instant>,
    #[cfg(test)]
    test_now:Option<Instant>,
}
impl ActivityMonitor{
    fn now(&self)->Instant{
        #[cfg(test)]
        if let Some(now)=self.test_now{return now;}
        Instant::now()
    }
    #[cfg(test)]
    pub(crate) fn set_test_time(&mut self,now:Instant){self.test_now=Some(now);}
    /// Optional maximum age of an authoritative complete snapshot.
    /// The adapter must poll/refresh the Controller before maintenance.
    pub fn with_timeout(timeout:Duration)->io::Result<Self>{
        if timeout.is_zero(){return Err(io::Error::new(io::ErrorKind::InvalidInput,"zero native observation timeout"));}
        Ok(Self{timeout:Some(timeout),..Self::default()})
    }
    fn expired_at(&self,now:Instant)->bool{
        match (self.timeout,self.refreshed){
            (Some(limit),Some(last))=>now.checked_duration_since(last).is_none_or(|age|age>=limit),
            _=>false,
        }
    }
    fn status_at(&self,now:Instant)->Option<ActivityStatus>{
        self.status.map(|mut state|{
            if self.expired_at(now){state.activity=NativeActivity::Unknown;}
            state
        })
    }
    pub fn status(&self)->Option<ActivityStatus>{self.status_at(self.now())}
    pub fn expired(&self)->bool{self.expired_at(self.now())}
    /// Starting/restarting a subscription invalidates all earlier observations.
    /// No maintenance is permitted until an authoritative snapshot is received.
    pub fn begin(&mut self)->io::Result<Subscription>{self.begin_at(self.now())}
    fn begin_at(&mut self,now:Instant)->io::Result<Subscription>{
        // IDs cannot collide across independent runtime instances in this
        // process. Exhaustion also revokes any formerly usable Idle state.
        let id=match NEXT_SUBSCRIPTION.try_update(Ordering::Relaxed,Ordering::Relaxed,|n|n.checked_add(1)){
            Ok(id)=>id,
            Err(_)=>{
                self.status=Some(ActivityStatus{subscription:Subscription(0),last_sequence:None,activity:NativeActivity::Unknown});
                self.refreshed=Some(now);
                return Err(io::Error::other("native activity subscription exhausted"));
            }
        };
        let subscription=Subscription(id);
        self.status=Some(ActivityStatus{subscription,last_sequence:None,activity:NativeActivity::Unknown});
        self.refreshed=Some(now);
        Ok(subscription)
    }
    /// Observations are complete snapshots, not incremental start/exit events.
    /// A delayed snapshot cannot overwrite a more recent one.
    pub fn observe(&mut self,observation:Observation)->io::Result<()>{
        self.observe_at(observation,self.now())
    }
    fn observe_at(&mut self,observation:Observation,now:Instant)->io::Result<()>{
        if self.expired_at(now){
            return Err(io::Error::new(io::ErrorKind::TimedOut,"native snapshot expired; start a new subscription"));
        }
        let state=self.status.as_mut().ok_or_else(||io::Error::other("no native activity subscription"))?;
        if state.subscription.0==0||state.subscription!=observation.subscription||state.last_sequence.is_some_and(|n|observation.sequence<=n){
            return Err(io::Error::other("stale native activity observation"));
        }
        state.last_sequence=Some(observation.sequence);
        state.activity=observation.activity;
        self.refreshed=Some(now);
        Ok(())
    }
    /// Lost stream or uncertain snapshot: revoke the subscription entirely.
    /// A fresh begin and authoritative snapshot are necessary for recovery.
    pub fn disconnected(&mut self,subscription:Subscription)->io::Result<()>{
        let state=self.status.as_mut().ok_or_else(||io::Error::other("no native activity subscription"))?;
        if state.subscription!=subscription{return Err(io::Error::other("stale native activity subscription"));}
        self.begin()?;
        Ok(())
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn lost_or_stale_observations_cannot_release_native_veto(){
        let mut m=ActivityMonitor::default();
        assert_eq!(m.status(),None);
        let a=m.begin().unwrap();
        assert_eq!(m.status().unwrap().activity,NativeActivity::Unknown);
        m.observe(Observation{subscription:a,sequence:4,activity:NativeActivity::Running}).unwrap();
        assert!(m.observe(Observation{subscription:a,sequence:3,activity:NativeActivity::Idle}).is_err());
        assert_eq!(m.status().unwrap().activity,NativeActivity::Running);
        m.disconnected(a).unwrap();
        assert!(m.observe(Observation{subscription:a,sequence:5,activity:NativeActivity::Idle}).is_err());
        assert_eq!(m.status().unwrap().activity,NativeActivity::Unknown);
        let b=m.begin().unwrap();assert_ne!(a,b);
        assert!(m.disconnected(a).is_err());
        m.observe(Observation{subscription:b,sequence:0,activity:NativeActivity::Idle}).unwrap();
        assert_eq!(m.status().unwrap().activity,NativeActivity::Idle);
    }

    #[test]fn subscriptions_do_not_collide_between_runtime_instances(){
        let mut a=ActivityMonitor::default();
        let mut b=ActivityMonitor::default();
        let first=a.begin().unwrap();
        let second=b.begin().unwrap();
        assert_ne!(first,second);
        assert!(b.observe(Observation{subscription:first,sequence:1,activity:NativeActivity::Idle}).is_err());
        assert_eq!(b.status().unwrap().activity,NativeActivity::Unknown);
        assert!(b.disconnected(first).is_err());
        b.observe(Observation{subscription:second,sequence:1,activity:NativeActivity::Running}).unwrap();
        assert_eq!(b.status().unwrap().activity,NativeActivity::Running);
    }
    #[test]fn timeout_requires_fresh_subscription_and_never_reuses_expired_idle(){
        let mut m=ActivityMonitor::with_timeout(Duration::from_secs(5)).unwrap();
        let now=Instant::now();
        let a=m.begin_at(now).unwrap();
        let idle=Observation{subscription:a,sequence:1,activity:NativeActivity::Idle};
        m.observe_at(idle,now).unwrap();
        assert_eq!(m.status_at(now+Duration::from_secs(4)).unwrap().activity,NativeActivity::Idle);
        let expired=now+Duration::from_secs(5);
        assert_eq!(m.status_at(expired).unwrap().activity,NativeActivity::Unknown);
        assert!(m.observe_at(Observation{sequence:2,..idle},expired).is_err());
        let b=m.begin_at(expired).unwrap();
        assert!(m.observe_at(Observation{sequence:3,..idle},expired).is_err());
        m.observe_at(Observation{subscription:b,sequence:1,activity:NativeActivity::Idle},expired).unwrap();
        assert_eq!(m.status_at(expired).unwrap().activity,NativeActivity::Idle);
    }
}
