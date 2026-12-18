// SPDX-License-Identifier: GPL-3.0-or-later
//! Generic aggregate timing counters. No I/O or background work.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sample {
    pub io_wait_us: u64,
    pub decode_us: u64,
    pub queue_us: u64,
    pub bytes: u64,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    pub samples: u64,
    pub io_wait_us: u64,
    pub decode_us: u64,
    pub queue_us: u64,
    pub bytes: u64,
    pub max_io_wait_us: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dominant { Insufficient, Io, Decode, Queue, Balanced }
impl Counters {
    pub fn record(&mut self, s: Sample) {
        self.samples = self.samples.saturating_add(1);
        self.io_wait_us = self.io_wait_us.saturating_add(s.io_wait_us);
        self.decode_us = self.decode_us.saturating_add(s.decode_us);
        self.queue_us = self.queue_us.saturating_add(s.queue_us);
        self.bytes = self.bytes.saturating_add(s.bytes);
        self.max_io_wait_us = self.max_io_wait_us.max(s.io_wait_us);
    }
    /// Descriptive aggregate only, not a causal diagnosis.
    pub fn dominant(&self, minimum_samples: u64) -> Dominant {
        if self.samples == 0 || self.samples < minimum_samples { return Dominant::Insufficient; }
        let (i,d,q) = (self.io_wait_us,self.decode_us,self.queue_us);
        if i==0 && d==0 && q==0 { return Dominant::Insufficient; }
        if i > d.saturating_add(q) { Dominant::Io }
        else if d > i.saturating_add(q) { Dominant::Decode }
        else if q > i.saturating_add(d) { Dominant::Queue }
        else { Dominant::Balanced }
    }
    pub fn drain(&mut self) -> Self { std::mem::take(self) }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn minimum_samples() { assert_eq!(Counters::default().dominant(1), Dominant::Insufficient); }
    #[test] fn classify_and_drain() {
        let mut c = Counters::default();
        for _ in 0..4 { c.record(Sample { io_wait_us: 100, decode_us: 10, queue_us: 20, bytes: 8 }); }
        assert_eq!(c.dominant(4), Dominant::Io);
        assert_eq!(c.drain().bytes, 32);
        assert_eq!(c.samples, 0);
    }
    #[test] fn decode_and_queue() {
        let mut c = Counters::default();
        c.record(Sample { decode_us: 100, ..Sample::default() });
        assert_eq!(c.dominant(1), Dominant::Decode);
        c.drain(); c.record(Sample { queue_us: 100, ..Sample::default() });
        assert_eq!(c.dominant(1), Dominant::Queue);
    }
    #[test] fn unmeasurable_timing_is_not_balanced() {
        let mut c = Counters::default();
        for _ in 0..4 { c.record(Sample { bytes: 8, ..Sample::default() }); }
        assert_eq!(c.dominant(4), Dominant::Insufficient);
    }
    #[test] fn balanced() {
        let mut c = Counters::default();
        c.record(Sample { io_wait_us: 5, decode_us: 5, queue_us: 5, bytes: 1 });
        assert_eq!(c.dominant(1), Dominant::Balanced);
    }
    #[test] fn saturation() {
        let mut c = Counters::default();
        for _ in 0..2 { c.record(Sample { bytes: u64::MAX, ..Sample::default() }); }
        assert_eq!(c.bytes, u64::MAX);
    }
}
