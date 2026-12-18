// SPDX-License-Identifier: GPL-3.0-or-later
//! Combined host-only validation of the existing portable components.
//! Synthetic ordinary data only; no native service, loader or deployment.
use crate::{
    application_runtime::ApplicationRuntime,
    budget_ledger::BudgetLedger,
    cache_policy::{FillSource, Mode, Policy, Proposal},
    controller::{Controller, Request},
    decoder::{Codec, Limits},
    disk_cache::{key, DiskCache},
    guard::NativeActivity,
    home_lifecycle::{State, UnavailableService},
    layered_cache::{LayeredCache, Store},
    mounted_file::MountedFile,
    platform_activity::Observation as ActivityObservation,
    runtime_observation::{Observation, Report, RuntimeObserver, Stage, Totals},
    settings::Settings,
    source_catalog::{SourceCatalog, SourceKind},
    sparse_mirror::Location,
    storage::MemorySource,
    title_cache::{Block, Title, TitleCache},
    worker_pool::{Job, PoolConfig, PoolError, WorkerPool},
};
use std::{
    fs, io,
    path::PathBuf,
    sync::{Arc, atomic::{AtomicU64, Ordering}},
};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("monkey-batches-{}-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}
fn settings() -> Settings {
    Settings { max_workers: 2, initial_workers: 2, max_jobs: 8, max_block_bytes: 1024,
        max_batch_bytes: 8192, memory_bytes: 64, memory_entries: 4,
        disk_bytes: 128, write_budget: 16, local_writes_allowed: true }
}
fn raw(bytes: &[u8]) -> Request {
    Request { offset: 0, packed_len: bytes.len(), decoded_len: bytes.len(), codec: Codec::Raw,
        packed_sha256: key(bytes), decoded_sha256: key(bytes) }
}
fn catalog() -> SourceCatalog<'static> {
    let mut sources = SourceCatalog::new(2);
    sources.register("sample".into(), SourceKind::Local, MemorySource(b"abc")).unwrap();
    sources.register("other".into(), SourceKind::External, MemorySource(b"xyz")).unwrap();
    sources
}
fn job(codec: Codec, bytes: &[u8], len: usize) -> Job {
    Job { codec, packed: Arc::new(bytes.to_vec()), decoded_len: len }
}

#[test]
fn batch3_worker_mixed_order_error_recovery_and_shutdown() {
    let cfg = PoolConfig { max_workers: 2, max_jobs: 8, max_input_bytes: 8192,
        max_output_bytes: 8192, decoder: Limits { max_input: 1024, max_output: 1024 } };
    for _ in 0..4 {
        let mut pool = WorkerPool::new(cfg).unwrap();
        let zstd = [0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x03, 0x19, 0, 0, b'a', b'b', b'c'];
        let lz4 = [0x30, b'x', b'y', b'z'];
        for _ in 0..8 {
            let out = pool.execute(vec![job(Codec::Raw, b"123", 3), job(Codec::Zstd, &zstd, 3),
                job(Codec::Lz4Block, &lz4, 3)], 2).unwrap();
            assert_eq!(out.iter().map(|b| b.as_slice()).collect::<Vec<_>>(),
                vec![b"123".as_slice(), b"abc".as_slice(), b"xyz".as_slice()]);
        }
        assert!(matches!(pool.execute(vec![job(Codec::Raw, b"ok", 2),
            job(Codec::Raw, b"bad", 2)], 2), Err(PoolError::Decode(_))));
        assert_eq!(pool.execute(vec![job(Codec::Raw, b"x", 1025)], 1).unwrap_err(), PoolError::Budget);
        assert_eq!(pool.execute(vec![job(Codec::Raw, b"ok", 2)], 1).unwrap()[0].as_slice(), b"ok");
        drop(pool); // closes the channels before joining the real workers
    }
}

