// SPDX-License-Identifier: GPL-3.0-or-later
//! Portable verified batch pipeline for ordinary, independently encoded data.
//! The caller supplies trusted block descriptors for a single immutable source.
//! No platform integration, archive parser, network or persistent writes.
use crate::{decoder::{Codec, Decoder, DecodeError, Limits}, diagnostics::{Counters, Sample},
    memory_cache::MemoryCache, parallel::{process_ordered, BatchLimits, BatchError},
    storage::{ReadSource, read_bounded}};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, io, time::Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Block {
    pub offset: u64,
    pub packed_len: usize,
    pub decoded_len: usize,
    pub codec: Codec,
    pub decoded_sha256: [u8; 32],
}
#[derive(Debug, Clone, Copy)]
pub struct Config {
    pub batch: BatchLimits,
    pub decoder: Limits,
    pub max_batch_input: usize,
    pub max_batch_output: usize,
    pub cache_bytes: usize,
    pub cache_entries: usize,
}
#[derive(Debug)]
pub enum Error {
    Budget, Io(io::Error), Decode(DecodeError), Integrity, Parallel(BatchError),
}
impl std::fmt::Display for Error{
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{
        match self{
            Self::Budget=>f.write_str("pipeline budget exceeded"),
            Self::Io(e)=>write!(f,"pipeline input or output failed: {e}"),
            Self::Decode(e)=>write!(f,"pipeline decoding failed: {e}"),
            Self::Integrity=>f.write_str("pipeline output verification failed"),
            Self::Parallel(e)=>write!(f,"pipeline worker failed: {e}"),
        }
    }
}
impl std::error::Error for Error{
    fn source(&self)->Option<&(dyn std::error::Error+'static)>{
        match self{
            Self::Io(e)=>Some(e),
            Self::Decode(e)=>Some(e),
            Self::Parallel(e)=>Some(e),
            _=>None,
        }
    }
}
#[derive(Debug, Default, Clone, Copy)]
pub struct Stats {
    /// Completed physical reads, including reads in later-rejected batches.
    pub source_reads: u64,
    pub source_bytes: u64,
    pub cache_hits: u64,
    pub duplicate_requests: u64,
    /// Newly decoded blocks in fully successful batches only.
    pub decoded_blocks: u64,
    pub timings: Counters,
}
pub struct Engine<S> {
    source: S,
    config: Config,
    cache: MemoryCache<Block>,
    stats: Stats,
}
fn micros(t: Instant) -> u64 { t.elapsed().as_micros().min(u64::MAX as u128) as u64 }
pub(crate) fn verified(block: &Block, bytes: &[u8]) -> bool {
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    bytes.len() == block.decoded_len && digest == block.decoded_sha256
}
impl<S: ReadSource> Engine<S> {
    pub fn new(source: S, config: Config) -> Self {
        Self { source, config, cache: MemoryCache::new(config.cache_bytes, config.cache_entries),
            stats: Stats::default() }
    }
    pub fn stats(&self) -> Stats { self.stats }
    pub fn clear_cache(&mut self) { self.cache.clear(); }
    pub fn cache_bytes(&self) -> usize { self.cache.used_bytes() }
    /// Synchronous, ordered batch. Reads are serial; independent decoding is parallel.
    /// Input/output budgets bound requested payload bytes, not total process RSS.
    /// Output ownership and cache insertion can require extra output-sized copies.
    /// Cache publication occurs only after the entire batch has verified.
    pub fn read_batch(&mut self, blocks: &[Block]) -> Result<Vec<Vec<u8>>, Error> {
        let c = self.config;
        if blocks.len() > c.batch.max_items.get() { return Err(Error::Budget); }
        let (mut input, mut output) = (0usize, 0usize);
        for b in blocks {
            if b.packed_len > c.decoder.max_input || b.decoded_len > c.decoder.max_output
                || b.offset.checked_add(u64::try_from(b.packed_len).map_err(|_| Error::Budget)?)
                    .filter(|end| *end <= self.source.len()).is_none() {
                return Err(Error::Budget);
            }
            input = input.checked_add(b.packed_len).ok_or(Error::Budget)?;
            output = output.checked_add(b.decoded_len).ok_or(Error::Budget)?;
            if input > c.max_batch_input || output > c.max_batch_output { return Err(Error::Budget); }
        }
        let mut positions = HashMap::<Block, usize>::new();
        let mut unique = Vec::<Block>::new();
        let mut order = Vec::with_capacity(blocks.len());
        for b in blocks {
            if let Some(&i) = positions.get(b) {
                self.stats.duplicate_requests = self.stats.duplicate_requests.saturating_add(1);
                order.push(i);
            } else {
                let i = unique.len();
                unique.push(*b); positions.insert(*b, i); order.push(i);
            }
        }
        let mut ready: Vec<Option<Vec<u8>>> = (0..unique.len()).map(|_| None).collect();
        let mut jobs = Vec::new();
        for (i, b) in unique.iter().enumerate() {
            if let Some(hit) = self.cache.get(b) {
                self.stats.cache_hits = self.stats.cache_hits.saturating_add(1);
                ready[i] = Some(hit.to_vec());
                continue;
            }
            let t = Instant::now();
            let bytes = read_bounded(&mut self.source, b.offset, b.packed_len, c.decoder.max_input)
                .map_err(Error::Io)?;
            self.stats.source_reads = self.stats.source_reads.saturating_add(1);
            self.stats.source_bytes = self.stats.source_bytes.saturating_add(bytes.len() as u64);
            jobs.push((i, *b, bytes, micros(t)));
        }
        let results = process_ordered(&jobs, c.batch, || Decoder::new(c.decoder), |decoder, job| {
            let (i, b, packed, io_us) = job;
            let decoder = decoder.as_mut().map_err(|e| Error::Decode(*e))?;
            let start = Instant::now();
            let out=decoder.decode_owned(b.codec,packed,b.decoded_len).map_err(Error::Decode)?;
            let decode_us = micros(start);
            Ok((*i, out, Sample { io_wait_us: *io_us, decode_us, queue_us: 0, bytes: b.decoded_len as u64 }))
        }).map_err(Error::Parallel)?;
        let verified_results = results.into_iter().collect::<Result<Vec<_>, Error>>()?;
        // Explicit system audit: no worker calculates a digest. Validate the
        // entire batch before publishing any result or cache association.
        if verified_results.iter().any(|(i,bytes,_)|!verified(&unique[*i],bytes)){
            return Err(Error::Integrity);
        }
        let mut published = Vec::new();
        for (i, bytes, sample) in verified_results {
            self.stats.decoded_blocks = self.stats.decoded_blocks.saturating_add(1);
            self.stats.timings.record(sample);
            ready[i] = Some(bytes);
            published.push(i);
        }
        for i in published {
            if let Some(bytes) = &ready[i] { self.cache.insert(unique[i], bytes.clone()); }
        }
        order.into_iter().map(|i| ready[i].as_ref().cloned().ok_or(Error::Integrity)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::MemorySource;
    use std::num::NonZeroUsize;
    fn config() -> Config {
        Config {
            batch: BatchLimits { workers: NonZeroUsize::new(4).unwrap(), max_items: NonZeroUsize::new(16).unwrap() },
            decoder: Limits { max_input: 8192, max_output: 8192 },
            max_batch_input: 32768, max_batch_output: 32768, cache_bytes: 32768, cache_entries: 16,
        }
    }
    fn block(offset: u64, encoded: &[u8], original: &[u8], codec: Codec) -> Block {
        Block { offset, packed_len: encoded.len(), decoded_len: original.len(), codec,
            decoded_sha256: Sha256::digest(original).into() }
    }
    #[test] fn mixed_codecs_and_order() {
        let a = vec![17; 4096]; let b = vec![42; 2048]; let raw = b"raw";
        let z = zstd::bulk::compress(&a, 22).unwrap(); let l = lz4_flex::block::compress(&b);
        let x = block(0, &z, &a, Codec::Zstd);
        let y = block(z.len() as u64, &l, &b, Codec::Lz4Block);
        let r = block((z.len()+l.len()) as u64, raw, raw, Codec::Raw);
        let data = [z.as_slice(), l.as_slice(), raw.as_slice()].concat();
        let mut e = Engine::new(MemorySource(&data), config());
        assert_eq!(e.read_batch(&[y,x,r]).unwrap(), vec![b,a,raw.to_vec()]);
        assert_eq!(e.stats().decoded_blocks, 3);
    }
    #[test] fn standard_lz4_frame_and_cached_read() {
        use std::io::Write;
        let original = vec![37; 2048];
        let mut encoder = lz4_flex::frame::FrameEncoder::new(Vec::new());
        encoder.write_all(&original).unwrap();
        let packed = encoder.finish().unwrap();
        let descriptor = block(0, &packed, &original, Codec::Lz4Frame);
        let mut e = Engine::new(MemorySource(&packed), config());
        assert_eq!(e.read_batch(&[descriptor]).unwrap(), vec![original.clone()]);
        assert_eq!(e.read_batch(&[descriptor]).unwrap(), vec![original]);
        assert_eq!(e.stats().source_reads, 1);
        assert_eq!(e.stats().cache_hits, 1);
    }
    #[test] fn underlying_error_causes_are_preserved(){
        use std::error::Error as _;
        let input=Error::Io(io::Error::new(io::ErrorKind::UnexpectedEof,"short file"));
        assert!(input.source().unwrap().downcast_ref::<io::Error>().is_some());
        let decode=Error::Decode(DecodeError::InvalidData);
        assert!(decode.source().unwrap().downcast_ref::<DecodeError>().is_some());
        let parallel=Error::Parallel(BatchError::WorkerSpawn);
        assert!(parallel.source().unwrap().downcast_ref::<BatchError>().is_some());
        assert!(Error::Integrity.source().is_none());
    }
    #[test] fn cache_and_duplicate_requests() {
        let data = b"abcd";
        let x = block(0, data, data, Codec::Raw);
        let mut e = Engine::new(MemorySource(data), config());
        assert_eq!(e.read_batch(&[x,x]).unwrap(), vec![data.to_vec();2]);
        assert_eq!(e.stats().source_reads, 1);
        assert_eq!(e.stats().duplicate_requests, 1);
        e.read_batch(&[x]).unwrap();
        assert_eq!(e.stats().cache_hits, 1);
        assert_eq!(e.stats().source_reads, 1);
        e.clear_cache(); e.read_batch(&[x]).unwrap();
        assert_eq!(e.stats().source_reads, 2);
    }
    #[test] fn corrupt_batch_does_not_publish() {
        let data = b"abcd";
        let good = block(0, &data[..2], &data[..2], Codec::Raw);
        let bad = block(2, &data[2..], b"xx", Codec::Raw);
        let mut e = Engine::new(MemorySource(data), config());
        assert!(matches!(e.read_batch(&[good,bad]), Err(Error::Integrity)));
        assert_eq!(e.cache_bytes(), 0);
        assert_eq!(e.stats().decoded_blocks, 0);
        assert_eq!(e.stats().timings.samples, 0);
        assert_eq!(e.stats().source_reads, 2);
        e.read_batch(&[good]).unwrap();
        assert_eq!(e.stats().source_reads, 3);
    }
    #[test] fn rejects_budget_before_io() {
        let data = b"abcd"; let x = block(0,data,data,Codec::Raw);
        let mut c = config(); c.max_batch_output = 7;
        let mut e = Engine::new(MemorySource(data), c);
        assert!(matches!(e.read_batch(&[x,x]), Err(Error::Budget)));
        assert_eq!(e.stats().source_reads, 0);
    }
    #[test] fn no_cache_mode() {
        let data = b"abcd"; let x = block(0,data,data,Codec::Raw);
        let mut c = config(); c.cache_bytes = 0;
        let mut e = Engine::new(MemorySource(data), c);
        e.read_batch(&[x]).unwrap(); e.read_batch(&[x]).unwrap();
        assert_eq!(e.stats().source_reads, 2);
        assert_eq!(e.cache_bytes(), 0);
    }
    #[test] fn invalid_range_and_empty_batch() {
        let data = b"abcd"; let x = block(u64::MAX,data,data,Codec::Raw);
        let mut e = Engine::new(MemorySource(data), config());
        assert!(matches!(e.read_batch(&[x]), Err(Error::Budget)));
        assert!(e.read_batch(&[]).unwrap().is_empty());
    }
    #[test] fn malformed_frame_rejected() {
        let data = b"not zstd"; let x = block(0,data,b"abcd",Codec::Zstd);
        let mut e = Engine::new(MemorySource(data), config());
        assert!(matches!(e.read_batch(&[x]), Err(Error::Decode(_))));
        assert_eq!(e.cache_bytes(),0);
    }
}
