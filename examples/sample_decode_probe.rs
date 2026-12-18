// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline sample decoding diagnostic for authorized ordinary archive data.
//! No extraction, persistent writes, installation or runtime integration.
//! Run the complete chunk_range_audit.py metadata check before this example.
use monkey_engine_core::decoder::{Codec,Decoder,Limits};
use std::{collections::BTreeSet,env,fs::File,io::{self,BufReader,Read,Seek,SeekFrom},
    path::Path,time::{Duration,Instant}};
const BLOCK:usize=262144;
fn check(ok:bool,msg:&str)->io::Result<()>{
    if ok{Ok(())}else{Err(io::Error::new(io::ErrorKind::InvalidData,msg))}
}
fn u64le(b:&[u8],i:usize)->u64{u64::from_le_bytes(b[i..i+8].try_into().unwrap())}
fn u32le(b:&[u8],i:usize)->u32{u32::from_le_bytes(b[i..i+4].try_into().unwrap())}
fn sample(index:&Path,count:u64,label:usize)->io::Result<()>{
    let start=Instant::now();
    let mut files=BufReader::new(File::open(index)?);
    let mut h=[0u8;128];files.read_exact(&mut h)?;
    check(&h[..8]==b"AMPRZPK1"&&u32le(&h,8)==1&&u32le(&h,12)==128&&h[16]==18,"unsupported index")?;
    let nf=u64le(&h,40);let nc=u64le(&h,48);let nv=u32le(&h,20)as u64;
    let fo=u64le(&h,56);let co=u64le(&h,64);let vo=u64le(&h,72);let so=u64le(&h,80);let sl=u64le(&h,88);
    let size=files.get_ref().metadata()?.len();
    check(size<=512*1024*1024&&nv<=4096&&nc<=u32::MAX as u64&&nf<=size/32,"index counts")?;
    check(fo==128&&co==fo+nf*32&&vo==co+nc*8&&so==vo+nv*8&&so.checked_add(sl)==Some(size),"table bounds")?;
    let mut chunks=BufReader::new(File::open(index)?);
    chunks.seek(SeekFrom::Start(vo))?;
    let mut sizes=Vec::new();
    for _ in 0..nv{let mut b=[0;8];chunks.read_exact(&mut b)?;let n=u64le(&b,0);
        check((64..=4294901760).contains(&n),"volume size")?;sizes.push(n);}
    chunks.seek(SeekFrom::Start(co))?;files.seek(SeekFrom::Start(fo))?;
    let mut selected=BTreeSet::new();
    if nc>0{
        let n=count.min(nc);let mut rng=0x9e3779b97f4a7c15u64;
        for i in 0..n{
            selected.insert(i*(nc-1)/n.saturating_sub(1).max(1));
            rng^=rng<<13;rng^=rng>>7;rng^=rng<<17;selected.insert(rng%nc);
        }
        selected.insert(0);selected.insert(nc-1);
    }
    let mut decoder=Decoder::new(Limits{max_input:BLOCK,max_output:BLOCK})
        .map_err(|e|io::Error::other(format!("decoder init: {e:?}")))?;
    let mut input=vec![0u8;BLOCK];let mut output=vec![0u8;BLOCK];
    let mut opened:Option<(usize,File)>=None;
    let(mut seq,mut raw,mut compressed,mut decoded_bytes,mut packed_bytes)=(0u64,0u64,0u64,0u64,0u64);
    let mut io_time=Duration::ZERO;let mut decode_time=Duration::ZERO;
    let(mut tails,mut edges)=(0u64,0u64);
    let mut rec=[0u8;32];let mut word=[0u8;8];
    let root=index.parent().ok_or_else(||io::Error::other("missing parent"))?;
    for _ in 0..nf{
        files.read_exact(&mut rec)?;
        let len=u64le(&rec,8);let blocks=len.div_ceil(BLOCK as u64);
        check(u32le(&rec,16)as u64==seq&&seq.checked_add(blocks).is_some_and(|x|x<=nc),"file chunk range")?;
        for j in 0..blocks{
            chunks.read_exact(&mut word)?;let w=u64le(&word,0);
            let off=w&0xffffffff;let vol=((w>>32)&0xfff)as usize;
            let stored=(((w>>44)&0x3ffff)+1)as usize;
            let code=w>>62;let decoded=(len-j*BLOCK as u64).min(BLOCK as u64)as usize;
            let vsize=*sizes.get(vol).ok_or_else(||io::Error::other("invalid volume"))?;
            check(off>=64&&off+stored as u64<=vsize,"chunk outside volume")?;
            check((code==0&&stored==decoded)||(code==1&&stored<decoded),"invalid chunk encoding")?;
            let edge=off==64||off+stored as u64==vsize;
            let tail=j+1==blocks&&decoded<BLOCK;
            if selected.contains(&seq)||edge||(tail&&tails<64)||(code==0&&raw<16)||(code==1&&compressed<16){
                let t=Instant::now();
                if opened.as_ref().is_none_or(|(v,_)|*v!=vol){
                    let mut f=File::open(root.join(format!("ampr_zstd-{vol:03}.pak")))?;
                    let mut vh=[0u8;64];f.read_exact(&mut vh)?;
                    check(f.metadata()?.len()==vsize&&&vh[..8]==b"AMPRZDT1"&&u32le(&vh,16)==vol as u32&&vh[24..40]==h[24..40],"volume identity")?;
                    opened=Some((vol,f));
                }
                let f=&mut opened.as_mut().unwrap().1;
                f.seek(SeekFrom::Start(off))?;f.read_exact(&mut input[..stored])?;
                io_time+=t.elapsed();
                let codec=if code==0{Codec::Raw}else{
                    check(stored>=5&&input[..4]==[0x28,0xb5,0x2f,0xfd]&&input[4]&4!=0,"missing ZSTD frame checksum")?;
                    Codec::Zstd
                };
                let t=Instant::now();
                decoder.decode_into(codec,&input[..stored],&mut output[..decoded])
                    .map_err(|e|io::Error::other(format!("chunk {seq}: {e:?}")))?;
                std::hint::black_box(&output[..decoded]);
                decode_time+=t.elapsed();
                raw+=u64::from(code==0);compressed+=u64::from(code==1);
                tails+=u64::from(tail);edges+=u64::from(edge);
                packed_bytes+=stored as u64;decoded_bytes+=decoded as u64;
            }
            seq+=1;
        }
    }
    check(seq==nc,"chunk count mismatch")?;
    let mib=decoded_bytes as f64/1048576.;
    println!("Dataset {label:03}: PASS samples={} raw={raw} zstd={compressed} edges={edges} tails={tails}",raw+compressed);
    println!("  packed_bytes={packed_bytes} decoded_bytes={decoded_bytes} read_s={:.3} decode_s={:.3} decode_MiB_s={:.2} total_s={:.3}",
        io_time.as_secs_f64(),decode_time.as_secs_f64(),mib/decode_time.as_secs_f64().max(f64::MIN_POSITIVE),start.elapsed().as_secs_f64());
    println!("  exact decoded lengths; ZSTD frame checksums checked by decoder; RAW content not independently verified; no extraction.");
    Ok(())
}
fn main(){
    let mut args=env::args_os().skip(1);
    let count=args.next().and_then(|v|v.to_str()?.parse::<u64>().ok()).filter(|n|(1..=10000).contains(n))
        .expect("usage: sample_decode_probe <samples per selection 1..10000> <index>...");
    let mut seen=false;let mut failed=false;
    for (i,p) in args.enumerate(){
        seen=true;
        if let Err(e)=sample(Path::new(&p),count,i+1){
            // Omit OS error text containing paths from public logs.
            eprintln!("Dataset {:03}: FAIL {:?} errno={:?}",i+1,e.kind(),e.raw_os_error());
            failed=true;
        }
    }
    if !seen||failed{std::process::exit(1);}
}