#[test]
fn batch4_activity_loss_stale_snapshot_and_independent_veto() {
    let mut c = Controller::new(settings(), catalog(), None).unwrap();
    let mut runtime = ApplicationRuntime::<_, ()>::new(UnavailableService);
    let first = runtime.begin_native_observation(&mut c).unwrap();
    assert!(c.maintenance_blocked());
    runtime.observe_native_activity(&mut c, ActivityObservation {
        subscription: first, sequence: 10, activity: NativeActivity::Idle }).unwrap();
    assert!(!c.maintenance_blocked());
    c.set_maintenance_paused(true);
    runtime.native_observation_lost(&mut c, first).unwrap();
    assert!(c.maintenance_blocked());
    assert!(runtime.observe_native_activity(&mut c, ActivityObservation {
        subscription: first, sequence: 11, activity: NativeActivity::Idle }).is_err());
    let second = runtime.begin_native_observation(&mut c).unwrap();
    runtime.observe_native_activity(&mut c, ActivityObservation {
        subscription: second, sequence: 1, activity: NativeActivity::Idle }).unwrap();
    assert!(c.maintenance_blocked());
    c.set_maintenance_paused(false);
    assert!(!c.maintenance_blocked());
    // These are synthetic inputs to the portable contract, not real native events.
    assert_eq!(runtime.home_status().state, State::Unavailable);
}

fn policy() -> Policy {
    Policy { mode: Mode::Automatic, local_writes_allowed: true, paused: false,
        foreground_active: false, foreground_pressure: false, allow_local_background: true,
        allow_network_idle: true, source_available: true, remaining_write_budget: 128,
        remaining_capacity: 128 }
}
fn proposal() -> Proposal {
    Proposal { source: FillSource::LocalRemovable, bytes: 0, already_ready: false,
        repeated_io_wait: true, manually_approved: false }
}
fn block(revision: u8, volume: u8) -> Block {
    Block { title: Title { index: [revision; 32], blocks: 1 }, ordinal: 0,
        location: Location { volume: [volume; 32], volume_len: 8, offset: 0 } }
}
fn files_with_bytes(root: &std::path::Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in fs::read_dir(root).unwrap() {
        let entry = entry.unwrap();
        let p = entry.path();
        if entry.file_type().unwrap().is_dir() { out.extend(files_with_bytes(&p)); }
        else if p.extension().is_some_and(|ext| ext == "data") {
            out.push((p.clone(), fs::read(&p).unwrap()));
        }
    }
    out.sort_by(|a,b| a.0.cmp(&b.0));
    out
}
#[test]
fn batch5_rebuild_preserves_payloads_budget_learning_and_sources() {
    let f = Fixture::new();
    let source = f.0.join("original.fixture");
    fs::write(&source, b"abc").unwrap();
    let s = settings();
    let disk = DiskCache::open(&f.0.join("cache"), s.disk_bytes, s.max_block_bytes, s.write_budget).unwrap();
    let ledger = BudgetLedger::create(&f.0.join("budget"), s.write_budget).unwrap();
    let mut sources = SourceCatalog::new(2);
    sources.register("sample".into(), SourceKind::Local, MountedFile::open(&source).unwrap()).unwrap();
    sources.register("other".into(), SourceKind::External, MemorySource(b"xyz")).unwrap();
    let mut c = Controller::new(s, sources, Some((LayeredCache::new(disk, 32, s.memory_entries), ledger))).unwrap();
    let title_root = f.0.join("titles");
    c.attach_title_cache(TitleCache::open(&title_root).unwrap()).unwrap();
    let a = block(1, 2);
    let b = block(3, 4);
    for (block, bytes) in [(a, b"abc".as_slice()), (b, b"xyz".as_slice())] {
        assert_eq!(c.store_title_block(block, key(bytes), Arc::new(bytes.to_vec()), policy(), proposal()).unwrap(), Store::Written);
    }
    c.enable_ram_tiers(16, 16).unwrap();
    c.enable_learning(8, 100).unwrap();
    c.read_batch("sample", &[raw(b"abc")], false).unwrap();
    c.read_batch("sample", &[raw(b"abc")], false).unwrap();
    assert_eq!(c.stats().source_reads, 1);
    assert_eq!(c.stats().source_digest_checks, 1);
    assert_eq!(c.stats().decoded_ram_hits, 1);
    let learning = c.learning_report().unwrap();
    let budget = c.remaining_write_budget();
    let generation = c.source_generation();
    let before = files_with_bytes(&title_root);
    assert_eq!(before.len(), 2);
    assert_eq!(c.title_cache_usage(), Some((6, 2)));
    c.set_workload(true, false);
    assert!(c.invalidate_all_title_caches().is_err());
    assert_eq!(c.title_cache_usage(), Some((6, 2)));
    c.set_workload(false, false);
    c.invalidate_title_cache(a.title).unwrap();
    assert_eq!(c.title_cached_blocks(a.title), Some(0));
    assert_eq!(c.title_cached_blocks(b.title), Some(1));
    c.invalidate_all_title_caches().unwrap();
    assert_eq!(c.title_cache_usage(), Some((6, 0)));
    assert_eq!(c.ram_usage(), (0, 0));
    assert_eq!(c.remaining_write_budget(), budget);
    assert_eq!(c.learning_report().unwrap(), learning);
    assert_eq!(c.source_generation(), generation);
    assert_eq!(files_with_bytes(&title_root), before);
    assert_eq!(fs::read(&source).unwrap(), b"abc");
    assert_eq!(c.read_batch("other", &[raw(b"xyz")], false).unwrap()[0].as_slice(), b"xyz");
    drop(c);
    let mut reopened = TitleCache::open(&title_root).unwrap();
    assert_eq!((reopened.charged(), reopened.present()), (6, 0));
    assert!(reopened.read(a, key(b"abc"), 3).unwrap().is_none());
    assert!(reopened.read(b, key(b"xyz"), 3).unwrap().is_none());
}

