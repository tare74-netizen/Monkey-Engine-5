// SPDX-License-Identifier: GPL-3.0-or-later
//! Source loss and recovery, idle maintenance and status on synthetic data.
use monkey_engine_core::{budget_ledger::BudgetLedger,controller::{MaintenanceStep,Request},decoder::Codec,
    disk_cache::{key,DiskCache},engine_registry::{EngineRegistry,PrivateCacheConfig,RuntimeInitConfig},
    prepared_file::FileManifest,settings::Settings,storage::CopyMode};
use std::{fs,path::PathBuf};

fn temp(tag:&str)->PathBuf{
    let d=std::env::temp_dir().join(format!("ops-{tag}-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&d).unwrap();d
}
#[test]fn copy_loss_damage_and_recovery(){
    let dir=temp("copies");
    let data:Vec<u8>=(0..4*65536).map(|i|(i*31%253)as u8).collect();
    let blocks=data.chunks(65536).enumerate().map(|(i,c)|Request{offset:(i*65536)as u64,
        packed_len:c.len(),decoded_len:c.len(),codec:Codec::Raw,packed_sha256:key(c),decoded_sha256:key(c)}).collect();
    let manifest=FileManifest{packed_length:data.len()as u64,packed_sha256:key(&data),
        logical_length:data.len()as u64,blocks};
    let (a,b)=(dir.join("a"),dir.join("b"));
    fs::write(&a,&data).unwrap();fs::write(&b,&data).unwrap();
    let mut r=EngineRegistry::initialize(RuntimeInitConfig::default()).unwrap();
    r.register_prepared_file("set",&[a.clone(),b.clone()],manifest,8).unwrap();
    let mut e=r.build_controller().unwrap();
    let read=|e:&mut monkey_engine_core::engine_registry::InitializedController|
        e.read_prepared("set",0,data.len(),false);

    // Same length, different bytes: only verified data is returned.
    fs::write(&b,vec![0u8;data.len()]).unwrap();
    assert!(read(&mut e).unwrap()==data);
    fs::write(&b,&data).unwrap();
    // One copy truncated: the other serves the whole range. Loss is detected
    // only if that copy's worker claimed a block, so mode may still say Dual.
    fs::write(&b,b"").unwrap();
    assert!(read(&mut e).unwrap()==data);
    // Both lost: an error, and both handles are dropped.
    fs::write(&a,b"").unwrap();
    assert!(read(&mut e).is_err());
    assert_eq!(e.prepared_status("set").unwrap().mode,CopyMode::Unavailable);
    // Only one returns, then the other.
    fs::write(&a,&data).unwrap();
    assert_eq!(e.reconnect_prepared("set").unwrap(),CopyMode::Single);
    assert!(e.status_json().contains("\"mode\":\"Single\""));
    assert!(read(&mut e).unwrap()==data);
    fs::write(&b,&data).unwrap();
    assert_eq!(e.reconnect_prepared("set").unwrap(),CopyMode::Dual);
    assert!(read(&mut e).unwrap()==data);
    fs::remove_dir_all(dir).unwrap();
}
#[test]fn idle_maintenance_defers_checks_and_removes(){
    let dir=temp("cache");
    let root=dir.join("banana");fs::create_dir(&root).unwrap();
    drop(BudgetLedger::create(&root.join("budget"),4096).unwrap());
    let (good,bad)=(b"healthy entry".to_vec(),b"damaged entry".to_vec());
    {
        let mut disk=DiskCache::open(&root.join("data"),4096,4096,4096).unwrap();
        disk.store(&key(&good),&good).unwrap();disk.store(&key(&bad),&bad).unwrap();
    }
    let name:String=key(&bad).iter().map(|b|format!("{b:02x}")).collect();
    fs::write(root.join("data").join(&name),b"xxxxxxxxxxxxx").unwrap();
    // The controller requires the ledger limit to equal the configured budget.
    let config=RuntimeInitConfig{settings:Settings{write_budget:4096,..Settings::default()},
        cache:Some(PrivateCacheConfig{root:root.clone(),promotion_bytes:0}),
        ..RuntimeInitConfig::default()};
    let mut denied=EngineRegistry::initialize(config.clone()).unwrap().build_controller().unwrap();
    let steps:Vec<_>=(0..3).map(|_|denied.maintenance_step(true).unwrap()).collect();
    assert!(steps.contains(&MaintenanceStep::Corrupt));
    assert_eq!(denied.maintenance_report().removed,0);
    assert!(root.join("data").join(&name).exists());
    drop(denied);
    let config=RuntimeInitConfig{settings:Settings{local_writes_allowed:true,..config.settings},..config};
    let mut e=EngineRegistry::initialize(config).unwrap().build_controller().unwrap();
    e.set_workload(true,false);
    assert_eq!(e.maintenance_step(true).unwrap(),MaintenanceStep::Deferred);
    e.set_workload(false,false);
    let steps:Vec<_>=(0..3).map(|_|e.maintenance_step(true).unwrap()).collect();
    assert!(steps.contains(&MaintenanceStep::Healthy)&&steps.contains(&MaintenanceStep::Removed));
    assert_eq!(steps[2],MaintenanceStep::PassComplete);
    assert!(!root.join("data").join(name).exists());
    let m=e.maintenance_report();
    assert_eq!((m.healthy,m.corrupt,m.removed,m.deferred,m.passes),(1,1,1,1,1));
    assert!(e.status_json().contains("\"removed\":1"));
    drop(e);
    fs::remove_dir_all(dir).unwrap();
}

