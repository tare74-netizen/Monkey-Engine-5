// SPDX-License-Identifier: GPL-3.0-or-later
//! Generic host workload health reporting and maintenance policy.
//! No platform hooks, background tasks or network connection management.
use crate::cache_policy::Policy;

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Bottleneck { Unknown, Input, Processing, Balanced }
#[derive(Debug,Clone,Copy,Default)]
pub struct BatchTiming { pub input_us:u64, pub processing_us:u64, pub bytes:u64 }
#[derive(Debug,Clone,Copy,Default)]
pub struct GuardReport {
    /// Successfully completed measured operations.
    pub successful:u64,
    /// Rejected or failed operations reported by the caller.
    pub failed:u64,
    /// Subset of failed operations classified as integrity failures.
    pub integrity_failures:u64,
    /// Pressure observations reported by the caller; not a duration.
    pub pressure_events:u64,
    /// Most recent successful measurement, retained across failures.
    /// This does not indicate that the most recent attempted operation succeeded.
    pub last:Option<BatchTiming>,
}
/// Independent platform lifecycle reasons, supplied by a trusted adapter.
/// The portable build does not infer a native game from browser activity.
#[derive(Debug,Clone,Copy,Default,PartialEq,Eq)]
pub enum NativeActivity { #[default] Idle, Running, Suspended, Unknown }
#[derive(Debug,Clone,Copy,Default)]
pub struct Guard {
    report:GuardReport,
    paused:bool,
    native:NativeActivity,
    home_busy:bool,
    installation_busy:bool,
    launch_pending:bool,
    foreground_busy:bool,
    resource_pressure:bool,
    input_streak:u8,
    processing_streak:u8,
    balanced_streak:u8,
}
impl Guard {
    pub fn report(&self)->GuardReport{self.report}
    pub fn set_workload(&mut self,foreground_busy:bool,resource_pressure:bool){
        self.foreground_busy=foreground_busy;self.resource_pressure=resource_pressure;
    }
    pub fn set_paused(&mut self,paused:bool){self.paused=paused;}
    pub fn pressure(&self)->bool{self.resource_pressure}
    pub fn set_native_activity(&mut self,activity:NativeActivity){self.native=activity;}
    pub fn native_activity(&self)->NativeActivity{self.native}
    pub fn set_home_busy(&mut self,busy:bool){self.home_busy=busy;}
    pub fn home_busy(&self)->bool{self.home_busy}
    pub fn set_installation_busy(&mut self,busy:bool){self.installation_busy=busy;}
    pub fn installation_busy(&self)->bool{self.installation_busy}
    pub fn set_launch_pending(&mut self,pending:bool){self.launch_pending=pending;}
    pub fn manually_paused(&self)->bool{self.paused}
    pub fn maintenance_paused(&self)->bool{self.paused||self.home_busy||self.installation_busy||self.launch_pending||self.native!=NativeActivity::Idle}
    pub fn foreground_busy(&self)->bool{self.foreground_busy}
    pub fn maintenance_blocked(&self)->bool{self.maintenance_paused()||self.foreground_busy||self.resource_pressure}
    pub fn record_success(&mut self,t:BatchTiming){
        self.report.successful=self.report.successful.saturating_add(1);
        self.report.last=Some(t);
        // An empty operation cannot establish a throughput bottleneck.
        if t.bytes==0 || (t.input_us==0 && t.processing_us==0) {
            self.input_streak=0;self.processing_streak=0;self.balanced_streak=0;
        }else if t.input_us>t.processing_us.saturating_mul(2){
            self.input_streak=self.input_streak.saturating_add(1);self.processing_streak=0;self.balanced_streak=0;
        }else if t.processing_us>t.input_us.saturating_mul(2){
            self.processing_streak=self.processing_streak.saturating_add(1);self.input_streak=0;self.balanced_streak=0;
        }else{self.input_streak=0;self.processing_streak=0;self.balanced_streak=self.balanced_streak.saturating_add(1);}
    }
    pub fn record_failure(&mut self,integrity:bool){
        self.report.failed=self.report.failed.saturating_add(1);
        if integrity{self.report.integrity_failures=self.report.integrity_failures.saturating_add(1);}
        self.input_streak=0;self.processing_streak=0;self.balanced_streak=0;
    }
    pub fn record_pressure(&mut self){
        self.report.pressure_events=self.report.pressure_events.saturating_add(1);
    }
    /// Descriptive timing indicator, not proof of the underlying cause.
    pub fn bottleneck(&self)->Bottleneck{
        if self.report.successful<3{return Bottleneck::Unknown;}
        if self.input_streak>=3{Bottleneck::Input}
        else if self.processing_streak>=3{Bottleneck::Processing}
        else if self.balanced_streak>=3{Bottleneck::Balanced}
        else{Bottleneck::Unknown}
    }
    /// Restrict maintenance policy; never relax any caller restriction.
    pub fn restrict(&self,mut policy:Policy)->Policy{
        policy.paused|=self.maintenance_paused();
        policy.foreground_active|=self.foreground_busy;
        policy.foreground_pressure|=self.resource_pressure;
        policy
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use crate::cache_policy::{Mode,Proposal,FillSource,Decision};
    fn policy()->Policy{Policy{mode:Mode::Automatic,local_writes_allowed:true,paused:false,
        foreground_active:false,foreground_pressure:false,allow_local_background:true,
        allow_network_idle:true,source_available:true,remaining_write_budget:64,remaining_capacity:64}}
    fn proposal()->Proposal{Proposal{source:FillSource::Network,bytes:4,already_ready:false,
        repeated_io_wait:true,manually_approved:true}}
    #[test] fn timing_requires_repeated_evidence(){
        let mut g=Guard::default();let t=BatchTiming{input_us:100,processing_us:10,bytes:64};
        for _ in 0..2{g.record_success(t);}
        assert_eq!(g.bottleneck(),Bottleneck::Unknown);
        g.record_success(t);assert_eq!(g.bottleneck(),Bottleneck::Input);
        g.record_failure(true);assert_eq!(g.report().integrity_failures,1);
        assert_eq!(g.bottleneck(),Bottleneck::Unknown);
        let balanced=BatchTiming{input_us:50,processing_us:50,bytes:64};
        for _ in 0..2{g.record_success(balanced);}
        assert_eq!(g.bottleneck(),Bottleneck::Unknown);
        g.record_success(balanced);
        assert_eq!(g.bottleneck(),Bottleneck::Balanced);
        for _ in 0..3{g.record_success(BatchTiming{bytes:64,..BatchTiming::default()});}
        assert_eq!(g.bottleneck(),Bottleneck::Unknown);
    }
    #[test] fn empty_operations_do_not_establish_bottleneck(){
        let mut g=Guard::default();
        for _ in 0..4 {
            g.record_success(BatchTiming{input_us:100,processing_us:1,bytes:0});
        }
        assert_eq!(g.bottleneck(),Bottleneck::Unknown);
        assert_eq!(g.report().successful,4);
        for _ in 0..3 {
            g.record_success(BatchTiming{input_us:100,processing_us:1,bytes:64});
        }
        assert_eq!(g.bottleneck(),Bottleneck::Input);
    }
    #[test] fn maintenance_veto(){
        let mut g=Guard::default();let p=policy();let q=proposal();
        assert_eq!(g.restrict(p).evaluate(q),Decision::Permit);
        g.set_workload(true,false);assert_eq!(g.restrict(p).evaluate(q),Decision::Deny);
        g.set_workload(false,true);assert_eq!(g.restrict(p).evaluate(q),Decision::Deny);
        g.set_workload(false,false);g.set_paused(true);
        assert_eq!(g.restrict(p).evaluate(q),Decision::Deny);
        g.set_paused(false);
        assert!(!g.restrict(Policy{local_writes_allowed:false,..p}).local_writes_allowed);
    }
    #[test] fn maintenance_gate_preserves_independent_vetoes(){
        let mut g=Guard::default();
        assert!(!g.maintenance_blocked());
        g.set_workload(true,false);assert!(g.maintenance_blocked());
        g.set_paused(true);g.set_workload(false,false);assert!(g.maintenance_blocked());
        g.set_workload(false,true);g.set_paused(false);assert!(g.maintenance_blocked());
        g.set_workload(false,false);assert!(!g.maintenance_blocked());
    }
    #[test] fn platform_vetoes_do_not_clear_manual_or_pressure_vetoes(){
        let mut g=Guard::default();
        for activity in [NativeActivity::Running,NativeActivity::Suspended,NativeActivity::Unknown]{
            g.set_native_activity(activity);
            assert!(g.maintenance_blocked());
            assert_eq!(g.restrict(policy()).evaluate(proposal()),Decision::Deny);
        }
        g.set_paused(true);g.set_native_activity(NativeActivity::Idle);
        assert!(g.maintenance_blocked());
        g.set_home_busy(true);g.set_paused(false);
        assert!(g.maintenance_blocked());
        g.set_workload(false,true);g.set_home_busy(false);
        assert!(g.maintenance_blocked());
        g.set_workload(false,false);
        assert!(!g.maintenance_blocked());
    }
    #[test] fn installation_veto_is_independent_of_game_exit(){
        let mut g=Guard::default();
        g.set_installation_busy(true);
        g.set_native_activity(NativeActivity::Running);
        g.set_native_activity(NativeActivity::Idle);
        assert!(g.maintenance_blocked());
        assert_eq!(g.restrict(policy()).evaluate(proposal()),Decision::Deny);
        g.set_paused(true);
        g.set_installation_busy(false);
        assert!(g.maintenance_blocked());
        g.set_paused(false);
        assert!(!g.maintenance_blocked());
    }
    #[test] fn pressure_is_counted(){
        let mut g=Guard::default();g.set_workload(false,true);assert!(g.pressure());
        g.record_pressure();assert_eq!(g.report().pressure_events,1);
    }
}
