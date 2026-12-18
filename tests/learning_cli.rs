// SPDX-License-Identifier: GPL-3.0-or-later
//! Verify actual anonymous report files and the read-only inspection CLI.
use monkey_engine_core::learning::{Learning,LearningReport};
use std::{fs,path::PathBuf,process::Command};

struct Temp(PathBuf);
impl Temp {
    fn new()->Self{
        let p=std::env::temp_dir().join(format!("monkey-report-cli-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&p).unwrap();Self(p)
    }
}
impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
#[test]
fn report_cli_uses_real_files_and_preserves_inputs(){
    let t=Temp::new();let a=t.0.join("a");let b=t.0.join("b");let out=t.0.join("combined");
    let mut l=Learning::new(4,100);l.observe([1;32],200);
    l.report().save_snapshot(&a).unwrap();
    l.clear();l.observe([2;32],40);
    l.report().save_snapshot(&b).unwrap();
    let original=fs::read(&a).unwrap();
    let call=||Command::new(env!("CARGO_BIN_EXE_monkey-mount-5"))
        .arg("learning-combine").arg(&a).arg(&b).arg(&out).output().unwrap();
    assert!(call().status.success());
    let report=LearningReport::load_snapshot(&out).unwrap();
    assert_eq!(report.reads,2);assert_eq!(report.total_wait_us,240);
    assert!(!call().status.success());
    assert_eq!(fs::read(&a).unwrap(),original);
    let duplicate=t.0.join("duplicate");
    let bad=Command::new(env!("CARGO_BIN_EXE_monkey-mount-5"))
        .arg("learning-combine").arg(&a).arg(&a).arg(&duplicate).output().unwrap();
    assert!(!bad.status.success());
    assert!(!duplicate.exists());
    assert_eq!(fs::read(&a).unwrap(),original);
    let shown=Command::new(env!("CARGO_BIN_EXE_monkey-mount-5"))
        .arg("learning-show").arg(&out).output().unwrap();
    assert!(shown.status.success());
    assert!(String::from_utf8(shown.stdout).unwrap().contains("average_wait_us=120.00 slow_read_percent=50.00"));
    fs::write(&b,b"invalid").unwrap();
    let bad=Command::new(env!("CARGO_BIN_EXE_monkey-mount-5"))
        .arg("learning-show").arg(&b).output().unwrap();
    assert!(!bad.status.success());
}
#[test]
fn settings_cli_initialization_preserves_existing_file(){
    let t=Temp::new();
    let path=t.0.join("settings");
    let init=||Command::new(env!("CARGO_BIN_EXE_monkey-mount-5"))
        .arg("settings-init").arg(&path).output().unwrap();
    assert!(init().status.success());
    let original=fs::read(&path).unwrap();
    assert!(!init().status.success());
    assert_eq!(fs::read(&path).unwrap(),original);
    assert!(!monkey_engine_core::settings::Settings::load(&path).unwrap().local_writes_allowed);
}
