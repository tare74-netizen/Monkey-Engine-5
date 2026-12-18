// SPDX-License-Identifier: GPL-3.0-or-later
//! Advisory policy for ordinary data copying; no I/O or authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode { Automatic, Manual, LearnOnly, Disabled }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillSource { LocalRemovable, Network }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision { Deny, Review, Permit }
#[derive(Debug, Clone, Copy)]
pub struct Policy {
    pub mode: Mode,
    pub local_writes_allowed: bool,
    pub paused: bool,
    pub foreground_active: bool,
    pub foreground_pressure: bool,
    pub allow_local_background: bool,
    pub allow_network_idle: bool,
    pub source_available: bool,
    pub remaining_write_budget: u64,
    pub remaining_capacity: u64,
}
#[derive(Debug, Clone, Copy)]
pub struct Proposal {
    pub source: FillSource,
    pub bytes: u64,
    pub already_ready: bool,
    pub repeated_io_wait: bool,
    pub manually_approved: bool,
}
impl Policy {
    /// Hard local vetoes apply even when a proposed item already exists.
    /// Space and write-budget checks apply only to new writes.
    pub(crate) fn allows_offer(self,p:Proposal)->bool{
        if !self.local_writes_allowed || self.paused || self.foreground_pressure
            || !self.source_available || p.already_ready || p.bytes == 0
            || matches!(self.mode, Mode::LearnOnly | Mode::Disabled) {
            return false;
        }
        match p.source{
            FillSource::Network=>!self.foreground_active&&self.allow_network_idle,
            FillSource::LocalRemovable=>!self.foreground_active||self.allow_local_background,
        }
    }
    /// Advisory only. Actual copies must atomically reserve budgets, recheck
    /// policy before writes, and verify bytes independently before publication.
    pub fn evaluate(self, p: Proposal) -> Decision {
        if !self.allows_offer(p)||p.bytes>self.remaining_write_budget||p.bytes>self.remaining_capacity{
            return Decision::Deny;
        }
        if p.manually_approved { return Decision::Permit; }
        match self.mode {
            Mode::Manual => Decision::Review,
            Mode::Automatic if p.repeated_io_wait => Decision::Permit,
            _ => Decision::Deny,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn policy() -> Policy {
        Policy { mode: Mode::Automatic, local_writes_allowed: true, paused: false,
            foreground_active: false, foreground_pressure: false,
            allow_local_background: true, allow_network_idle: true, source_available: true,
            remaining_write_budget: 16, remaining_capacity: 32 }
    }
    fn proposal(source: FillSource) -> Proposal {
        Proposal { source, bytes: 8, already_ready: false, repeated_io_wait: true, manually_approved: false }
    }
    #[test] fn network_idle_only() {
        let mut p = policy(); let q = proposal(FillSource::Network);
        assert_eq!(p.evaluate(q), Decision::Permit);
        p.foreground_active = true;
        assert_eq!(p.evaluate(q), Decision::Deny);
        assert_eq!(p.evaluate(Proposal { manually_approved: true, ..q }), Decision::Deny);
    }
    #[test] fn local_stops_on_pressure_or_removal() {
        let mut p = policy(); p.foreground_active = true;
        let q = proposal(FillSource::LocalRemovable);
        assert_eq!(p.evaluate(q), Decision::Permit);
        p.foreground_pressure = true;
        assert_eq!(p.evaluate(q), Decision::Deny);
        p.foreground_pressure = false; p.source_available = false;
        assert_eq!(p.evaluate(q), Decision::Deny);
    }
    #[test] fn veto_overrides_manual() {
        let p = Policy { local_writes_allowed: false, ..policy() };
        assert_eq!(p.evaluate(Proposal { manually_approved: true, ..proposal(FillSource::Network) }), Decision::Deny);
    }
    #[test] fn manual_review() {
        let p = Policy { mode: Mode::Manual, ..policy() }; let q = proposal(FillSource::Network);
        assert_eq!(p.evaluate(q), Decision::Review);
        assert_eq!(p.evaluate(Proposal { manually_approved: true, ..q }), Decision::Permit);
    }
    #[test] fn no_auto_fill_without_evidence() {
        assert_eq!(policy().evaluate(Proposal { repeated_io_wait: false, ..proposal(FillSource::Network) }), Decision::Deny);
    }
    #[test] fn budget_and_duplicates() {
        let p = policy(); let q = proposal(FillSource::Network);
        assert_eq!(p.evaluate(Proposal { already_ready: true, ..q }), Decision::Deny);
        assert_eq!(p.evaluate(Proposal { bytes: 17, ..q }), Decision::Deny);
        assert_eq!(p.evaluate(Proposal { bytes: 0, ..q }), Decision::Deny);
    }
    #[test] fn disabled_and_learning() {
        for mode in [Mode::LearnOnly, Mode::Disabled] {
            let p = Policy { mode, ..policy() };
            assert_eq!(p.evaluate(Proposal { manually_approved: true, ..proposal(FillSource::Network) }), Decision::Deny);
        }
    }
}