#[test]fn idle_admits_late_verified_replica_and_defers_when_busy(){
    use monkey_engine_core::{engine_registry::IdleStep,storage::{CopyEndpoint,CopyRefresh}};
    let dir=temp("late");
    let data=vec![42u8;2*1024*1024+64];
    let a=dir.join("a");
    let b=dir.join("b");
    let wrong=dir.join("wrong");
    fs::write(&a,&data).unwrap();
    let blocks=data.chunks(256*1024).enumerate().map(|(i,c)|Request{offset:(i*256*1024)as u64,
        packed_len:c.len(),decoded_len:c.len(),codec:Codec::Raw,packed_sha256:key(c),decoded_sha256:key(c)}).collect();
    let manifest=FileManifest{packed_length:data.len()as u64,packed_sha256:key(&data),
        logical_length:data.len()as u64,blocks};
    let mut r=EngineRegistry::initialize(RuntimeInitConfig::default()).unwrap();
    r.register_prepared_file("set",&[a,b.clone()],manifest,16).unwrap();
    let mut e=r.build_controller().unwrap();
    assert_eq!(e.prepared_status("set").unwrap().mode,CopyMode::Single);
    assert_eq!(e.prepared_status("set").unwrap().pending_candidates,1);
    fs::write(&b,&data).unwrap();
    e.set_workload(true,false);
    assert_eq!(e.idle_step(false).unwrap(),IdleStep::Deferred);
    e.set_workload(false,false);
    for expected in [0,1024*1024,2*1024*1024]{
        assert_eq!(e.idle_step(false).unwrap(),IdleStep::Source{id:"set".into(),
            step:CopyRefresh::Checking{bytes:expected,total:data.len()as u64}});
        assert_eq!(e.prepared_status("set").unwrap().mode,CopyMode::Single);
    }
    assert_eq!(e.idle_step(false).unwrap(),IdleStep::Source{id:"set".into(),step:CopyRefresh::Added});
    assert_eq!(e.prepared_status("set").unwrap().mode,CopyMode::Dual);
    fs::write(&wrong,vec![0u8;data.len()]).unwrap();
    assert!(e.queue_prepared_copy("set",CopyEndpoint::Local(wrong)).unwrap());
    for _ in 0..3{e.idle_step(false).unwrap();}
    assert_eq!(e.idle_step(false).unwrap(),IdleStep::Source{id:"set".into(),
        step:CopyRefresh::Rejected(std::io::ErrorKind::InvalidData)});
    assert_eq!(e.prepared_status("set").unwrap().mode,CopyMode::Dual);
    assert_eq!(e.read_prepared("set",10,16,false).unwrap(),data[10..26]);
    assert!(e.telemetry_json().contains("\"learning\":null"));
    drop(e);fs::remove_dir_all(dir).unwrap();
}
