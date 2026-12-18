// SPDX-License-Identifier: GPL-3.0-or-later
//! Explicit smoke-test trace sink, not a second production diagnostics engine.
//! Host checkpoints are synced. Target checkpoints use direct file writes;
//! persistence across a sudden reset is not guaranteed.
use std::{fs::{File,OpenOptions},io::{self,Write},time::Instant};

pub struct ProbeLog{file:File,start:Instant}
impl ProbeLog{
    pub fn open()->io::Result<Self>{
        let root=if cfg!(target_os="freebsd"){std::path::PathBuf::from("/data")}else{std::env::temp_dir()};
        let mut options=OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]{
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        // Never truncate an earlier run, even if a process ID was reused.
        for slot in 0..64{
            let path=root.join(format!("monkey-engine-probe-{}-{slot}.log",std::process::id()));
            match options.open(&path){
                Ok(file)=>{
                    let mut log=Self{file,start:Instant::now()};
                    log.record(format_args!("MONKEY PROBE TRACE 2 target={} (generated test data only)",std::env::consts::OS))?;
                    #[cfg(not(target_os="freebsd"))]
                    println!("Probe log: {}",path.display());
                    log.record(format_args!("TRACE OPEN COMPLETE"))?;
                    return Ok(log);
                }
                Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>continue,
                Err(e)=>return Err(e),
            }
        }
        Err(io::Error::other("probe log slots exhausted"))
    }
    pub fn record(&mut self,message:std::fmt::Arguments<'_>)->io::Result<()>{
        writeln!(self.file,"{} us | {}",self.start.elapsed().as_micros(),message)?;
        // The target log must not depend on sync_data or Rust stdout.
        // File writes are unbuffered by Rust; device-level durability is separate.
        #[cfg(not(target_os="freebsd"))]
        self.file.sync_data()?;
        Ok(())
    }
    pub fn stage(&mut self,name:&str,test:impl FnOnce(&mut Self)->i32)->i32{
        if self.record(format_args!("BEGIN {name}")).is_err(){return 96;}
        let result=test(self);
        if self.record(format_args!("END {name} result={result}")).is_err(){return 96;}
        result
    }
}
