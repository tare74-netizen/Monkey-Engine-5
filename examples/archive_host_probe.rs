// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only throughput diagnostic for an explicitly selected ordinary archive
//! member. No original file is needed for structural and decode testing.
//! No platform lifecycle, execution, extraction, or persistent payload writes.
use monkey_engine_core::offline_archive::PreparedArchive;
use std::{env,hint::black_box,io,path::Path,time::{Duration,Instant}};

const MIB:usize=1024*1024;
const MAX_WINDOWS:usize=65_536;
fn invalid(message:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidInput,message)}
fn number(arg:Option<&std::ffi::OsString>,default:u64)->io::Result<u64>{
    arg.map_or(Ok(default),|s|s.to_str().and_then(|v|v.parse().ok())
        .ok_or_else(||invalid("invalid numeric argument")))
}
fn percentile(sorted:&[Duration],p:usize)->f64{
    let i=(sorted.len()*p).div_ceil(100).saturating_sub(1);
    sorted[i].as_secs_f64()*1000.
}
fn main()->io::Result<()>{
    let args:Vec<_>=env::args_os().skip(1).collect();
    if !(2..=4).contains(&args.len()){
        return Err(invalid("usage: archive_host_probe <index-or-directory> <member> [rounds=3] [max-MiB-per-round=256]"));
    }
    let index=Path::new(&args[0]);
    let member=args[1].to_str().filter(|s|!s.is_empty()).ok_or_else(||invalid("invalid member"))?;
    let rounds=number(args.get(2),3)?;
    let max_mib=number(args.get(3),256)?;
    if !(1..=100).contains(&rounds)||!(1..=MAX_WINDOWS as u64).contains(&max_mib){
        return Err(invalid("round or byte limit"));
    }
    let start=Instant::now();
    let mut archive=PreparedArchive::open(index)?;
    let summary=archive.summary();
    let layout=archive.physical_member_layout(member,1_000_000)?;
    let prepare=start.elapsed();
    let packed=layout.blocks.iter().try_fold(0u64,|sum,b|
        sum.checked_add(b.block.packed_len as u64).ok_or_else(||invalid("packed length overflow")))?;
    let blocks=layout.blocks.len();
    let volumes=layout.volumes.len();
    let logical=layout.logical_bytes;
    drop(layout);
    let mut reader=archive.open_member(member,None)?;
    if reader.len()!=logical||logical==0{return Err(invalid("member length mismatch or empty member"));}
    let bytes=logical.min(max_mib*MIB as u64);
    let windows=bytes.div_ceil(MIB as u64) as usize;
    if windows>MAX_WINDOWS{return Err(invalid("window budget"));}
    println!("PREPARED format={:?} archive_files={} archive_volumes={} member_volumes={} member_blocks={} logical_bytes={} referenced_packed_bytes={} prepare_ms={:.3}",
        summary.format,summary.files,summary.volumes,volumes,blocks,logical,packed,prepare.as_secs_f64()*1000.);
    println!("READ_ONLY bytes_per_round={bytes} windows={windows} rounds={rounds} full_member={}",bytes==logical);
    let mut scratch=vec![0;MIB];
    let mut times=Vec::with_capacity(windows);
    for round in 1..=rounds{
        times.clear();
        let mut offset=0u64;
        let mut total=Duration::ZERO;
        while offset<bytes{
            let n=(bytes-offset).min(MIB as u64) as usize;
            let t=Instant::now();
            reader.read_into(offset,&mut scratch[..n])?;
            let elapsed=t.elapsed();
            black_box(&scratch[..n]);
            times.push(elapsed);
            total+=elapsed;
            offset+=n as u64;
        }
        times.sort_unstable();
        let rate=bytes as f64/MIB as f64/total.as_secs_f64().max(f64::MIN_POSITIVE);
        println!("ROUND {round} decoded_MiB_s={rate:.2} seconds={:.3} mean_ms={:.3} p95_ms={:.3} p99_ms={:.3} max_ms={:.3}",
            total.as_secs_f64(),total.as_secs_f64()*1000./windows as f64,
            percentile(&times,95),percentile(&times,99),times[windows-1].as_secs_f64()*1000.);
    }
    println!("PASS structural preparation and bounded format decoding; no independent original comparison.");
    println!("OS caches may be warm. Local archive reader only: no Dual, Controller RAM/SSD cache or console performance claim.");
    Ok(())
}
