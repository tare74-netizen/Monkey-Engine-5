// SPDX-License-Identifier: GPL-3.0-or-later
//! End-to-end host CLI checks with synthetic ordinary byte data only.
use std::{fs,path::{Path,PathBuf},process::{Command,Output},sync::atomic::{AtomicU64,Ordering}};
static NEXT:AtomicU64=AtomicU64::new(0);
struct Temp(PathBuf);
impl Temp{
    fn new()->Self{
        let p=std::env::temp_dir().join(format!("monkey-archive-cli-{}-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
            NEXT.fetch_add(1,Ordering::Relaxed)));
        fs::create_dir(&p).unwrap();Self(p)
    }
}
impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
fn cli()->Command{Command::new(env!("CARGO_BIN_EXE_monkey-mount-5"))}
fn success(out:Output)->String{
    assert!(out.status.success(),"{}",String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}
fn path_hash(name:&[u8])->u64{
    let h=name.iter().fold(14_695_981_039_346_656_037u64,|h,b|
        (h^u64::from(b.to_ascii_lowercase())).wrapping_mul(1_099_511_628_211));
    if h==0{1}else{h}
}
fn synthetic_archive(dir:&Path){
    use std::io::Write;
    let name=b"sample/data.bin";
    let raw=vec![42u8;262144];
    let tail=vec![17u8;8192];
    let mut encoder=zstd::stream::Encoder::new(Vec::new(),3).unwrap();
    encoder.include_checksum(true).unwrap();
    encoder.write_all(&tail).unwrap();
    let compressed=encoder.finish().unwrap();
    assert!(compressed.len()<tail.len());
    let archive_id=[7u8;16];
    let mut sizes=Vec::new();
    for (i,payload) in [raw.as_slice(),compressed.as_slice()].into_iter().enumerate(){
        let mut h=[0u8;64];h[..8].copy_from_slice(b"AMPRZDT1");
        for (at,value) in [(8,1u32),(12,64),(16,i as u32),(20,2)]{
            h[at..at+4].copy_from_slice(&value.to_le_bytes());
        }
        h[24..40].copy_from_slice(&archive_id);
        h[40..48].copy_from_slice(&(payload.len()as u64).to_le_bytes());
        let crc=crc32fast::hash(&h);
        h[60..64].copy_from_slice(&crc.to_le_bytes());
        let mut data=h.to_vec();data.extend_from_slice(payload);
        sizes.push(data.len()as u64);
        fs::write(dir.join(format!("ampr_zstd-{i:03}.pak")),data).unwrap();
    }
    let logical=(raw.len()+tail.len())as u64;
    let mut h=[0u8;128];h[..8].copy_from_slice(b"AMPRZPK1");
    h[8..12].copy_from_slice(&1u32.to_le_bytes());
    h[12..16].copy_from_slice(&128u32.to_le_bytes());
    h[16]=18;h[17]=3;h[20..24].copy_from_slice(&2u32.to_le_bytes());
    h[24..40].copy_from_slice(&archive_id);
    for (at,value) in [(40,1u64),(48,2),(56,128),(64,160),(72,176),(80,192),
        (88,name.len()as u64),(96,logical)]{
        h[at..at+8].copy_from_slice(&value.to_le_bytes());
    }
    let hash=name.iter().fold(14695981039346656037u64,|h,b|
        (h^u64::from(*b)).wrapping_mul(1099511628211));
    let mut record=[0u8;32];
    record[..8].copy_from_slice(&hash.to_le_bytes());
    record[8..16].copy_from_slice(&logical.to_le_bytes());
    record[24..26].copy_from_slice(&(name.len()as u16).to_le_bytes());
    let mut body=record.to_vec();
    let first=64u64|((raw.len()as u64-1)<<44);
    let second=64u64|(1u64<<32)|((compressed.len()as u64-1)<<44)|(1u64<<62);
    body.extend_from_slice(&first.to_le_bytes());
    body.extend_from_slice(&second.to_le_bytes());
    for size in sizes{body.extend_from_slice(&size.to_le_bytes());}
    body.extend_from_slice(name);
    let header_crc=crc32fast::hash(&h);
    h[112..116].copy_from_slice(&crc32fast::hash(&body).to_le_bytes());
    h[116..120].copy_from_slice(&header_crc.to_le_bytes());
    let mut bytes=h.to_vec();bytes.extend_from_slice(&body);
    fs::write(dir.join("ampr_zstd.index"),bytes).unwrap();
}

fn empty()->[u8;128]{
    let mut h=[0;128];h[..8].copy_from_slice(b"AMPRPAK4");
    for (i,n) in [(8,4u32),(12,128),(20,0x0102_0304),(60,48),(64,12),(68,32)]{
        h[i..i+4].copy_from_slice(&n.to_le_bytes());
    }
    for i in [72,80,88,96]{h[i..i+8].copy_from_slice(&128u64.to_le_bytes());}
    let crc=crc32fast::hash(&h);h[116..120].copy_from_slice(&crc.to_le_bytes());h
}
fn fixture(dir:&Path)->std::path::PathBuf{
    let name=b"/app0/ordinary.bin\0";
    let pack=b"volume.bin\0";
    let mut h=empty();
    let data=vec![42u8;16384];
    let packed=lz4_flex::block::compress(&data);
    let mut v=vec![0u8;8192];
    v[..8].copy_from_slice(b"AMPRDAT3");
    for (i,n) in [(8,3u32),(12,64),(20,2)]{v[i..i+4].copy_from_slice(&n.to_le_bytes());}
    v[40..48].copy_from_slice(&4096u64.to_le_bytes());
    v[48..56].copy_from_slice(&4096u64.to_le_bytes());
    let crc=crc32fast::hash(&v[..64]);
    v[56..60].copy_from_slice(&crc.to_le_bytes());
    v[4096..4096+packed.len()].copy_from_slice(&packed);
    fs::write(dir.join("volume.bin"),v).unwrap();
    h[40..48].copy_from_slice(&1u64.to_le_bytes());
    h[48..56].copy_from_slice(&1u64.to_le_bytes());
    h[56..60].copy_from_slice(&1u32.to_le_bytes());
    for (i,n) in [(72,128u64),(80,176),(88,188),(96,220),
        (104,(name.len()+pack.len())as u64)]{h[i..i+8].copy_from_slice(&n.to_le_bytes());}
    let mut r=[0u8;48];
    r[..8].copy_from_slice(&path_hash(&name[..name.len()-1]).to_le_bytes());
    r[8..16].copy_from_slice(&16384u64.to_le_bytes());
    r[28..32].copy_from_slice(&1u32.to_le_bytes());
    r[36..40].copy_from_slice(&((name.len()-1)as u32).to_le_bytes());
    r[40..44].copy_from_slice(&1u32.to_le_bytes());r[44]=14;
    let mut body=r.to_vec();
    body.extend_from_slice(&4096u64.to_le_bytes());
    let desc=(packed.len()as u32-1)|(1<<20)|(4<<22);
    body.extend_from_slice(&desc.to_le_bytes());
    let mut p=[0u8;32];
    p[..8].copy_from_slice(&4096u64.to_le_bytes());
    p[8..16].copy_from_slice(&8192u64.to_le_bytes());
    p[16..20].copy_from_slice(&(name.len()as u32).to_le_bytes());
    p[20..24].copy_from_slice(&((pack.len()-1)as u32).to_le_bytes());
    p[24..28].copy_from_slice(&2u32.to_le_bytes());
    p[28..32].copy_from_slice(&4096u32.to_le_bytes());
    body.extend_from_slice(&p);body.extend_from_slice(name);body.extend_from_slice(pack);
    h[112..116].copy_from_slice(&crc32fast::hash(&body).to_le_bytes());
    h[116..120].fill(0);
    let crc=crc32fast::hash(&h);h[116..120].copy_from_slice(&crc.to_le_bytes());
    let path=dir.join("manifest");let mut bytes=h.to_vec();bytes.extend_from_slice(&body);
    fs::write(&path,bytes).unwrap();path
}

#[test]
fn zstd_cli_audit_and_compare_preserve_inputs(){
    let t=Temp::new();synthetic_archive(&t.0);
    let original=t.0.join("original.bin");
    let mut expected=vec![42;262144];expected.extend_from_slice(&[17;8192]);
    fs::write(&original,&expected).unwrap();
    let paths=["ampr_zstd.index","ampr_zstd-000.pak","ampr_zstd-001.pak"];
    let snapshots=paths.map(|p|fs::read(t.0.join(p)).unwrap());
    let summary=success(cli().arg("prepare-check").arg(&t.0).output().unwrap());
    assert!(summary.contains("format=Zstd"));
    let audit=success(cli().arg("format-audit").arg(&t.0).arg("--decode").output().unwrap());
    assert!(audit.contains("raw_blocks=1 compressed_blocks=1"));
    assert!(audit.contains("decode_checked=true"));
    let report=success(cli().arg("member-compare").arg(&t.0).arg("sample/data.bin")
        .arg(&original).output().unwrap());
    assert!(report.contains("MATCH format=Zstd bytes=270336"));
    let batch=success(cli().arg("members-compare").arg(&t.0)
        .arg("sample/data.bin").arg(&original).arg("sample/data.bin").arg(&original)
        .output().unwrap());
    assert!(batch.contains("MATCH comparisons=2 total_bytes=540672"));
    expected[262144]^=1;fs::write(&original,&expected).unwrap();
    let bad=cli().arg("member-compare").arg(&t.0).arg("sample/data.bin").arg(&original)
        .output().unwrap();
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("262144"));
    for (p,s) in paths.iter().zip(snapshots.iter()){assert_eq!(&fs::read(t.0.join(p)).unwrap(),s);}
    assert_eq!(fs::read(&original).unwrap(),expected);
}
#[test]
fn lz4_cli_audit_and_compare_preserve_inputs(){
    let t=Temp::new();let index=fixture(&t.0);
    let original=t.0.join("original.bin");fs::write(&original,vec![42;16384]).unwrap();
    let index_bytes=fs::read(&index).unwrap();let volume=t.0.join("volume.bin");
    let volume_bytes=fs::read(&volume).unwrap();
    let audit=success(cli().arg("format-audit").arg(&index).arg("--decode").output().unwrap());
    assert!(audit.contains("format=Lz4"));assert!(audit.contains("decode_checked=true"));
    let batch=success(cli().arg("members-compare").arg(&index)
        .arg("ordinary.bin").arg(&original).arg("ORDINARY.BIN").arg(&original).output().unwrap());
    assert!(batch.contains("MATCH comparisons=2 total_bytes=32768"));
    let bad=cli().arg("members-compare").arg(&index).arg("ordinary.bin").arg(&original)
        .arg("missing.bin").arg(&original).output().unwrap();
    assert!(!bad.status.success());assert!(bad.stdout.is_empty());
    assert_eq!(fs::read(&index).unwrap(),index_bytes);
    assert_eq!(fs::read(&volume).unwrap(),volume_bytes);
    assert_eq!(fs::read(&original).unwrap(),vec![42;16384]);
}
#[test]
fn common_archive_cli_rejects_bad_inputs(){
    let t=Temp::new();let index=t.0.join("bad");fs::write(&index,b"not an archive").unwrap();
    let help=success(cli().arg("--help").output().unwrap());
    for name in ["format-audit","prepare-check","member-compare","members-compare"]{
        assert!(help.contains(name));
    }
    for command in ["format-audit","prepare-check"]{
        assert!(!cli().arg(command).arg(&index).output().unwrap().status.success());
    }
    assert!(!cli().arg("format-audit").arg(&index).arg("--unknown").output().unwrap().status.success());
    assert!(!cli().arg("members-compare").arg(&index).arg("incomplete").output().unwrap().status.success());
    assert_eq!(fs::read(&index).unwrap(),b"not an archive");
}
