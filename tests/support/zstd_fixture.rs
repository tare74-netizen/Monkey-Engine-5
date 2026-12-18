// SPDX-License-Identifier: GPL-3.0-or-later
use std::{fs,path::{Path,PathBuf}};
pub const BLOCK:usize=262144;
pub fn put32(b:&mut[u8],at:usize,v:u32){b[at..at+4].copy_from_slice(&v.to_le_bytes())}
pub fn put64(b:&mut[u8],at:usize,v:u64){b[at..at+8].copy_from_slice(&v.to_le_bytes())}
pub fn fnv(n:&[u8])->u64{n.iter().fold(14695981039346656037u64,|h,b|
    (h^u64::from(b.to_ascii_lowercase())).wrapping_mul(1099511628211))}

/// One member of two blocks: a raw block followed by a compressed one.
pub fn zstd_fixture(dir:&Path)->(PathBuf,Vec<u8>){
    let original:Vec<u8>=(0..BLOCK).map(|i|(i%251)as u8).chain(std::iter::repeat_n(9,5000)).collect();
    let mut c=zstd::bulk::Compressor::new(3).unwrap();
    c.include_checksum(true).unwrap();
    let packed=c.compress(&original[BLOCK..]).unwrap();
    let id=[7u8;16];
    let mut v=vec![0u8;64];
    v[..8].copy_from_slice(b"AMPRZDT1");
    put32(&mut v,8,1);put32(&mut v,12,64);put32(&mut v,20,1);
    v[24..40].copy_from_slice(&id);put64(&mut v,40,(BLOCK+packed.len())as u64);
    let crc=crc32fast::hash(&v);put32(&mut v,60,crc);
    v.extend_from_slice(&original[..BLOCK]);v.extend_from_slice(&packed);
    fs::write(dir.join("ampr_zstd-000.pak"),&v).unwrap();

    let name=b"a/b.bin";
    let mut body=vec![0u8;32];
    put64(&mut body,0,fnv(name));put64(&mut body,8,original.len()as u64);
    body[24..26].copy_from_slice(&(name.len()as u16).to_le_bytes());
    body.extend_from_slice(&(64u64|((BLOCK as u64-1)<<44)).to_le_bytes());
    body.extend_from_slice(&((64+BLOCK)as u64|((packed.len()as u64-1)<<44)|(1<<62)).to_le_bytes());
    body.extend_from_slice(&((64+BLOCK+packed.len())as u64).to_le_bytes());
    body.extend_from_slice(name);
    let mut h=vec![0u8;128];
    h[..8].copy_from_slice(b"AMPRZPK1");put32(&mut h,8,1);put32(&mut h,12,128);
    h[16]=18;h[17]=3;put32(&mut h,20,1);h[24..40].copy_from_slice(&id);
    for (at,n) in [(40,1),(48,2),(56,128),(64,160),(72,176),(80,184),(88,name.len()),(96,original.len())]{
        put64(&mut h,at,n as u64);
    }
    let header_crc=crc32fast::hash(&h);
    put32(&mut h,112,crc32fast::hash(&body));put32(&mut h,116,header_crc);
    h.extend_from_slice(&body);
    let index=dir.join("ampr_zstd.index");
    fs::write(&index,h).unwrap();
    (index,original)
}
