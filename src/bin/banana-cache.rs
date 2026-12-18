// SPDX-License-Identifier: GPL-3.0-or-later
//! Independent, manually operated Linux cache utility for ordinary byte strings.
use monkey_engine_core::{
    banana_maintenance::{CacheLock,Maintenance,Outcome,DEFAULT_CAPACITY,CAPACITY_MAGIC,INIT_MAGIC},
    budget_ledger::BudgetLedger,
    cache_policy::{FillSource,Mode,Policy,Proposal},
    disk_cache::key,
    inventory::parse_key,
};
use std::{env,fs::{self,File,OpenOptions},io::{self,Read,Write},path::Path,process::ExitCode};

const MAX_ENTRY:usize=16*1024*1024;
fn invalid(s:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidInput,s)}
fn save_capacity(root:&Path,capacity:u64)->io::Result<()>{
    if capacity==0{return Err(invalid("zero cache capacity"));}
    let mut f=OpenOptions::new().write(true).create_new(true).open(root.join("capacity"))?;
    f.write_all(CAPACITY_MAGIC)?;f.write_all(&capacity.to_le_bytes())?;f.sync_all()
}
fn open(lock:&CacheLock)->io::Result<Maintenance>{
    let (disk,ledger)=lock.open_parts(MAX_ENTRY)?;
    let mut m=Maintenance::new(disk,ledger);m.set_enabled(true);Ok(m)
}
// Complete only an already fully prepared, empty initialization. Never
// recreate a missing ledger, reset reservations, or remove data files.
fn finish_init(root:&Path,lock:&CacheLock)->io::Result<()>{
    let marker=root.join("initializing");
    let m=fs::symlink_metadata(&marker)?;
    if !m.file_type().is_file()||m.len()!=INIT_MAGIC.len()as u64{
        return Err(invalid("invalid initialization marker"));
    }
    let mut record=Vec::new();
    File::open(&marker)?.take(INIT_MAGIC.len()as u64+1).read_to_end(&mut record)?;
    if record!=INIT_MAGIC{return Err(invalid("unknown initialization marker"));}
    if !fs::symlink_metadata(root.join("capacity"))?.file_type().is_file(){
        return Err(invalid("capacity record missing or invalid"));
    }
    let _=lock.capacity()?;
    let ledger=BudgetLedger::open(&root.join("budget"))?;
    if ledger.limit()==0||ledger.remaining()!=ledger.limit(){
        return Err(invalid("initialization ledger is not unused"));
    }
    let data=root.join("data");
    if !fs::symlink_metadata(&data)?.file_type().is_dir()||
        fs::read_dir(&data)?.next().transpose()?.is_some(){
        return Err(invalid("initialization data directory is not empty"));
    }
    drop(ledger);
    fs::remove_file(marker)?;
    Ok(())
}
fn private_directory(path:&Path)->io::Result<()>{
    let mut builder=fs::DirBuilder::new();
    #[cfg(unix)]{
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}
fn run()->io::Result<()>{
    let args:Vec<_>=env::args_os().skip(1).collect();
    let command=args.first().and_then(|a|a.to_str()).unwrap_or("help");
    if matches!(command,"help"|"--help"|"-h"){
        println!("BananaCache (manual ordinary-data maintenance)\n  init <new-directory> <lifetime-write-bytes> [capacity-bytes]\n  finish-init <directory>\n  status <directory>\n  status-json <directory>\n  verify <directory>\n  verify-json <directory>\n  verify-one <directory> <digest>\n  put <directory> <ordinary-file>\n  repair <directory> <digest>");
        return Ok(());
    }
    let root=Path::new(args.get(1).ok_or_else(||invalid("missing directory"))?);
    if command=="init"&&matches!(args.len(),3|4){
        let budget=args[2].to_str().and_then(|s|s.parse::<u64>().ok()).filter(|n|*n>0).ok_or_else(||invalid("invalid write budget"))?;
        let capacity=if args.len()==4{
            args[3].to_str().and_then(|s|s.parse::<u64>().ok()).filter(|n|*n>0)
                .ok_or_else(||invalid("invalid capacity"))?
        }else{DEFAULT_CAPACITY};
        private_directory(root)?;
        let _lock=CacheLock::take(root)?;
        // Publish an explicit incomplete marker before creating state.
        // On interruption, later operations fail closed instead of opening
        // a partly initialized cache using legacy default settings.
        let marker=root.join("initializing");
        let mut f=OpenOptions::new().write(true).create_new(true).open(&marker)?;
        f.write_all(INIT_MAGIC)?;f.sync_all()?;drop(f);
        private_directory(&root.join("data"))?;
        save_capacity(root,capacity)?;
        drop(BudgetLedger::create(&root.join("budget"),budget)?);
        fs::remove_file(&marker)?;
        println!("Initialized private cache; capacity={capacity} write_budget={budget}");
        return Ok(());
    }
    if !matches!((command,args.len()),("status"|"status-json"|"verify"|"verify-json"|"finish-init",2)|("put"|"verify-one"|"repair",3)){
        return Err(invalid("unknown command or arguments"));
    }
    if !fs::symlink_metadata(root)?.file_type().is_dir(){return Err(invalid("cache root must be a dedicated directory"));}
    let _lock=CacheLock::take(root)?;
    if command=="finish-init"{
        finish_init(root,&_lock)?;
        println!("Completed previously prepared empty cache initialization");
        return Ok(());
    }
    let mut m=open(&_lock)?;
    match(command,args.len()){
        ("status",2)=>println!("{:?}",m.status()),
        ("status-json",2)=>{
            let s=m.status();
            println!(concat!("{{\"enabled\":{},\"used_bytes\":{},",
                "\"free_bytes\":{},\"remaining_writes\":{},\"entries\":{}}}"),
                s.enabled,s.used_bytes,s.free_bytes,s.remaining_writes,s.entries);
        }
        ("verify"|"verify-json",2)=>{
            let i=m.inventory(262144)?;
            if command=="verify-json" {
                let bytes=i.verified().values().copied().fold(0u64,u64::saturating_add);
                println!("{{\"verified\":{},\"corrupt\":{},\"verified_bytes\":{}}}",
                    i.verified().len(),i.corrupt().len(),bytes);
            }else{
                println!("verified={} corrupt={}",i.verified().len(),i.corrupt().len());
                for k in i.corrupt(){println!("corrupt {}",hex(k));}
            }
            if !i.corrupt().is_empty(){return Err(io::Error::other("corrupt cache entries"));}
        }
        ("put",3)=>{
            let path=Path::new(&args[2]);
            let before=fs::symlink_metadata(path)?;
            if !before.file_type().is_file()||before.len()==0||before.len()>MAX_ENTRY as u64{
                return Err(invalid("regular nonempty file <=16 MiB required; no symbolic links"));
            }
            let f=File::open(path)?;
            let n=f.metadata()?;
            if !n.is_file()||n.len()!=before.len()||n.len()==0||n.len()>MAX_ENTRY as u64{return Err(invalid("regular nonempty file <=16 MiB required"));}
            let mut bytes=Vec::new();f.take(MAX_ENTRY as u64+1).read_to_end(&mut bytes)?;
            if bytes.len() as u64!=n.len(){return Err(invalid("file changed while reading"));}
            let k=key(&bytes);let s=m.status();
            let p=Policy{mode:Mode::Manual,local_writes_allowed:true,paused:false,
                foreground_active:false,foreground_pressure:false,allow_local_background:false,
                allow_network_idle:false,source_available:true,remaining_write_budget:s.remaining_writes,remaining_capacity:s.free_bytes};
            let q=Proposal{source:FillSource::LocalRemovable,bytes:bytes.len() as u64,already_ready:false,repeated_io_wait:false,manually_approved:true};
            let outcome=m.offer(k,&bytes,p,q)?;
            println!("{outcome:?} {}",hex(&k));
            if !matches!(outcome,Outcome::Written|Outcome::Existing){return Err(io::Error::other("cache write denied"));}
        }
        ("verify-one",3)=>{
            let k=args[2].to_str().and_then(parse_key).ok_or_else(||invalid("invalid digest"))?;
            match m.verify_entry(&k)?{
                Some(bytes)=>println!("verified_bytes={bytes}"),
                None=>return Err(io::Error::new(io::ErrorKind::NotFound,"cache entry missing")),
            }
        }
        ("repair",3)=>{
            let k=args[2].to_str().and_then(parse_key).ok_or_else(||invalid("invalid digest"))?;
            println!("removed_corrupt={}",m.repair_corrupt(&k,true)?);
        }
        _=>return Err(invalid("unknown command or arguments")),
    }
    Ok(())
}
fn hex(k:&[u8;32])->String{k.iter().map(|b|format!("{b:02x}")).collect()}
fn main()->ExitCode{match run(){Ok(())=>ExitCode::SUCCESS,Err(e)=>{eprintln!("BananaCache: {e}");ExitCode::FAILURE}}}
