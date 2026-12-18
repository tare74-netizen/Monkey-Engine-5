// SPDX-License-Identifier: GPL-3.0-or-later
//! Optional observation boundary owned by the system, not the decoder.
//! No collector, dynamic loader, allocation or I/O is required by this API.
use crate::title_cache::Title;

pub const STAGES:usize=9;
pub const MAX_REPORTS:usize=8;
pub const MAX_SLOW_BLOCKS:usize=16;
pub const NO_BLOCK:u32=u32::MAX;
pub const SLOW_US:u64=25_000;
#[repr(u32)]
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum Stage{
    LocalRead=0,LanRead=1,PackedRam=2,DecodedRam=3,DiskCache=4,
    PromotedRam=5,BatchProcessing=6,PreviewDelivery=7,FailedBatch=8,
}
/// Zero time means not measured (or below clock resolution). Source waits
/// include verification and are not raw hardware throughput measurements.
#[repr(C)]
#[derive(Clone,Copy,Debug)]
pub struct Observation{
    pub revision:[u8;32],
    pub generation:u64,
    pub ordinal:u32,
    pub stage:Stage,
    pub bytes:u64,
    pub elapsed_us:u64,
}
impl Observation{
    pub fn new(title:Title,generation:u64,ordinal:u32,stage:Stage,bytes:u64,elapsed_us:u64)->Self{
        Self{revision:title.index,generation,ordinal,stage,bytes,elapsed_us}
    }
}
#[repr(C)]
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub struct Totals{pub samples:u64,pub bytes:u64,pub elapsed_us:u64}
#[repr(C)]
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub struct SlowBlock{
    pub ordinal:u32,
    pub reserved:u32,
    pub local:Totals,
    pub lan:Totals,
}
#[repr(C)]
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub struct Report{
    pub revision:[u8;32],
    pub generation:u64,
    pub stages:[Totals;STAGES],
    pub slow:[SlowBlock;MAX_SLOW_BLOCKS],
    pub dropped_slow:u64,
}
/// Only one owner invokes the observer, including all status/reset operations.
pub trait RuntimeObserver:Send{
    fn record(&mut self,event:Observation);
    fn reports(&self)->Vec<Report>;
    fn allocated_bytes(&self)->usize;
    fn reset(&mut self);
}
