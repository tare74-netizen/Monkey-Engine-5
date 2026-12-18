#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Link-only PS5 SDK experiment. No installation, signing or deployment.
# Host management preflight: bash tools/probe-platform-link.sh --host --check-management
# Host control: bash tools/probe-platform-link.sh --host
# Target: bash tools/probe-platform-link.sh [--sdk-std-probe] [--abi11] [--probe-panic-abort] [--rust-native-libs] [--runtime-smoke] [--system-smoke] [--ps5-observe] [--application-io] [-- linker flags...]
# Optional runtime smoke extends codec coverage; target still link-only.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
mode=target
use_native=0
probe_abort=0
sdk_std=0
abi11=0
runtime_smoke=0
system_smoke=0
ps5_observe=0
application_io=0
management_app=0
check_management=0
client_link=0
while (( $# )); do
    case "$1" in
        --host) mode=host; shift ;;
        --sdk-std-probe) sdk_std=1; probe_abort=1; shift ;;
        --abi11) abi11=1; shift ;;
        --runtime-smoke) runtime_smoke=1; shift ;;
        --system-smoke) system_smoke=1; runtime_smoke=1; shift ;;
        --ps5-observe) ps5_observe=1; system_smoke=1; runtime_smoke=1; shift ;;
        --application-io) application_io=1; system_smoke=1; runtime_smoke=1; shift ;;
        --management-app) management_app=1; shift ;;
        --check-management) check_management=1; shift ;;
        --vfs-client-link) client_link=1; shift ;;
        --probe-panic-abort) probe_abort=1; shift ;;
        --rust-native-libs) use_native=1; shift ;;
        --) shift; break ;;
        *) printf 'Unknown option: %s\n' "$1" >&2; exit 2 ;;
    esac
