
// SPDX-License-Identifier: GPL-3.0-or-later
use monkey_engine_core::{disk_inventory::DiskInventory,library_inventory::{Limits},library_manager::Library};
use std::fs;
#[test]
fn persisted_library_pages(){
    let root=std::env::temp_dir().join(format!("monkey-paged-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let src=root.join("source");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("a.txt"),b"abc").unwrap();
    let lib=Library::open(vec![src.clone()],Limits{max_depth:3,max_entries:10}).unwrap();
    let dest=root.join("metadata");
    lib.save_disk_inventory(&dest).unwrap();
    assert!(lib.save_disk_inventory(&dest).is_err());
    assert!(lib.save_disk_inventory(&src.join("bad")).is_err());
    let mut disk=DiskInventory::open(&dest).unwrap();
    assert_eq!(disk.len(),2);
    assert_eq!(disk.page(0,1).unwrap()[0].bytes,None);
    assert_eq!(disk.page(1,1).unwrap()[0].bytes,Some(3));
    assert!(disk.page(2,1).unwrap().is_empty());
    assert!(disk.page(0,65).is_err());
    drop(disk);
    fs::remove_file(dest.join("complete")).unwrap();
    assert!(DiskInventory::open(&dest).is_err());
    assert_eq!(fs::read(src.join("a.txt")).unwrap(),b"abc");
    fs::remove_dir_all(root).unwrap();
}


#[test]
fn interrupted_inventory_save_recovers_and_preserves_unknown_entries(){
    let root=std::env::temp_dir().join(format!("monkey-paged-recovery-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let src=root.join("source");fs::create_dir(&src).unwrap();fs::write(src.join("a"),b"abc").unwrap();
    let lib=Library::open(vec![src.clone()],Limits{max_depth:3,max_entries:10}).unwrap();
    let dest=root.join("metadata");let pending=root.join(".creating-metadata");
    fs::create_dir(&pending).unwrap();fs::write(pending.join("files.dat"),b"partial").unwrap();
    fs::create_dir(&dest).unwrap();fs::write(dest.join("files.idx"),b"MNK").unwrap();
    lib.save_disk_inventory(&dest).unwrap();
    assert!(!pending.exists());assert_eq!(DiskInventory::open(&dest).unwrap().len(),2);
    let unknown=root.join("unknown");fs::create_dir(&unknown).unwrap();
    fs::write(unknown.join("files.dat"),b"user content").unwrap();
    assert!(lib.save_disk_inventory(&unknown).is_err());
    assert_eq!(fs::read(unknown.join("files.dat")).unwrap(),b"user content");
    #[cfg(unix)]
    {
        let linked=root.join("linked");std::os::unix::fs::symlink(&dest,&linked).unwrap();
        assert!(DiskInventory::open(&linked).is_err());
        fs::remove_file(dest.join("files.dat")).unwrap();
        std::os::unix::fs::symlink(src.join("a"),dest.join("files.dat")).unwrap();
        assert!(DiskInventory::open(&dest).is_err());
    }
    assert_eq!(fs::read(src.join("a")).unwrap(),b"abc");
    fs::remove_dir_all(root).unwrap();
}
