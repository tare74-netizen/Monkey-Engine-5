// SPDX-License-Identifier: GPL-3.0-or-later
//! Advisory worker sizing between bounded batches. No platform calls.
#[derive(Debug, Clone, Copy)]
pub struct Observation {
    pub queued: usize,
    pub decode_us: u64,
    pub io_us: u64,
    pub resource_pressure: bool,
}
pub struct AdaptiveWorkers { current: usize, min: usize, max: usize, up: u8, down: u8 }
impl AdaptiveWorkers {
    pub fn new(min: usize, max: usize, initial: usize) -> Option<Self> {
        if min == 0 || max > 64 || min > initial || initial > max { return None; }
        Some(Self { current: initial, min, max, up: 0, down: 0 })
    }
    pub fn current(&self) -> usize { self.current }
    /// Failed operations break a run of consecutive observations.
    pub(crate) fn reset_evidence(&mut self) { self.up=0; self.down=0; }
    /// Observations are descriptive, not proof of CPU saturation.
    pub fn observe(&mut self, o: Observation) -> usize {
        if o.resource_pressure {
            self.current = self.current.saturating_sub(1).max(self.min);
            self.up = 0; self.down = 0;
        } else if o.queued >= self.current && o.decode_us > o.io_us.saturating_mul(2) {
            self.up = self.up.saturating_add(1); self.down = 0;
            if self.up >= 3 { self.current = (self.current + 1).min(self.max); self.up = 0; }
        } else if o.queued == 0 || o.io_us > o.decode_us.saturating_mul(2) {
            self.down = self.down.saturating_add(1); self.up = 0;
            if self.down >= 3 { self.current = self.current.saturating_sub(1).max(self.min); self.down = 0; }
        } else { self.up = 0; self.down = 0; }
        self.current
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn busy() -> Observation { Observation { queued: 8, decode_us: 90, io_us: 10, resource_pressure: false } }
    #[test] fn hysteresis_and_max() {
        let mut a = AdaptiveWorkers::new(1,3,1).unwrap();
        assert_eq!(a.observe(busy()),1); assert_eq!(a.observe(busy()),1); assert_eq!(a.observe(busy()),2);
        for _ in 0..12 { a.observe(busy()); } assert_eq!(a.current(),3);
    }
    #[test] fn failed_measurement_breaks_streak() {
        let mut a=AdaptiveWorkers::new(1,4,1).unwrap();
        a.observe(busy()); a.observe(busy());
        a.reset_evidence();
        assert_eq!(a.observe(busy()),1);
        assert_eq!(a.observe(busy()),1);
        assert_eq!(a.observe(busy()),2);
    }
    #[test] fn pressure_and_min() {
        let mut a = AdaptiveWorkers::new(1,4,3).unwrap();
        let o = Observation { resource_pressure:true, ..busy() };
        assert_eq!(a.observe(o),2); assert_eq!(a.observe(o),1); assert_eq!(a.observe(o),1);
    }
    #[test] fn io_bound_and_invalid() {
        assert!(AdaptiveWorkers::new(0,4,1).is_none());
        let mut a = AdaptiveWorkers::new(1,4,3).unwrap();
        for _ in 0..3 { a.observe(Observation { queued: 0, io_us: 100, decode_us: 10, resource_pressure:false }); }
        assert_eq!(a.current(),2);
    }
}