done
extra=("$@")
if (( check_management )); then
    if [[ "$mode" != host ]] || (( sdk_std || abi11 || management_app || ps5_observe || application_io || ${#extra[@]} )); then
        echo 'Use --host --check-management alone.' >&2
        exit 2
    fi
    management_app=1
    system_smoke=1
    runtime_smoke=1
    ps5_observe=1
    application_io=1
    client_link=1
elif (( client_link && ! management_app )); then
    echo '--vfs-client-link requires --management-app' >&2
    exit 2
fi
if (( management_app && ! check_management )) && { [[ "$mode" != target ]] || (( ! sdk_std || ! abi11 || ! ps5_observe || ! application_io )); }; then
    echo "--management-app requires target SDK ABI11, native observation and application I/O." >&2
    exit 2
fi
product_version="$(<VERSION)"
if [[ ! "$product_version" =~ ^5\.[0-9]+\.[0-9]+\.[0-9]+(-[A-Za-z0-9.-]+)?$ ]]; then
    echo 'Invalid Monkey Mount 5 product version.' >&2; exit 2
fi
cargo_version="$(sed -n 's/^version = "\([^"]*\)"$/\1/p' Cargo.toml)"
artifact=monkey-platform-probe.elf
if (( management_app )); then artifact="monkey-mount-$product_version.elf"; fi
if (( abi11 && ! sdk_std )); then
    echo "--abi11 requires --sdk-std-probe" >&2
    exit 2
fi
if (( ps5_observe && ! check_management )) && { [[ "$mode" != target ]] || (( ! sdk_std )); }; then
    echo "--ps5-observe requires --sdk-std-probe in target mode." >&2
    exit 2
fi
if (( sdk_std )) && { [[ "$mode" != target ]] || (( use_native )); }; then
    echo "--sdk-std-probe requires target mode without --rust-native-libs." >&2
    exit 2
fi
link_flags=()
target=x86_64-unknown-freebsd
cargo_target=()
if [[ "$mode" == target ]]; then
    cc="${CC_x86_64_unknown_freebsd:-}"
    ar="${AR_x86_64_unknown_freebsd:-}"
    for tool in "$cc" "$ar"; do
        if [[ "$tool" != /* || ! -f "$tool" || ! -x "$tool" ]]; then
            printf '%s\n' 'Set explicit absolute target CC and AR as for check-platform-core.sh.' >&2
            exit 2
        fi
    done
    cargo_target=(--target "$target")
    # Discard genuinely unreachable code rather than importing unrelated
    # FreeBSD services or suppressing missing-symbol diagnostics.
    link_flags=(-Wl,--gc-sections -Wl,--error-limit=0)
else
    cc="${HOST_CC:-cc}"
    use_native=1
fi
command -v "$cc" >/dev/null
command -v readelf >/dev/null
command -v python3 >/dev/null
mkdir -p target/platform-link-probe
work="$(mktemp -d "$PWD/target/platform-link-probe/$mode.XXXXXXXX")"
printf 'Product version: %s\n' "$product_version"
printf 'Probe artifacts: %s\n' "$work"
export CARGO_TARGET_DIR="$work/cargo"
export MONKEY_DIAGNOSTIC_ABI=host
if (( abi11 )); then
    source_sysroot="$(rustc --print sysroot)"
    # rustc derives its sysroot from its real executable path. Isolate that
    # binary and the editable rust-src tree, sharing only unmodified libraries.
    private="$work/toolchain"
    test -f "$source_sysroot/lib/rustlib/src/rust/library/std/src/sys/fs/unix.rs" ||
        { echo 'Missing rust-src. Run rustup component add rust-src' >&2; exit 2; }
    mkdir -p "$private/bin" "$private/lib/rustlib"
    # Bypass rustup's cargo proxy: it can put the original rustc_driver
    # ahead of this copy when Cargo starts rustc for build-std.
    cp -L --reflink=auto "$source_sysroot/bin/rustc" "$source_sysroot/bin/cargo" "$private/bin/"
    for item in "$source_sysroot"/lib/* "$source_sysroot"/lib/rustlib/*; do
        relative=${item#"$source_sysroot"/}
        case "$relative" in
            lib/rustlib|lib/rustlib/src) continue ;;
            lib/librustc_driver*.so) cp -L --reflink=auto "$item" "$private/lib/"; continue ;;
        esac
        ln -s "$item" "$private/$relative"
    done
    cp -a --reflink=auto "$source_sysroot/lib/rustlib/src" "$private/lib/rustlib/src"
    printf 'Private ABI11 compiler and Rust sources ready (documentation omitted).\n'
    export PATH="$work/toolchain/bin:$PATH"
    export RUSTC="$work/toolchain/bin/rustc"
    export LD_LIBRARY_PATH="$private/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    [[ "$(rustc --print sysroot)" == "$work/toolchain" ]]
    python3 tools/prepare-ps5-abi11.py "$work/toolchain"
    unset RUSTFLAGS CARGO_ENCODED_RUSTFLAGS
    # Check the compiler as invoked by Cargo, before enabling build-std.
    check_dir="$work/sysroot-check"
    mkdir -p "$check_dir/src"
    printf '[workspace]\n[package]\nname="abi11-check"\nversion="0.0.0"\nedition="2021"\n' > "$check_dir/Cargo.toml"
    touch "$check_dir/src/lib.rs"
    cargo_root=$(RUSTC_BOOTSTRAP=1 cargo -Z unstable-options rustc --offline \
        --manifest-path "$check_dir/Cargo.toml" --print sysroot)
    if [[ "$cargo_root" != "$private" ]]; then
        printf 'ABI11 sysroot mismatch: Cargo selected %s, expected %s\n' "$cargo_root" "$private" >&2
        exit 1
    fi
    printf 'Cargo ABI11 private sysroot: PASS\n'
    export CARGO_TARGET_X86_64_UNKNOWN_FREEBSD_RUSTFLAGS='--cfg=libc_unstable_freebsd_version="11"'
    export MONKEY_DIAGNOSTIC_ABI=freebsd11
elif [[ "$mode" == target ]]; then
    export MONKEY_DIAGNOSTIC_ABI=freebsd-default
fi
printf "Diagnostic ABI profile: %s\n" "$MONKEY_DIAGNOSTIC_ABI"
if (( sdk_std )); then
    sdk="${PS5_PAYLOAD_SDK:?Set PS5_PAYLOAD_SDK}"
    test -s "$sdk/target/lib/libunwind.a"
    test -d "$(rustc --print sysroot)/lib/rustlib/src/rust/library/std"
    export RUSTC_BOOTSTRAP=1
    export CARGO_UNSTABLE_BUILD_STD=std,panic_abort
    export CARGO_UNSTABLE_BUILD_STD_FEATURES=""
    spec="$work/$target.json"
    rustc -Z unstable-options --print target-spec-json --target "$target" > "$spec"
    python3 - "$spec" <<'PY'
import json
import pathlib
import sys
p = pathlib.Path(sys.argv[1])
t = json.loads(p.read_text())
t["has-thread-local"] = False
if "has-elf-tls" in t:
    t["has-elf-tls"] = False
t["panic-strategy"] = "abort"
t["default-uwtable"] = True
p.write_text(json.dumps(t, indent=2) + "\n")
PY
    rustc -Z unstable-options --target "$spec" --print cfg > "$work/cfg.txt"
    if grep -qx target_thread_local "$work/cfg.txt"; then
        echo 'Native TLS remains enabled; refusing experimental link.' >&2
        exit 1
    fi
    cargo_target=(-Z json-target-spec --target "$spec")
    extra+=(-lunwind)
    rustc -Vv | tee "$work/rust-version.txt"
    cargo -V | tee "$work/cargo-version.txt"
    echo 'Experimental SDK std profile: native TLS off, panic abort, no default std features'
fi
printf '\n=== Build actual portable core (%s) ===\n' "$mode"
if (( ! check_management )); then git rev-parse --short HEAD; fi
"$cc" --version
# Keep Cargo in charge of Rust dependency metadata, including custom build-dir
# configurations. A bare rustc invocation cannot reconstruct Cargo's graph.
cat > "$work/Cargo.toml" <<TOML
[package]
name = "monkey-platform-probe"
version = "$cargo_version"
edition = "2021"
publish = false

[workspace]

[lib]
path = "probe.rs"
crate-type = ["staticlib"]

[dependencies]
monkey-engine-core = { package = "monkey-mount-5", path = "../../.." }
zstd = "0.13"
lz4_flex = "0.12"
sha2 = "0.10"
serde_json = "=1.0.154"

[features]
runtime-smoke = []
system-smoke = ["runtime-smoke"]
ps5-observe = ["system-smoke"]
application-io = ["system-smoke"]
management-app = ["ps5-observe", "application-io"]
TOML
if (( probe_abort )); then
    printf '\n[profile.release]\npanic = "abort"\n' >> "$work/Cargo.toml"
fi
printf 'Probe panic-abort profile: %s\n' "$probe_abort"
printf 'Probe runtime-smoke feature: %s\n' "$runtime_smoke"
cargo_features=()
if (( ps5_observe )); then
    cargo_features=(--features ps5-observe)
    # Stage the whole Rust module tree and embedded web assets. Keeping a
    # hand-written list here previously broke nested modules on target builds.
    mkdir -p "$work/owner"
    cp -R platform/ps5/. "$work/owner/"
elif (( system_smoke )); then
    cargo_features=(--features system-smoke)
elif (( runtime_smoke )); then
    cargo_features=(--features runtime-smoke)
fi
if (( application_io )); then
    cargo_features+=(--features application-io)
    cp platform/application_ffi.rs "$work/application_ffi.rs"
    cp tools/application-delivery-probe.rs "$work/application_delivery_probe.rs"
    cp tools/extended-probe.rs "$work/extended_probe.rs"
    cp examples/real_data_controller_bench.rs "$work/real_data_controller_bench.rs"
    mkdir -p "$work/real_data_controller_bench_support"
    cp examples/real_data_controller_bench_support/mod.rs "$work/real_data_controller_bench_support/mod.rs"
fi
if (( management_app )); then
    cargo_features+=(--features management-app)
fi
if (( client_link )); then
    cp native/client.rs "$work/client.rs"
    cat >> "$work/Cargo.toml" <<'TOML'

[[example]]
name = "monkey_vfs_client"
path = "client.rs"
crate-type = ["staticlib"]
TOML
fi
printf 'Probe application-io feature: %s\n' "$application_io"
printf 'Probe system-smoke feature: %s\n' "$system_smoke"
# The probe adds only one local package to the existing pinned dependency graph.
cp Cargo.lock "$work/Cargo.lock"
cat >> "$work/Cargo.lock" <<LOCK

[[package]]
name = "monkey-platform-probe"
version = "$cargo_version"
dependencies = [
 "lz4_flex",
 "monkey-mount-5",
 "serde_json",
 "sha2",
 "zstd",
]
LOCK
cp tools/probe-log.rs "$work/probe_log.rs"
cat > "$work/probe.rs" <<'RUST'
// Test-only C ABI boundary. Production core remains free of unsafe code.
use monkey_engine_core::decoder::{Codec, Decoder, Limits};

fn test_codecs() -> i32 {
    let Ok(mut decoder) = Decoder::new(Limits { max_input: 64, max_output: 64 })
        else { return 1; };
    let mut out = [0u8; 3];
    if decoder.decode_into(Codec::Raw, b"abc", &mut out).is_err() || &out != b"abc" {
        return 2;
    }
    // A standard single-segment ZSTD frame with a three-byte raw last block.
    let zstd = [0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x03, 0x19, 0, 0, b'a', b'b', b'c'];
    out.fill(0);
    if decoder.decode_into(Codec::Zstd, &zstd, &mut out).is_err() || &out != b"abc" {
        return 3;
    }
    // Standard LZ4 block: three terminal literal bytes.
    out.fill(0);
    if decoder.decode_into(Codec::Lz4Block, &[0x30, b'a', b'b', b'c'], &mut out).is_err()
        || &out != b"abc" {
        return 4;
    }
    if decoder.decode_into(Codec::Raw, b"a", &mut out).is_ok() {
        return 5;
    }
    0
}

#[cfg(feature = "runtime-smoke")]
fn test_runtime() -> i32 {
    use monkey_engine_core::worker_pool::{Job, PoolConfig, WorkerPool};
    use std::{cell::Cell, sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}},
              thread, time::Instant};

    std::thread_local! { static LOCAL: Cell<u32> = const { Cell::new(0) }; }
    LOCAL.with(|v| v.set(99));
    let mut buffer = Vec::new();
    if buffer.try_reserve_exact(4096).is_err() { return 10; }
    buffer.resize(4096, 0x5au8);
    if buffer.iter().any(|b| *b != 0x5a) { return 11; }
    drop(buffer);
    let sum = Arc::new(Mutex::new(0u32));
    let count = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    let mut spawn_failed = false;
    for id in 1..=2u32 {
        let sum = Arc::clone(&sum);
        let count = Arc::clone(&count);
        match thread::Builder::new().spawn(move || {
            if LOCAL.with(|v| {let old=v.get();v.set(id);old}) != 0 {return false;}
            let Ok(mut n)=sum.lock() else { return false; };
            *n += id;
            count.fetch_add(1, Ordering::SeqCst);
            LOCAL.with(|v| v.get()==id)
        }) {
            Ok(h) => handles.push(h),
            Err(_) => { spawn_failed=true; break; }
        }
    }
    let mut threads_ok = true;
    for handle in handles {
        threads_ok &= matches!(handle.join(), Ok(true));
    }
    if spawn_failed || !threads_ok { return 12; }
    if !matches!(sum.lock().as_deref(), Ok(&3)) ||
        count.load(Ordering::SeqCst)!=2 || LOCAL.with(|v|v.get())!=99 { return 13; }
    let first=Instant::now();
    if Instant::now().checked_duration_since(first).is_none() { return 14; }
    let Ok(mut pool)=WorkerPool::new(PoolConfig{
        max_workers:2, max_jobs:4, max_input_bytes:128, max_output_bytes:128,
        decoder:Limits{max_input:64,max_output:64},
    }) else {return 15;};
    let raw=|data:&[u8],len|Job{codec:Codec::Raw,packed:Arc::new(data.to_vec()),decoded_len:len};
    let good=||vec![raw(b"abc",3),raw(b"xyz",3)];
    let ordered=|out:Vec<Arc<Vec<u8>>>|out.len()==2&&out[0].as_slice()==b"abc"&&out[1].as_slice()==b"xyz";
    if !pool.execute(good(),2).is_ok_and(ordered) {return 16;}
    if pool.execute(vec![raw(b"abc",2)],1).is_ok() {return 17;}
    if !pool.execute(good(),2).is_ok_and(ordered) {return 18;}
    drop(pool);
    0
}

// Ordinary data and synthetic test observations only. This probe cannot
// supply a native Home service or claim a native event was received.
#[cfg(feature = "system-smoke")]
fn test_system() -> i32 {
    use monkey_engine_core::{
        application_runtime::ApplicationRuntime,
        controller::{Controller,Request},
        disk_cache::key,
        guard::NativeActivity,
        home_lifecycle::{ApplicationId,State,UnavailableService},
        platform_activity::Observation,
        settings::Settings,
        source_catalog::{SourceCatalog,SourceKind},
        storage::MemorySource,
    };
    let settings=Settings{
        max_workers:2,initial_workers:2,max_jobs:4,max_block_bytes:64,
        max_batch_bytes:128,memory_bytes:64,memory_entries:4,
        disk_bytes:0,write_budget:0,local_writes_allowed:false,
    };
    let mut sources=SourceCatalog::new(1);
    if sources.register("probe".into(),SourceKind::Local,MemorySource(b"abc")).is_err(){
        return 20;
    }
    let Ok(mut c)=Controller::new(settings,sources,None) else {return 21;};
    let mut runtime=ApplicationRuntime::new(UnavailableService);
    let Ok(app)=ApplicationId::new("probe.sample") else {return 22;};
    if runtime.home_status().state!=State::Unavailable ||
        runtime.register_installed(&mut c,&app).is_ok(){return 23;}
    let request=Request{offset:0,packed_len:3,decoded_len:3,codec:Codec::Raw,
        packed_sha256:key(b"abc"),decoded_sha256:key(b"abc")};
    let Ok(out)=c.read_batch("probe",&[request],false) else {return 24;};
    if out.len()!=1||out[0].as_slice()!=b"abc"{return 25;}
    drop(out);
    if runtime.publish_preview(1u8).is_err(){return 26;}
    let Ok(change)=runtime.begin_source_change(&c) else{return 27;};
    let Ok(sub)=runtime.begin_native_observation(&mut c) else{return 28;};
    if !c.maintenance_blocked()||runtime.commit_source_change(&c,change,2).is_ok()||
        runtime.preview()!=Some(&1){return 29;}
    c.set_maintenance_paused(true);
    if runtime.observe_native_activity(&mut c,Observation{
        subscription:sub,sequence:1,activity:NativeActivity::Idle
    }).is_err()||!c.maintenance_blocked(){return 30;}
    c.set_maintenance_paused(false);
    let Ok(change)=runtime.begin_source_change(&c) else{return 31;};
    if runtime.commit_source_change(&c,change,3).is_err()||runtime.preview()!=Some(&3){return 32;}
    if runtime.native_observation_lost(&mut c,sub).is_err()||!c.maintenance_blocked(){
        return 33;
    }
    if runtime.observe_native_activity(&mut c,Observation{
        subscription:sub,sequence:2,activity:NativeActivity::Idle
    }).is_ok()||!c.maintenance_blocked(){return 34;}
    if runtime.release_preview().is_err()||runtime.has_preview(){return 35;}
    0
}

#[cfg(feature = "ps5-observe")]
#[path = "owner/native_observe.rs"]
mod native_observe;
#[cfg(feature = "ps5-observe")]
#[path = "owner/native_actions.rs"]
mod native_actions;
#[cfg(feature = "ps5-observe")]
#[allow(dead_code)]
#[path = "owner/application_owner.rs"]
mod application_owner;

#[cfg(feature = "ps5-observe")]
fn test_native_observation(log:&mut probe_log::ProbeLog) -> i32 {
    use monkey_engine_core::{
        controller::Controller,
        home_lifecycle::UnavailableService,
        settings::Settings, source_catalog::SourceCatalog,
    };
    // Retain and link the actual standard-service entry points without
    // invoking either mutating action in this read-only smoke probe.
    std::hint::black_box(native_actions::request_package::<UnavailableService,u8> as *const ());
    std::hint::black_box(native_actions::poll_package::<UnavailableService,u8> as *const ());
    std::hint::black_box(native_actions::request_installed_launch::<UnavailableService,u8> as *const ());
    std::hint::black_box(native_actions::request_usb_eject::<UnavailableService,u8,fn()->std::io::Result<()>> as *const ());
    std::hint::black_box(native_actions::observe_usb_eject as *const ());
    // Link the actual owner-side HTTP service without starting a listener in
    // this diagnostic. The native execution test remains independent.
    type NetworkOwner=application_owner::NativeApplication<native_observe::ForegroundOnly,
        monkey_engine_core::offline_archive::ArchiveSession>;
    std::hint::black_box(NetworkOwner::start_network_web as *const ());
    std::hint::black_box(NetworkOwner::poll_network_event_loop as *const ());
    std::hint::black_box(NetworkOwner::stop_network_web as *const ());
    let Ok(mut c)=Controller::new(Settings::default(),SourceCatalog::new(1),None) else{return 40;};
    let Ok(mut app)=application_owner::NativeApplication::<_,u8>::new(native_observe::ForegroundOnly::default(),&mut c) else{return 44;};
    let Some(initial)=app.status().native_activity else{return 45;};
    if !c.maintenance_blocked(){return 45;}
    if app.tick(&mut c).is_err()||!c.maintenance_blocked(){return 41;}
    if app.status().native_activity.is_none_or(|s|s.subscription!=initial.subscription||s.last_sequence!=Some(1)){return 46;}
    match app.provider().last(){
        Some(native_observe::ForegroundEvidence::Running(id)) if id>0 && c.native_activity()==monkey_engine_core::guard::NativeActivity::Running=>{},
        Some(native_observe::ForegroundEvidence::Unknown) if c.native_activity()==monkey_engine_core::guard::NativeActivity::Unknown=>{},
        _=>return 47,
    }
    println!("Native foreground evidence: {:?}",app.provider().last());
    if log.record(format_args!("Native foreground evidence: {:?}",app.provider().last())).is_err(){return 96;}
    if let Some(title)=app.provider().last_title(){
        println!("Native foreground title: {title}");
        let Ok(observed)=native_observe::observe_title(title)else{return 48;};
        println!("Native selected-title observation: {observed:?}");
        if log.record(format_args!("Native selected-title {title}: {observed:?}; PlayGo readiness unverified")).is_err(){return 96;}
        println!("Native PlayGo content readiness: unverified");
    }else{
        println!("Native title/installed state: unavailable from this observation");
    }
    for (slot,presence) in native_observe::usb_inventory().iter().enumerate(){
        println!("USB slot {slot}: {presence:?} (mount evidence only)");
        if log.record(format_args!("USB slot {slot}: {presence:?} (mount evidence only)")).is_err(){return 96;}
    }
    // Retain the reader-release adapter without closing any live reader.
    std::hint::black_box(native_observe::prepare_usb_removal::<UnavailableService,u8,fn()->std::io::Result<()>> as *const ());
    if app.disconnect(&mut c).is_err()||!c.maintenance_blocked(){return 43;}
    println!("Native observation disconnected: maintenance blocked");

    0
}

#[cfg(feature = "application-io")]
mod application_ffi;
#[cfg(feature = "application-io")]
mod application_delivery_probe;
#[cfg(feature = "application-io")]
mod extended_probe;
#[cfg(all(feature = "application-io", target_os = "freebsd"))]
#[allow(dead_code)]
mod real_data_controller_bench;

mod probe_log;
#[cfg(feature = "management-app")]
#[path = "owner/management_entry.rs"]
mod management_entry;
#[cfg(feature = "management-app")]
#[no_mangle]
pub extern "C" fn monkey_management_main_v1() -> i32 {
    management_entry::native_main()
}

fn run_probe() -> i32 {
    let mut log=match probe_log::ProbeLog::open(){
        Ok(log)=>log,
        Err(e)=>{eprintln!("Cannot create probe trace: {e}");return 96;}
    };
    if log.record(format_args!("COMBINED DIAGNOSTIC V7.2 ABI={}",env!("MONKEY_DIAGNOSTIC_ABI"))).is_err(){return 96;}
    let mut results:Vec<(&str,i32)>=Vec::new();
    macro_rules! stage {
        ($name:literal,$test:expr) => {{
            let result=log.stage($name,$test);
            if result==96{return 96;}
            results.push(($name,result));
        }};
    }
    stage!("codecs",|_|test_codecs());
    #[cfg(feature = "runtime-smoke")]
    stage!("runtime",|_|test_runtime());
    #[cfg(feature = "system-smoke")]
    stage!("system",|_|test_system());
    #[cfg(feature = "application-io")]
    {
        stage!("filesystem",application_delivery_probe::run_filesystem);
        stage!("application-delivery",application_delivery_probe::run);
        stage!("private-recovery",application_delivery_probe::run_recovery);
        stage!("codec-matrix",extended_probe::codecs);
        stage!("memory-storage-matrix",extended_probe::memory);
        stage!("worker-matrix",extended_probe::workers);
        stage!("settings-learning-matrix",extended_probe::preferences);
        stage!("archive-matrix",application_delivery_probe::run_archive_matrix);
        stage!("persistence",application_delivery_probe::run_persistence);
        stage!("timer-sleep",|log| {
            for ms in [1,5,20] {
                if log.record(format_args!("BEGIN sleep {ms}ms")).is_err(){return 96;}
                let requested=std::time::Duration::from_millis(ms);
                let start=std::time::Instant::now();
                std::thread::sleep(requested);
                let elapsed=start.elapsed();
                if log.record(format_args!("END sleep {ms}ms elapsed={}us",elapsed.as_micros())).is_err(){return 96;}
                if elapsed<requested{return 102;}
            }
            0
        });
        stage!("loopback-network",extended_probe::network);
        stage!("bananapipe-loopback",extended_probe::bnp2);
        // Explicit opt-in; regular V7.2 generated diagnostics are unchanged.
        #[cfg(target_os = "freebsd")]
        if std::path::Path::new("/data/monkey-real-bench.conf").is_file(){
            // Keep optional real-data results separate from the V7.2 case totals.
            let code=real_data_controller_bench::native_run();
            if log.record(format_args!("REAL_DATA_BENCHMARK result={code}; see separate anonymous report")).is_err(){return 96;}
        }
    }
    #[cfg(feature = "ps5-observe")]
    stage!("native-read-only-observation",test_native_observation);
    let mut first_error=0;
    let mut passed=0;
    for (name,result) in &results{
        if *result==0{passed+=1;}else if first_error==0{first_error=*result;}
        if log.record(format_args!("SUMMARY {name} result={result}")).is_err(){return 96;}
    }
    if log.record(format_args!("SUMMARY passed={passed}/{} first_error={first_error}",results.len())).is_err(){return 96;}
    if first_error==0&&log.record(format_args!("PASS all enabled Rust probe stages")).is_err(){return 96;}
    first_error
}

// The C caller passes the actual Monkey request record by value and receives
// the completion record by value. Exercise the language/architecture ABI
// independently of the real archive read (covered by archive_prepare).
#[no_mangle]
pub extern "C" fn monkey_data_record_probe_v1(
    request:monkey_engine_core::application_abi::RequestRecord
)->monkey_engine_core::application_abi::CompletionRecord{
    use monkey_engine_core::{application_abi::{CompletionRecord,VERSION,INVALID_RECORD},
        application_port::Status};
    let status=if request.version!=VERSION{INVALID_RECORD}
        else if request.length!=32||request.offset!=0x1020304050607080{Status::InvalidRange as u32}
        else{Status::Ok as u32};
    CompletionRecord{ticket:0x8877665544332211,status,bytes:if status==0{request.length}else{0}}
}

#[no_mangle]
pub extern "C" fn monkey_platform_probe_v1() -> i32 {
    #[cfg(panic = "unwind")]
    { std::panic::catch_unwind(run_probe).unwrap_or(99) }
    #[cfg(panic = "abort")]
    { run_probe() }
}
RUST
cat > "$work/probe.c" <<'C'
#include <stdint.h>
#include <stdio.h>
#include "application_abi.h"
extern int32_t monkey_platform_probe_v1(void);
extern struct monkey_data_completion monkey_data_record_probe_v1(struct monkey_data_request);
static int record_probe(void) {
    struct monkey_data_request req={MONKEY_DATA_ABI_VERSION,32,UINT64_C(0x1020304050607080)};
    struct monkey_data_completion done=monkey_data_record_probe_v1(req);
    if (done.ticket!=UINT64_C(0x8877665544332211)||done.status!=MONKEY_DATA_OK||done.bytes!=32)
        return 1;
    req.version=0;
    done=monkey_data_record_probe_v1(req);
    if (done.status!=MONKEY_DATA_INVALID_RECORD||done.bytes!=0) return 2;
    req.version=MONKEY_DATA_ABI_VERSION;
    req.offset=0;
    done=monkey_data_record_probe_v1(req);
    if (done.status!=MONKEY_DATA_INVALID_RANGE||done.bytes!=0) return 3;
    return 0;
}
int main(void) {
    if (record_probe()!=0) {fputs("Monkey data record ABI failed\n",stderr);return 1;}
    puts("Monkey C/Rust data record ABI: PASS");
    int32_t result = monkey_platform_probe_v1();
    if (result != 0) {
        fprintf(stderr, "Monkey Engine probe failed: %d\n", (int)result);
        return 1;
    }
    puts("Monkey Engine C/Rust selected probe checks: PASS");
    return 0;
}
C
if (( management_app )); then
    cat > "$work/probe.c" <<'C'
#include <stdint.h>
extern int32_t monkey_management_main_v1(void);
int main(void) { return monkey_management_main_v1(); }
C
fi
# Exercise the generated crate and path attributes without the target SDK.
# Keep the generated crate isolated. A shared Cargo cache can hide missing modules.
if (( check_management )); then
    cargo check --manifest-path "$work/Cargo.toml" --locked \
        "${cargo_features[@]}" --lib --example monkey_vfs_client
    echo "Staged management sources: PASS (host type check only)"
    exit 0
fi
printf '\n=== Rust static library and native dependency report ===\n'
# Ask Cargo for the actual artifact filename rather than assuming a deps layout.
if cargo rustc --manifest-path "$work/Cargo.toml" --locked --release \
    "${cargo_target[@]}" "${cargo_features[@]}" --lib --message-format=json-render-diagnostics \
    -- --print native-static-libs \
    > "$work/cargo-artifacts.jsonl" 2> "$work/native-libs.log"; then
    cat "$work/native-libs.log"
else
    cat "$work/native-libs.log" >&2
    printf 'Cargo diagnostics: %s/cargo-artifacts.jsonl\n' "$work" >&2
    exit 1
fi
archive="$(python3 - "$work/cargo-artifacts.jsonl" <<'PY'
import json
import pathlib
import sys
paths = set()
with open(sys.argv[1], encoding="utf-8") as f:
    for line in f:
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        if (event.get("reason") == "compiler-artifact"
                and event.get("target", {}).get("name") == "monkey_platform_probe"
                and "staticlib" in event["target"].get("crate_types", [])):
            paths.update(p for p in event["filenames"] if p.endswith(".a"))
if len(paths) != 1:
    sys.exit("Expected exactly one Cargo staticlib artifact, got: " + repr(paths))
p = pathlib.Path(paths.pop()).resolve(strict=True)
if not p.is_file() or p.stat().st_size == 0:
    sys.exit("Missing or empty staticlib: " + str(p))
print(p)
PY
)"
printf 'Cargo static library: %s\n' "$archive"
native=()
if (( use_native )); then
    # rustc emits a whitespace-separated linker flag list. Never eval it.
    line="$(sed -n 's/^.*native-static-libs: //p' "$work/native-libs.log" | tail -n 1)"
    if [[ -z "$line" ]]; then
        printf '%s\n' 'No native-static-libs report; refusing to guess libraries.' >&2
        exit 2
    fi
    read -r -a native <<< "$line"
fi
printf '\n=== C entry point and final link attempt ===\n'
"$cc" -std=c11 -O2 -Wall -Wextra -Werror -I "$PWD/platform" -c "$work/probe.c" -o "$work/probe.o"
compat=()
if (( sdk_std && runtime_smoke )); then
    "$cc" -std=gnu11 -O2 -Wall -Wextra -Werror -ffunction-sections \
        -c platform/ps5/clock_nanosleep_compat.c -o "$work/clock_nanosleep_compat.o"
    compat+=("$work/clock_nanosleep_compat.o")
    link_flags+=(-Wl,--wrap=clock_nanosleep)
    echo "SDK clock_nanosleep ENOSYS fallback compiled."
fi
if [[ "$mode" == host ]] && (( runtime_smoke )); then
    "$cc" -std=gnu11 -O2 -Wall -Wextra -Werror \
        platform/ps5/clock_nanosleep_compat.c tools/clock-nanosleep-compat-test.c \
        -o "$work/clock-nanosleep-compat-test"
    timeout 15 "$work/clock-nanosleep-compat-test"
fi
if (( abi11 )); then
    "$cc" -std=gnu11 -O2 -Wall -Wextra -Werror -ffunction-sections \
        -c platform/ps5/freebsd11_fs.c -o "$work/freebsd11_fs.o"
    compat+=("$work/freebsd11_fs.o")
    echo "FreeBSD 11 SDK symbol adapters compiled; stat layout checked."
fi
if (( sdk_std && application_io )); then
    readelf -Ws "$sdk/target/lib/libkernel_web.so" > "$work/sdk-socket-symbols.txt"
    if awk '$4=="FUNC" && $5=="GLOBAL" && $7!="UND" && $8=="accept4" {found=1} END {exit !found}' "$work/sdk-socket-symbols.txt"; then
        echo "SDK provides accept4; no socket adapter needed."
    else
        "$cc" -std=gnu11 -O2 -Wall -Wextra -Werror -ffunction-sections \
            -c platform/ps5/accept4_compat.c -o "$work/accept4_compat.o"
        compat+=("$work/accept4_compat.o")
        echo "SDK accept4 fallback compiled (diagnostic process; no fork/exec)."
    fi
fi
if [[ "$mode" == host ]] && (( application_io )); then
    "$cc" -std=gnu11 -O2 -Wall -Wextra -Werror \
        -DMONKEY_ACCEPT4_NAME=monkey_accept4_compat platform/ps5/accept4_compat.c \
        tools/accept4-compat-test.c -o "$work/accept4-compat-test"
    timeout 15 "$work/accept4-compat-test"
fi
if (( application_io )); then
    "$cc" -std=c11 -O2 -Wall -Wextra -Werror -I "$PWD/platform" -c tools/application-delivery-probe.c -o "$work/application-delivery-probe.o"
    compat+=("$work/application-delivery-probe.o")
fi
if (( ps5_observe )); then
    test -s "$sdk/target/lib/libSceSystemService.so"
    test -s "$sdk/target/lib/libSceAppInstUtil.so"
    "$cc" -std=c11 -O2 -Wall -Wextra -Werror -c platform/ps5/native_observe.c -o "$work/native_observe.o"
    "$cc" -std=c11 -O2 -Wall -Wextra -Werror -c platform/ps5/native_actions.c -o "$work/native_actions.o"
    "$cc" -std=c11 -O2 -Wall -Wextra -Werror -c platform/ps5/native_activity.c -o "$work/native_activity.o"
    compat+=("$work/native_observe.o" "$work/native_actions.o" "$work/native_activity.o")
    extra+=(-lSceSystemService -lSceAppInstUtil)
    echo "Native observation and standard action adapters included; no native operations executed."
fi
if (( sdk_std && runtime_smoke )); then
    # Prefer the modern SDK symbol when present; only bridge the legacy
    # void-returning API when the SDK actually exports it.
    readelf -Ws "$sdk/target/lib/libkernel_web.so" > "$work/sdk-thread-symbols.txt"
    sdk_exports() {
        awk -v sym="$1" '$4=="FUNC" && $5=="GLOBAL" && $7!="UND" && $8==sym {found=1} END {exit !found}' "$work/sdk-thread-symbols.txt"
    }
    if sdk_exports pthread_setname_np; then
        echo 'SDK provides modern pthread_setname_np; no adapter needed.'
    elif sdk_exports pthread_set_name_np; then
        cat > "$work/thread_compat.c" <<'C'
#include <pthread.h>
#include <pthread_np.h>
#include <errno.h>

int pthread_setname_np(pthread_t thread, const char *name)
{
    if (name == NULL)
        return EINVAL;

    pthread_set_name_np(thread, name);

    /* Legacy API returns void: success of naming cannot be confirmed. */
    return 0;
}
C
        "$cc" -std=c11 -O2 -Wall -Wextra -Werror \
            -c "$work/thread_compat.c" -o "$work/thread_compat.o"
        compat+=("$work/thread_compat.o")
        echo 'Legacy SDK thread naming adapter compiled; naming status unavailable.'
    else
        echo 'No supported SDK thread naming export found; refusing link.' >&2
        exit 1
    fi
fi
if [[ "$mode" == target ]]; then
    "$cc" -### "$work/probe.o" "${compat[@]}" "$archive" "${native[@]}" "${extra[@]}" \
        "${link_flags[@]}" -Wl,--no-undefined -o "$work/$artifact" \
        > "$work/link-driver.log" 2>&1
fi
if ! "$cc" "$work/probe.o" "${compat[@]}" "$archive" \
    "${native[@]}" "${extra[@]}" "${link_flags[@]}" -Wl,--no-undefined -o "$work/$artifact" \
    2>&1 | tee "$work/link.log"; then
    printf '\nLink failed. See %s/link.log and native-libs.log.\n' "$work" >&2
    sed -n 's/^.*undefined symbol: //p' "$work/link.log" | sort -u > "$work/unresolved.txt"
    printf '\n=== Remaining undefined symbols ===\n' >&2
    cat "$work/unresolved.txt" >&2
    printf '%s\n' 'Do not substitute Linux libraries, ignore undefined symbols, or deploy this probe.' >&2
    exit 1
fi
readelf -h -l -d "$work/$artifact" | tee "$work/elf.txt"
if (( sdk_std )); then
    if grep -Eq '^[[:space:]]+TLS[[:space:]]' "$work/elf.txt"; then
        echo 'Unexpected native TLS segment in experimental ELF.' >&2
        exit 1
    fi
    sha256sum "$work/$artifact" | tee "$work/elf.sha256"
    echo 'SDK std link-only gate: PASS (runtime not executed)'
fi
if (( client_link )); then
    echo "PS5 management link: PASS (runtime not executed)"
    printf 'Management ELF retained: %s/%s\n' "$work" "$artifact"
    # Same ABI, target specification and std build as management. Link the
    # consumer separately, so a client never runs on its own server loop.
    cargo build --manifest-path "$work/Cargo.toml" --locked --release \
        "${cargo_target[@]}" --example monkey_vfs_client --message-format=json-render-diagnostics \
        > "$work/client-artifacts.jsonl"
    python3 - "$work" <<'PYCLIENT'
import json, pathlib, shutil, sys
root = pathlib.Path(sys.argv[1])
files = set()
for line in (root / "client-artifacts.jsonl").read_text().splitlines():
    event = json.loads(line)
    if event.get("reason") == "compiler-artifact" and event["target"]["name"] == "monkey_vfs_client":
        files.update(pathlib.Path(f).resolve(strict=True) for f in event["filenames"] if f.endswith(".a"))
if len(files) != 1:
    sys.exit("Expected one native VFS client archive")
shutil.copyfile(files.pop(), root / "libmonkey_vfs_client.a")
PYCLIENT
    "$cc" -std=gnu11 -O2 -Wall -Wextra -Werror -I native -c native/client_link.c -o "$work/client_link.o"
    client_compat=()
    for obj in "${compat[@]}"; do
        case "${obj##*/}" in
            clock_nanosleep_compat.o|freebsd11_fs.o|thread_compat.o|accept4_compat.o) client_compat+=("$obj") ;;
        esac
    done
    "$cc" "$work/client_link.o" "${client_compat[@]}" "$work/libmonkey_vfs_client.a" \
        "${link_flags[@]}" -lunwind -Wl,--no-undefined -o "$work/vfs-client-link.elf" 2>&1 | tee "$work/client-link.log"
    readelf -h -l -d "$work/vfs-client-link.elf" > "$work/client-elf.txt"
    if grep -Eq '^[[:space:]]+TLS[[:space:]]' "$work/client-elf.txt"; then
        echo 'Unexpected native TLS segment in VFS client.' >&2
        exit 1
    fi
    cp native/monkey_vfs.h "$work/"
    (cd "$work" && sha256sum libmonkey_vfs_client.a monkey_vfs.h vfs-client-link.elf > client.sha256)
    echo 'PS5 VFS client link: PASS (separate consumer, runtime not executed)'
fi
if [[ "$mode" == host ]]; then
    "$work/$artifact"
    if (( runtime_smoke )); then echo "Host runtime smoke: PASS"; fi
    if (( system_smoke )); then echo "Host system smoke: PASS (synthetic observations only)"; fi
    if (( application_io )); then echo "Host C-to-archive delivery: PASS (generated fixture, shared controller)"; fi
else
    printf '%s\n' 'Target ELF link passed. PS5 runtime ABI and loader compatibility remain UNVERIFIED.'
    printf '%s\n' 'Target file has NOT been executed, packaged or deployed.'
fi
printf 'Probe artifacts retained: %s\n' "$work"
