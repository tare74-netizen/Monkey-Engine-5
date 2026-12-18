// SPDX-License-Identifier: GPL-3.0-or-later
//! Portable Linux/host CLI for ordinary data verification and synthetic workloads.
use monkey_engine_core::{controller::{Controller,Request},decoder::Codec,disk_cache::key,
    learning::LearningReport,settings::Settings,library_manager::Library,library_inventory::{Limits,Kind},format_probe,source_catalog::{SourceCatalog,SourceKind},storage::{MemorySource,FileSource,ReadSource}};
use std::{env,fs,io,path::Path,process::ExitCode,time::Instant};

fn invalid(s:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidInput,s)}
fn verify(path:&Path)->io::Result<()>{
    let mut f=FileSource::open(path)?;
    let bytes=f.len();
    let digest=f.sha256()?;
    let hex=digest.iter().map(|b|format!("{b:02x}")).collect::<String>();
    println!("SHA256 {hex}  bytes={bytes}");Ok(())
}
fn synthetic(rounds:usize)->io::Result<()>{
    if !(1..=1000).contains(&rounds){return Err(invalid("rounds must be 1..1000"));}
    let original:Vec<u8>=(0..65536).map(|i|((i*17+i/37)%251)as u8).collect();
    let packed=zstd::bulk::compress(&original,3)?;
    let request=Request{offset:0,packed_len:packed.len(),decoded_len:original.len(),codec:Codec::Zstd,
        packed_sha256:key(&packed),decoded_sha256:key(&original)};
    let settings=Settings::default();
    let mut sources=SourceCatalog::new(1);
    sources.register("synthetic".into(),SourceKind::Local,MemorySource(&packed))?;
    let mut c=Controller::new(settings,sources,None).map_err(io::Error::other)?;
    let requests=vec![request;16];
    let start=Instant::now();
    for _ in 0..rounds{
        let out=c.read_batch("synthetic",&requests,false).map_err(io::Error::other)?;
        if !out.iter().all(|b|b.as_slice()==original.as_slice()){
            return Err(io::Error::other("output verification failed"));
        }
    }
    let elapsed=start.elapsed().as_secs_f64();
    let mib=(rounds*requests.len()*original.len()) as f64/(1024.0*1024.0);
    println!("OK batches={rounds} blocks={} decoded={mib:.2} MiB elapsed={elapsed:.4}s throughput={:.2} MiB/s",
        rounds*requests.len(),mib/elapsed.max(f64::MIN_POSITIVE));
    println!("active workers={} stats={:?}",c.active_workers(),c.stats());
    println!("Synthetic host workload, no disk/network or console performance claim.");
    Ok(())
}
fn archive_check(path:&Path,decoded_len:usize)->io::Result<()>{
    let mut library=Library::open(vec![path.to_path_buf()],Limits{max_depth:0,max_entries:1})?;
    library.select(path)?;
    let data=library.decode_selected(decoded_len)?;
    println!("OK standard archive header={:?} decoded_bytes={}",library.inspect_selected()?,data.len());
    println!("Read-only size/decode validation, not content authentication.");
    Ok(())
}
/// Compare two ordinary, stable files byte for byte. Both paths are read-only,
/// including OS-mounted external filesystems. This does not combine sources.
fn compare_files(a:&Path,b:&Path)->io::Result<()>{
    let mut a=FileSource::open(a)?;
    let mut b=FileSource::open(b)?;
    let length=a.len();
    if length!=b.len(){return Err(invalid("file lengths differ"));}
    let mut left=vec![0;1024*1024];let mut right=vec![0;1024*1024];
    let mut offset=0u64;let start=Instant::now();
    while offset<length{
        let n=(length-offset).min(left.len()as u64)as usize;
        monkey_engine_core::storage::read_file_pair(&mut a,offset,&mut left[..n],
            &mut b,offset,&mut right[..n])?;
        if left[..n]!=right[..n]{
            let i=left[..n].iter().zip(&right[..n]).position(|(x,y)|x!=y).unwrap();
            return Err(io::Error::new(io::ErrorKind::InvalidData,format!("files differ at byte {}",offset+i as u64)));
        }
        offset+=n as u64;
    }
    a.validate_length()?;
    b.validate_length()?;
    println!("MATCH bytes={length} seconds={:.3}",start.elapsed().as_secs_f64());
    Ok(())
}
fn library_list(path:&Path)->io::Result<()>{
    let library=Library::open(vec![path.to_path_buf()],Limits{max_depth:5,max_entries:100000})?;
    let snapshot=library.snapshot();
    for item in &snapshot.items{
        if matches!(item.kind,Kind::ZstdCandidate|Kind::Lz4Candidate){
            let h=format_probe::inspect(&item.path);
            println!("{:?} bytes={} header={h:?}",item.path,item.bytes.unwrap_or(0));
        }
    }
    let summary=library.summary();
    println!("files={} directories={} file_bytes={} complete={}",summary.files,
        summary.directories,summary.file_bytes,summary.complete);
    println!("visited={} errors={} truncated={}",snapshot.visited,snapshot.errors,snapshot.truncated);
    if snapshot.errors>0||snapshot.truncated{return Err(io::Error::other("inventory incomplete"));}
    Ok(())
}
fn library_groups(path:&Path)->io::Result<()>{
    use monkey_engine_core::library_inventory::ContentGroup;
    let library=Library::open(vec![path.to_path_buf()],Limits{max_depth:5,max_entries:100000})?;
    let mut unknown=0usize;
    for (item,group) in library.classified_items(){
        if group==ContentGroup::Unknown{unknown+=1;}
        if group!=ContentGroup::Other{
            println!("group={group:?} path={:?}",item.path);
        }
    }
    let complete=library.summary().complete&&unknown==0;
    println!("complete={complete} unknown={unknown}");
    if !complete{return Err(io::Error::other("classification incomplete"));}
    Ok(())
}
fn envelope_check(path:&Path)->io::Result<()>{
    let e=monkey_engine_core::archive_envelope::inspect(path)?;
    println!("OK AMPRZPK1 envelope: files={} chunks={} volumes={} logical_bytes={} packed_bytes={}",
        e.files,e.chunks,e.volumes.len(),e.logical_bytes,e.packed_bytes);
    println!("Index CRCs and volume headers checked. File/chunk records and payloads not verified.");
    Ok(())
}
fn file_records_check(path:&Path)->io::Result<()>{
    let a=monkey_engine_core::archive_envelope::inspect_file_records(path)?;
    println!("OK file records: files={} empty_files={} max_depth={} logical_bytes={}",
        a.files,a.empty_files,a.max_directory_depth,a.logical_bytes);
    println!("Physical chunk records and payloads not verified.");
    Ok(())
}
fn chunk_check(path:&Path,decode:bool)->io::Result<()>{
    let a=monkey_engine_core::archive_envelope::audit_chunks(path,decode)?;
    println!("OK raw={} zstd={} packed_bytes={} logical_bytes={} decode_checked={}",
        a.raw_chunks,a.zstd_chunks,a.packed_bytes,a.logical_bytes,a.decode_checked);
    println!("RAW payloads have no checksum; this does not authenticate archive contents.");
    Ok(())
}
fn archive_compare(a:&Path,b:&Path)->io::Result<()>{
    if !monkey_engine_core::archive_envelope::compare_copies(a,b)?{
        return Err(io::Error::new(io::ErrorKind::InvalidData,"archive copies differ"));
    }
    println!("MATCH index and volumes byte for byte; no runtime source selection.");
    Ok(())
}
fn lz4_manifest_check(path:&Path)->io::Result<()>{
    let s=monkey_engine_core::lz4_manifest_audit::inspect(path)?;
    println!("OK AMPRPAK4 metadata: files={} chunks={} packs={} packed_files={} loose_files={} logical_bytes={} declared_payload_bytes={}",
        s.files,s.chunks,s.packs,s.packed_files,s.loose_files,s.logical_bytes,s.declared_payload_bytes);
    println!("Block range: {:?}..{:?}; names, actual volumes and payloads not verified.",
        s.min_block_bytes,s.max_block_bytes);
    Ok(())
}
fn lz4_volume_check(path:&Path,decode:bool)->io::Result<()>{
    let (s,a)=monkey_engine_core::lz4_manifest_audit::audit(path,decode)?;
    println!("OK AMPRPAK4/AMPRDAT3: files={} volumes={} raw_blocks={} lz4_blocks={} stored_bytes={} decoded_bytes={} decode_checked={}",
        s.files,a.volumes_checked,a.raw_blocks,a.lz4_blocks,a.stored_bytes,a.decoded_bytes,a.decode_checked);
    Ok(())
}
fn format_audit(path:&Path,decode:bool)->io::Result<()>{
    use monkey_engine_core::offline_archive::{audit_archive,AuditMode};
    let start=Instant::now();
    let report=audit_archive(path,if decode{AuditMode::Decode}else{AuditMode::Structure})?;
    let s=report.summary;
    println!("OK format={:?} files={} chunks={} volumes={} index_bytes={} logical_bytes={}",
        s.format,s.files,s.chunks,s.volumes,s.index_bytes,s.logical_bytes);
    println!("raw_blocks={} compressed_blocks={} referenced_stored_bytes={} referenced_logical_bytes={} loose_files_unchecked={} decode_checked={} elapsed_ms={:.3}",
        report.raw_blocks,report.compressed_blocks,report.referenced_stored_bytes,
        report.referenced_logical_bytes,report.loose_files,report.decode_checked,
        start.elapsed().as_secs_f64()*1000.0);
    println!("Read-only validation; no claim of authenticated payloads or loose-file verification.");
    Ok(())
}
fn prepare_check(path:&Path)->io::Result<()>{
    let start=Instant::now();
    let archive=monkey_engine_core::offline_archive::PreparedArchive::open(path)?;
    let s=archive.summary();
    println!("OK prepared format={:?} files={} chunks={} volumes={} index_bytes={} logical_bytes={} preparation_ms={:.3}",
        s.format,s.files,s.chunks,s.volumes,s.index_bytes,s.logical_bytes,start.elapsed().as_secs_f64()*1000.0);
    println!("Structural metadata validation only; not a payload identity check.");
    Ok(())
}
fn member_compare(index:&Path,member:&str,original:&Path,loose:Option<&Path>)->io::Result<()>{
    use monkey_engine_core::offline_archive::{PreparedArchive,compare_member};
    let start=Instant::now();
    let archive=PreparedArchive::open(index)?;
    let prepare_ms=start.elapsed().as_secs_f64()*1000.0;
    let mut reader=archive.open_member(member,loose)?;
    let r=compare_member(&mut reader,original,1024*1024)?;
    let mib_s=r.bytes as f64/(1024.0*1024.0)/(r.elapsed_us.max(1)as f64/1_000_000.0);
    println!("MATCH format={:?} bytes={} windows={} preparation_ms={prepare_ms:.3} compare_ms={:.3} effective_mib_s={mib_s:.2}",
        reader.format(),r.bytes,r.windows,r.elapsed_us as f64/1000.0);
    println!("Read-only comparison with supplied original; rate includes decoding and comparison.");
    Ok(())
}
fn members_compare(args:&[std::ffi::OsString])->io::Result<()>{
    use monkey_engine_core::offline_archive::compare_members;
    let members=args[2..].as_chunks::<2>().0.iter().map(|p|{
        let name=p[0].to_str().ok_or_else(||invalid("invalid member name"))?;
        Ok((name,Path::new(&p[1])))
    }).collect::<io::Result<Vec<_>>>()?;
    let start=Instant::now();
    let reports=compare_members(Path::new(&args[1]),&members,1024*1024)?;
    let mut bytes=0u128;
    for (i,r) in reports.iter().enumerate(){
        println!("MATCH item={} bytes={} windows={} compare_ms={:.3}",
            i+1,r.bytes,r.windows,r.elapsed_us as f64/1000.0);
        bytes+=u128::from(r.bytes);
    }
    println!("MATCH comparisons={} total_bytes={bytes} total_ms={:.3}",
        reports.len(),start.elapsed().as_secs_f64()*1000.0);
    Ok(())
}
fn member_map(args:&[std::ffi::OsString])->io::Result<()>{
    use monkey_engine_core::{offline_archive::PreparedArchive,prepared_file::FileManifest,inventory::parse_key};
    const RECORDS:usize=65536;
    let name=args[2].to_str().ok_or_else(||invalid("invalid member name"))?;
    let expected=args[4].to_str().and_then(parse_key).ok_or_else(||invalid("volume SHA256: 64 lowercase hex"))?;
    let (volume,layout)=PreparedArchive::open(Path::new(&args[1]))?.member_layout(name,RECORDS)?;
    let settings=Settings::default();
    let manifest=FileManifest::from_reference(&volume,Path::new(&args[3]),expected,&layout,settings,RECORDS)
        .map_err(io::Error::other)?;
    let digest=manifest.create(Path::new(&args[5]),settings,RECORDS).map_err(io::Error::other)?;
    let hex:String=digest.iter().map(|b|format!("{b:02x}")).collect();
    println!("OK volume={} blocks={} map_sha256={hex}",volume.display(),manifest.blocks.len());
    Ok(())
}
fn usage(){
    println!("Monkey Mount {} — independent Monkey Engine (portable host CLI)\n  --version\n  self-check\n  bench [rounds]\n  verify <file>\n  compare-files <first> <second>\n  library-list <directory>\n  library-groups <directory>\n  archive-check <file> <decoded-bytes>\n  format-audit <index-or-directory> [--decode]\n  prepare-check <index-or-directory>\n  member-compare <index-or-directory> <member> <original> [explicit-loose-file]\n  members-compare <index-or-directory> <member> <original> [<member> <original> ...]\n  envelope-check <index-or-directory>\n  lz4-manifest-check <index-file>\n  lz4-volume-check <index-file>\n  lz4-payload-audit <index-file>\n  file-records-check <index-or-directory>\n  chunk-check <index-or-directory>\n  payload-audit <index-or-directory>\n  archive-compare <first> <second>\n  member-map <index-or-directory> <member> <original> <volume-sha256> <new-map>\n  settings-init <file>\n  settings-show <file>\n  learning-show <report>\n  learning-combine <first> <second> <new-report>",monkey_engine_core::product_version());
}
fn run()->io::Result<()>{
    let args:Vec<_>=env::args_os().skip(1).collect();
    let command=args.first().and_then(|a|a.to_str()).unwrap_or("help");
    match (command,args.len()){
        ("help"|"--help"|"-h",0|1)=>{usage();Ok(())}
        ("--version"|"-V"|"version",1)=>{println!("Monkey Mount {} (Monkey Engine crate {})",monkey_engine_core::product_version(),env!("CARGO_PKG_VERSION"));Ok(())}
        ("self-check",1)=>synthetic(1),
        ("bench",1)=>synthetic(100),
        ("bench",2)=>synthetic(args[1].to_str().and_then(|a|a.parse().ok()).ok_or_else(||invalid("invalid rounds"))?),
        ("verify",2)=>verify(Path::new(&args[1])),
        ("compare-files",3)=>compare_files(Path::new(&args[1]),Path::new(&args[2])),
        ("library-list",2)=>library_list(Path::new(&args[1])),
        ("library-groups",2)=>library_groups(Path::new(&args[1])),
        ("archive-check",3)=>archive_check(Path::new(&args[1]),
            args[2].to_str().and_then(|a|a.parse().ok()).ok_or_else(||invalid("invalid decoded size"))?),
        ("format-audit",2)=>format_audit(Path::new(&args[1]),false),
        ("format-audit",3) if args[2].to_str()==Some("--decode")=>format_audit(Path::new(&args[1]),true),
        ("prepare-check",2)=>prepare_check(Path::new(&args[1])),
        ("member-compare",4|5)=>member_compare(Path::new(&args[1]),
            args[2].to_str().ok_or_else(||invalid("invalid member name"))?,
            Path::new(&args[3]),args.get(4).map(Path::new)),
        ("members-compare",n) if (4..=8194).contains(&n)&&n%2==0=>members_compare(&args),
        ("envelope-check",2)=>envelope_check(Path::new(&args[1])),
        ("lz4-manifest-check",2)=>lz4_manifest_check(Path::new(&args[1])),
        ("lz4-volume-check",2)=>lz4_volume_check(Path::new(&args[1]),false),
        ("lz4-payload-audit",2)=>lz4_volume_check(Path::new(&args[1]),true),
        ("file-records-check",2)=>file_records_check(Path::new(&args[1])),
        ("chunk-check",2)=>chunk_check(Path::new(&args[1]),false),
        ("payload-audit",2)=>chunk_check(Path::new(&args[1]),true),
        ("archive-compare",3)=>archive_compare(Path::new(&args[1]),Path::new(&args[2])),
        ("member-map",6)=>member_map(&args),
        ("settings-init",2)=>{
            let p=Path::new(&args[1]);
            Settings::default().create(p)?;println!("Created settings with persistent writes disabled.");Ok(())
        }
        ("learning-combine",4)=>{
            let first_path=Path::new(&args[1]);
            let second_path=Path::new(&args[2]);
            if fs::canonicalize(first_path)?==fs::canonicalize(second_path)?{
                return Err(invalid("independent reports required; input paths resolve to the same file"));
            }
            let first=LearningReport::load_snapshot(first_path)?;
            let second=LearningReport::load_snapshot(second_path)?;
            let report=first.combine_intervals(second)?;
            report.save_snapshot(Path::new(&args[3]))?;
            println!("Combined independent intervals; entry counts summed, not deduplicated.");
            Ok(())
        }
        ("learning-show",2)=>{
            let report=LearningReport::load_snapshot(Path::new(&args[1]))?;
            println!("{report:#?}");
            if report.reads>0{
                println!("average_wait_us={:.2} slow_read_percent={:.2}",
                    report.total_wait_us as f64/report.reads as f64,
                    100.0*report.slow_reads as f64/report.reads as f64);
            }
            Ok(())
        }
        ("settings-show",2)=>{println!("{:#?}",Settings::load(Path::new(&args[1]))?);Ok(())}
        _=>{usage();Err(invalid("invalid command"))}
    }
}
fn main()->ExitCode{
    match run(){Ok(())=>ExitCode::SUCCESS,Err(e)=>{eprintln!("Monkey Engine: {e}");ExitCode::FAILURE}}
}
