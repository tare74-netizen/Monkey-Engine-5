// SPDX-License-Identifier: GPL-3.0-or-later
//! End-to-end tests for the standalone ordinary-data cache utility.
use std::{fs,path::{Path,PathBuf},process::{Command,Output},sync::atomic::{AtomicU64,Ordering}};
static NEXT:AtomicU64=AtomicU64::new(0);
struct Temp(PathBuf);
impl Temp{
    fn new()->Self{
        let p=std::env::temp_dir().join(format!("banana-cli-{}-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
            NEXT.fetch_add(1,Ordering::Relaxed)));
        fs::create_dir(&p).unwrap();Self(p)
    }
}
impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
fn run(cmd:&str,root:&Path,extra:&[&str])->Output{
    Command::new(env!("CARGO_BIN_EXE_banana-cache")).arg(cmd).arg(root).args(extra).output().unwrap()
}
fn success(out:Output)->String{
    assert!(out.status.success(),"{:?}",out);
    String::from_utf8(out.stdout).unwrap()
}
#[test]
fn actual_cache_lifecycle_and_budget(){
    let t=Temp::new();let root=t.0.join("cache");
    let source=t.0.join("source");
    fs::write(&source,b"abc").unwrap();
    let name=source.to_str().unwrap();
    success(run("init",&root,&["6"]));
    assert!(!run("init",&root,&["100"]).status.success());
    let first=success(run("put",&root,&[name]));
    let digest=first.split_whitespace().nth(1).unwrap();
    assert!(first.starts_with("Written "));
    let entry=root.join("data").join(digest);
    assert_eq!(fs::read(&entry).unwrap(),b"abc");
    assert_eq!(success(run("verify-one",&root,&[digest])).trim(),"verified_bytes=3");
    assert!(!run("verify-one",&root,&[&"0".repeat(64)]).status.success());
    assert!(success(run("put",&root,&[name])).starts_with("Existing "));
    assert!(success(run("status",&root,&[])).contains("remaining_writes: 3"));
    assert_eq!(success(run("status-json",&root,&[])).trim(),
        r#"{"enabled":true,"used_bytes":3,"free_bytes":1073741821,"remaining_writes":3,"entries":1}"#);
    assert!(success(run("verify",&root,&[])).contains("verified=1 corrupt=0"));
    assert_eq!(success(run("verify-json",&root,&[])).trim(),
        r#"{"verified":1,"corrupt":0,"verified_bytes":3}"#);
    assert!(success(run("repair",&root,&[digest])).contains("removed_corrupt=false"));
    fs::write(&entry,b"xyz").unwrap();
    assert!(!run("verify-one",&root,&[digest]).status.success());
    assert!(!run("verify",&root,&[]).status.success());
    let report=run("verify-json",&root,&[]);
    assert!(!report.status.success());
    assert_eq!(String::from_utf8(report.stdout).unwrap().trim(),
        r#"{"verified":0,"corrupt":1,"verified_bytes":0}"#);
    assert!(success(run("repair",&root,&[digest])).contains("removed_corrupt=true"));
    assert!(!entry.exists());
    assert!(success(run("status",&root,&[])).contains("remaining_writes: 3"));
    assert!(success(run("put",&root,&[name])).starts_with("Written "));
    assert!(success(run("status",&root,&[])).contains("remaining_writes: 0"));
    let other=t.0.join("other");fs::write(&other,b"x").unwrap();
    assert!(!run("put",&root,&[other.to_str().unwrap()]).status.success());
    assert_eq!(fs::read(&source).unwrap(),b"abc");
    assert_eq!(fs::read(&other).unwrap(),b"x");
    assert!(success(run("verify",&root,&[])).contains("verified=1 corrupt=0"));
}
#[test]
fn exclusive_lock_is_not_removed_by_failed_second_process(){
    let t=Temp::new();let root=t.0.join("cache");
    success(run("init",&root,&["8"]));
    let lock=root.join("maintenance.lock");
    fs::write(&lock,b"existing owner").unwrap();
    assert!(!run("status",&root,&[]).status.success());
    assert_eq!(fs::read(&lock).unwrap(),b"existing owner");
}

#[cfg(unix)]
#[test]
fn rejects_symlink_source_without_writing(){
    let t=Temp::new();let root=t.0.join("cache");
    success(run("init",&root,&["8"]));
    let source=t.0.join("source");
    fs::write(&source,b"abc").unwrap();
    let link=t.0.join("link");
    std::os::unix::fs::symlink(&source,&link).unwrap();
    assert!(!run("put",&root,&[link.to_str().unwrap()]).status.success());
    assert!(success(run("status",&root,&[])).contains("remaining_writes: 8"));
    assert_eq!(fs::read(&source).unwrap(),b"abc");
}

#[test]
fn configured_capacity_persists_and_invalid_record_fails_closed(){
    let t=Temp::new();let root=t.0.join("cache");
    success(run("init",&root,&["20","3"]));
    let source=t.0.join("source");
    fs::write(&source,b"abc").unwrap();
    assert!(success(run("put",&root,&[source.to_str().unwrap()])).starts_with("Written "));
    let state=success(run("status-json",&root,&[]));
    assert_eq!(state.trim(),r#"{"enabled":true,"used_bytes":3,"free_bytes":0,"remaining_writes":17,"entries":1}"#);
    let other=t.0.join("other");
    fs::write(&other,b"x").unwrap();
    assert!(!run("put",&root,&[other.to_str().unwrap()]).status.success());
    assert_eq!(success(run("status-json",&root,&[])),state);
    fs::write(root.join("capacity"),b"invalid").unwrap();
    assert!(!run("status",&root,&[]).status.success());
    assert_eq!(fs::read(&source).unwrap(),b"abc");
}
#[test]
fn default_capacity_for_legacy_cache_and_invalid_init(){
    let t=Temp::new();let root=t.0.join("cache");
    assert!(!run("init",&root,&["10","0"]).status.success());
    assert!(!root.exists());
    success(run("init",&root,&["10"]));
    fs::remove_file(root.join("capacity")).unwrap();
    assert!(success(run("status",&root,&[])).contains("free_bytes: 1073741824"));
}

#[test]
fn incomplete_initialization_is_not_opened_or_reinitialized(){
    let t=Temp::new();let root=t.0.join("cache");
    success(run("init",&root,&["8"]));
    assert!(!root.join("initializing").exists());
    let marker=root.join("initializing");
    fs::write(&marker,b"BANANA-INIT-1\n").unwrap();
    let budget=fs::read(root.join("budget")).unwrap();
    assert!(!run("status",&root,&[]).status.success());
    assert!(!run("init",&root,&["100"]).status.success());
    assert_eq!(fs::read(root.join("budget")).unwrap(),budget);
    assert!(marker.exists());
    assert_eq!(fs::read(root.join("maintenance.lock")).unwrap(),b"BANANA-LOCK-2\n");
    success(run("finish-init",&root,&[]));
    assert!(!marker.exists());
    assert_eq!(fs::read(root.join("budget")).unwrap(),budget);
    assert!(success(run("status",&root,&[])).contains("remaining_writes: 8"));
}

#[test]
fn operating_system_lock_releases_on_handle_close(){
    let t=Temp::new();let root=t.0.join("cache");
    success(run("init",&root,&["8"]));
    let path=root.join("maintenance.lock");
    let f=fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
    f.try_lock().unwrap();
    assert!(!run("status",&root,&[]).status.success());
    drop(f);
    assert!(success(run("status",&root,&[])).contains("remaining_writes: 8"));
    assert_eq!(fs::read(path).unwrap(),b"BANANA-LOCK-2\n");
}
#[test]
fn incomplete_initialization_never_resets_missing_or_used_ledger(){
    let t=Temp::new();let root=t.0.join("cache");
    success(run("init",&root,&["8"]));
    let source=t.0.join("source");fs::write(&source,b"abc").unwrap();
    success(run("put",&root,&[source.to_str().unwrap()]));
    let marker=root.join("initializing");fs::write(&marker,b"BANANA-INIT-1\n").unwrap();
    let budget=fs::read(root.join("budget")).unwrap();
    assert!(!run("finish-init",&root,&[]).status.success());
    assert_eq!(fs::read(root.join("budget")).unwrap(),budget);
    fs::rename(root.join("budget"),root.join("budget.saved")).unwrap();
    assert!(!run("finish-init",&root,&[]).status.success());
    assert!(!root.join("budget").exists());assert!(marker.exists());
    assert_eq!(fs::read(root.join("budget.saved")).unwrap(),budget);
}