// Deliberately test-only observer. The real optional C collector is exercised
// independently by tools/test_diagnostics_module.py in the standard host gate.
#[derive(Default)]
struct TestObserver { report: Option<Report> }
impl RuntimeObserver for TestObserver {
    fn record(&mut self, e: Observation) {
        let report = self.report.get_or_insert_with(|| Report { revision: e.revision,
            generation: e.generation, ..Report::default() });
        if report.revision != e.revision || report.generation != e.generation { return; }
        let slot = &mut report.stages[e.stage as usize];
        slot.samples += 1;
        slot.bytes += e.bytes;
        slot.elapsed_us += e.elapsed_us;
    }
    fn reports(&self) -> Vec<Report> { self.report.into_iter().collect() }
    fn allocated_bytes(&self) -> usize { std::mem::size_of::<Self>() }
    fn reset(&mut self) { self.report = None; }
}
#[test]
fn batch6_diagnostics_opt_in_reset_and_unload() {
    let mut c = Controller::new(settings(), catalog(), None).unwrap();
    let title = block(1, 2).title;
    assert!(c.runtime_observer().is_none());
    c.record_runtime_observation(title, 0, Stage::LocalRead, 3, 9);
    c.set_runtime_observer(Some(Box::<TestObserver>::default()));
    c.set_observation_generation(8);
    c.record_runtime_observation(title, 0, Stage::LocalRead, 3, 9);
    let reports = c.runtime_observer().unwrap().reports();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].generation, 8);
    assert_eq!(reports[0].revision, title.index);
    assert_eq!(reports[0].stages[Stage::LocalRead as usize], Totals { samples: 1, bytes: 3, elapsed_us: 9 });
    c.reset_runtime_observer();
    assert!(c.runtime_observer().unwrap().reports().is_empty());
    drop(c.take_runtime_observer());
    assert!(c.runtime_observer().is_none());
    assert_eq!(c.read_batch("sample", &[raw(b"abc")], false).unwrap()[0].as_slice(), b"abc");
}

#[test]
fn batch7_checkpoint_failure_preserves_preview_and_success_persists_learning() {
    let f = Fixture::new();
    let profile = f.0.join("profile");
    let mut c = Controller::new(settings(), catalog(), None).unwrap();
    c.enable_learning(8, 100).unwrap();
    c.read_batch("sample", &[raw(b"abc")], false).unwrap();
    let expected = c.learning_report().unwrap();
    let mut runtime = ApplicationRuntime::new(UnavailableService);
    runtime.publish_preview("ordinary fixture").unwrap();
    let before = runtime.status();
    assert!(runtime.release_preview_after(|| Err(io::Error::other("synthetic checkpoint failure"))).is_err());
    assert_eq!(runtime.status(), before);
    assert_eq!(runtime.preview(), Some(&"ordinary fixture"));
    runtime.release_preview_after(|| c.save_learning_state(&profile)).unwrap();
    assert!(!runtime.has_preview());
    assert_eq!(runtime.status().preview_generation, before.preview_generation + 1);
    assert_eq!(runtime.home_status().state, State::Unavailable);
    let after = runtime.status();
    runtime.release_preview().unwrap();
    assert_eq!(runtime.status(), after);
    let mut reopened = Controller::new(settings(), catalog(), None).unwrap();
    reopened.open_learning_profile(&profile, 8, 100).unwrap();
    assert_eq!(reopened.learning_report().unwrap(), expected);
}
