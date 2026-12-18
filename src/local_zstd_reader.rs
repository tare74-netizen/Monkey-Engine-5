// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only host reader for ordinary local ZSTD, LZ4 and RAW blocks.
//! No cryptographic digests, no shared/persistent cache, no remote input.
//! Frame checksums detect accidental corruption, not content authenticity.
use crate::{decoder::{Codec,Decoder,Limits},integrity::{IntegritySpec,decode_checked},storage::{FileSource,ReadSource},multipart_source::MultipartSource};
use std::{io,path::{Path,PathBuf}};

#[derive(Debug,Clone,Copy)]
pub struct FrameRange {
    pub offset:u64,
    pub packed_len:usize,
    pub decoded_len:usize,
}
/// Ordinary local blocks. RAW and raw LZ4 have no embedded checksum;
/// require a caller-supplied CRC32 of the stored bytes. CRC32 is not authentication.
#[derive(Debug,Clone,Copy)]
pub enum LocalEncoding { Zstd, RawCrc32(u32), Lz4Crc32(u32), Lz4FrameCrc32(u32) }
#[derive(Debug,Clone,Copy)]
pub struct LocalBlock { pub range:FrameRange, pub encoding:LocalEncoding }
impl From<FrameRange> for LocalBlock{
    fn from(range:FrameRange)->Self{Self{range,encoding:LocalEncoding::Zstd}}
}
pub struct LocalZstdReader<S=FileSource> {
    source:S,
    decoder:Decoder,
    input:Vec<u8>,
    max_block:usize,
}
fn invalid(message:&str)->io::Error{io::Error::new(io::ErrorKind::InvalidData,message)}
impl LocalZstdReader {
    pub fn open(path:&Path,max_block:usize)->io::Result<Self>{
        Self::from_local_source(FileSource::open(path)?,max_block)
    }
}
impl LocalZstdReader<MultipartSource>{
    pub fn open_parts(paths:&[PathBuf],max_block:usize)->io::Result<Self>{
        Self::from_local_source(MultipartSource::open(paths)?,max_block)
    }
}
impl<S:ReadSource> LocalZstdReader<S>{
    fn from_local_source(source:S,max_block:usize)->io::Result<Self>{
        if !(1..=4*1024*1024).contains(&max_block){return Err(invalid("block limit"));}
        let decoder=Decoder::new(Limits{max_input:max_block,max_output:max_block})?;
        Ok(Self{source,decoder,input:vec![0;max_block],max_block})
    }
    /// Read a single ordinary ZSTD frame with a required frame checksum.
    /// No digest lookup, computation or content-addressed cache.
    /// Output is published only on successful decode.
    pub fn read(&mut self,range:FrameRange)->io::Result<Vec<u8>>{
        self.read_block(range.into())
    }
    /// Read an ordinary locally stored block with its appropriate corruption check.
    pub fn read_block(&mut self,block:LocalBlock)->io::Result<Vec<u8>>{
        let range=block.range;
        if range.packed_len==0||range.packed_len>self.max_block||
            range.decoded_len==0||range.decoded_len>self.max_block{
            return Err(invalid("block size"));
        }
        let bytes=&mut self.input[..range.packed_len];
        self.source.read_exact_at(range.offset,bytes)?;
        let (codec,crc,frame)=match block.encoding{
            LocalEncoding::Zstd=>(Codec::Zstd,None,true),
            LocalEncoding::RawCrc32(expected)=>(Codec::Raw,Some(expected),false),
            LocalEncoding::Lz4Crc32(expected)=>(Codec::Lz4Block,Some(expected),false),
            LocalEncoding::Lz4FrameCrc32(expected)=>(Codec::Lz4Frame,Some(expected),false),
        };
        let integrity=IntegritySpec::from_format_checks(codec,crc,frame,None)?;
        Ok(decode_checked(&mut self.decoder,codec,bytes,range.decoded_len,integrity)?)
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use std::{fs::{self,OpenOptions},io::Write,path::PathBuf,sync::atomic::{AtomicU64,Ordering}};
    static NEXT:AtomicU64=AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp{
        fn new(data:&[u8])->Self{
            let p=std::env::temp_dir().join(format!("monkey-local-zstd-{}-{}-{}",std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
                NEXT.fetch_add(1,Ordering::Relaxed)));
            let mut f=OpenOptions::new().create_new(true).write(true).open(&p).unwrap();
            f.write_all(data).unwrap();drop(f);Self(p)
        }
    }
    impl Drop for Temp{fn drop(&mut self){let _=fs::remove_file(&self.0);}}
    fn frame(data:&[u8],checksum:bool)->Vec<u8>{
        let mut encoder=zstd::stream::Encoder::new(Vec::new(),3).unwrap();
        encoder.include_checksum(checksum).unwrap();
        encoder.write_all(data).unwrap();encoder.finish().unwrap()
    }
    fn range(bytes:&[u8],len:usize)->FrameRange{FrameRange{offset:0,packed_len:bytes.len(),decoded_len:len}}
    #[test]fn local_read_and_offsets(){
        let a=vec![42;262144];let b=vec![17;12345];
        let f=frame(&a,true);let g=frame(&b,true);
        let mut data=f.clone();data.extend_from_slice(&g);
        let tmp=Temp::new(&data);let mut reader=LocalZstdReader::open(&tmp.0,262144).unwrap();
        assert_eq!(reader.read(range(&f,a.len())).unwrap(),a);
        assert_eq!(reader.read(FrameRange{offset:f.len()as u64,..range(&g,b.len())}).unwrap(),b);
        assert_eq!(reader.read(range(&f,a.len())).unwrap(),a);
    }
    #[test]fn damaged_checksum_and_wrong_size(){
        let raw=vec![7;4096];let good=frame(&raw,true);
        let mut bad=good.clone();*bad.last_mut().unwrap()^=1;
        let mut data=bad.clone();data.extend_from_slice(&good);
        let tmp=Temp::new(&data);let mut r=LocalZstdReader::open(&tmp.0,8192).unwrap();
        assert!(r.read(range(&bad,raw.len())).is_err());
        let next=FrameRange{offset:bad.len()as u64,..range(&good,raw.len())};
        assert!(r.read(FrameRange{decoded_len:raw.len()+1,..next}).is_err());
        assert_eq!(r.read(next).unwrap(),raw);
    }
    #[test]fn missing_checksum_and_multiple_frames(){
        let raw=vec![9;1024];
        let plain=frame(&raw,false);let tmp=Temp::new(&plain);
        let mut r=LocalZstdReader::open(&tmp.0,8192).unwrap();
        assert!(r.read(range(&plain,raw.len())).is_err());
        let mut two=frame(&raw,true);let one=two.clone();two.extend_from_slice(&one);
        let tmp=Temp::new(&two);let mut r=LocalZstdReader::open(&tmp.0,8192).unwrap();
        assert!(r.read(range(&two,raw.len()*2)).is_err());
    }
    #[test]fn ordinary_raw_and_lz4(){
        let raw=vec![21;4096];let packed=lz4_flex::block::compress(&raw);
        let mut data=raw.clone();data.extend_from_slice(&packed);
        let t=Temp::new(&data);let mut r=LocalZstdReader::open(&t.0,8192).unwrap();
        let a=LocalBlock{range:range(&raw,raw.len()),encoding:LocalEncoding::RawCrc32(crc32fast::hash(&raw))};
        let b=LocalBlock{range:FrameRange{offset:raw.len()as u64,..range(&packed,raw.len())},encoding:LocalEncoding::Lz4Crc32(crc32fast::hash(&packed))};
        assert_eq!(r.read_block(a).unwrap(),raw);
        assert_eq!(r.read_block(b).unwrap(),raw);
        assert!(r.read_block(LocalBlock{encoding:LocalEncoding::RawCrc32(crc32fast::hash(&raw)^1),..a}).is_err());
        assert!(r.read_block(LocalBlock{encoding:LocalEncoding::Lz4Crc32(crc32fast::hash(&packed)^1),..b}).is_err());
        assert!(r.read_block(LocalBlock{range:FrameRange{decoded_len:raw.len()+1,..b.range},..b}).is_err());
        assert_eq!(r.read_block(b).unwrap(),raw);
    }
    #[test]fn ordinary_lz4_frame_and_crc(){
        let raw=vec![21;4096];
        let mut encoder=lz4_flex::frame::FrameEncoder::new(Vec::new());
        encoder.write_all(&raw).unwrap();
        let packed=encoder.finish().unwrap();
        let t=Temp::new(&packed);
        let mut r=LocalZstdReader::open(&t.0,8192).unwrap();
        let block=LocalBlock{range:range(&packed,raw.len()),
            encoding:LocalEncoding::Lz4FrameCrc32(crc32fast::hash(&packed))};
        assert_eq!(r.read_block(block).unwrap(),raw);
        assert!(r.read_block(LocalBlock{
            encoding:LocalEncoding::Lz4FrameCrc32(crc32fast::hash(&packed)^1),..block}).is_err());
        assert!(r.read_block(LocalBlock{
            range:FrameRange{decoded_len:raw.len()+1,..block.range},..block}).is_err());
        assert_eq!(r.read_block(block).unwrap(),raw);
    }
    #[test]fn range_limits(){
        let raw=vec![9;1024];let f=frame(&raw,true);let tmp=Temp::new(&f);
        let mut r=LocalZstdReader::open(&tmp.0,8192).unwrap();let valid=range(&f,raw.len());
        assert!(r.read(FrameRange{offset:u64::MAX,..valid}).is_err());
        assert!(r.read(FrameRange{packed_len:f.len()+1,..valid}).is_err());
        assert!(r.read(FrameRange{packed_len:8193,..valid}).is_err());
        assert!(r.read(FrameRange{decoded_len:8193,..valid}).is_err());
        assert!(r.read(FrameRange{packed_len:f.len()-1,..valid}).is_err());
        assert_eq!(r.read(valid).unwrap(),raw);
    }
}
