// SPDX-License-Identifier: GPL-3.0-or-later
//! Independent bounded block decoder for ordinary data.
//! Zstd input may contain concatenated complete frames; raw LZ4 blocks
//! and standard LZ4 frames are distinct codecs.
//! Exact aggregate output size is enforced. Content identity requires an external digest.
//! No platform-specific calls or archive-format assumptions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec { Raw, Zstd, Lz4Block, Lz4Frame }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError { Limit, InvalidData, SizeMismatch, Initialization }
impl std::fmt::Display for DecodeError{
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{
        f.write_str(match self{
            Self::Limit=>"decoder byte limit exceeded",
            Self::InvalidData=>"invalid compressed data",
            Self::SizeMismatch=>"decoded size does not match expected size",
            Self::Initialization=>"decoder initialization failed",
        })
    }
}
impl std::error::Error for DecodeError{}
impl From<DecodeError> for std::io::Error{
    fn from(error:DecodeError)->Self{
        use std::io::ErrorKind;
        let kind=match error{
            DecodeError::Limit=>ErrorKind::InvalidInput,
            DecodeError::InvalidData|DecodeError::SizeMismatch=>ErrorKind::InvalidData,
            DecodeError::Initialization=>ErrorKind::Other,
        };
        Self::new(kind,error)
    }
}
#[derive(Debug, Clone, Copy)]
pub struct Limits { pub max_input: usize, pub max_output: usize }
pub struct Decoder {
    limits: Limits,
    zstd: zstd::bulk::Decompressor<'static>,
}
impl Decoder {
    pub fn new(limits: Limits) -> Result<Self, DecodeError> {
        let zstd = zstd::bulk::Decompressor::new().map_err(|_| DecodeError::Initialization)?;
        Ok(Self { limits, zstd })
    }
    /// Strict validation of a single checksum-bearing standard ZSTD frame.
    /// This does not authenticate content. Callers must bound output size.
    pub fn check_zstd_frame(input:&[u8])->Result<(),DecodeError>{
        if input.len()<9||input[..4]!=[0x28,0xb5,0x2f,0xfd]||input[4]&4==0{
            return Err(DecodeError::InvalidData);
        }
        let size=zstd::zstd_safe::find_frame_compressed_size(input)
            .map_err(|_|DecodeError::InvalidData)?;
        if size!=input.len(){return Err(DecodeError::InvalidData);}
        Ok(())
    }
    /// Standard LZ4 frame container, distinct from raw LZ4 blocks.
    /// Caller supplies the expected decoded size. No extra content digest.
    /// The frame library validates any checksums present in the input.
    pub fn decode_lz4_frame_into(&mut self,input:&[u8],out:&mut[u8])->Result<(),DecodeError>{
        use std::io::Read;
        if input.len()>self.limits.max_input||out.len()>self.limits.max_output{
            return Err(DecodeError::Limit);
        }
        if !input.starts_with(&[4,0x22,0x4d,0x18]){return Err(DecodeError::InvalidData);}
        let mut reader=lz4_flex::frame::FrameDecoder::new(input);
        reader.read_exact(out).map_err(|e|if e.kind()==std::io::ErrorKind::UnexpectedEof{
            DecodeError::SizeMismatch
        }else{DecodeError::InvalidData})?;
        let mut extra=[0u8;1];
        if reader.read(&mut extra).map_err(|_|DecodeError::InvalidData)?!=0{
            return Err(DecodeError::SizeMismatch);
        }
        Ok(())
    }
    /// One dispatch path for ordinary standard compressed files.
    /// Identify the actual input buffer, not an earlier filesystem probe.
    pub fn decode_standard_into(&mut self,input:&[u8],out:&mut[u8])->Result<(),DecodeError>{
        let codec=Self::standard_codec(input)?;
        self.decode_into(codec,input,out)
    }
    fn standard_codec(input:&[u8])->Result<Codec,DecodeError>{
        use crate::format_probe::{identify,Header};
        match identify(input){
            Header::ZstdFrame=>Ok(Codec::Zstd),
            Header::Lz4Frame=>Ok(Codec::Lz4Frame),
            Header::Unknown=>Err(DecodeError::InvalidData),
        }
    }
    pub(crate) fn check_lengths(&self,input:usize,output:usize)->Result<(),DecodeError>{
        if input>self.limits.max_input||output>self.limits.max_output{return Err(DecodeError::Limit);}
        Ok(())
    }
    /// Common owned-output API for bounded ordinary data decoding.
    /// Check limits before allocating the output. Errors never return partial bytes.
    pub fn decode_owned(&mut self,codec:Codec,input:&[u8],decoded_len:usize)->Result<Vec<u8>,DecodeError>{
        self.check_lengths(input.len(),decoded_len)?;
        if codec==Codec::Raw&&input.len()!=decoded_len{
            return Err(DecodeError::SizeMismatch);
        }
        let mut output=vec![0;decoded_len];
        self.decode_into(codec,input,&mut output)?;
        Ok(output)
    }
    /// Owned output for a standard compressed file with an expected size.
    pub fn decode_standard_owned(&mut self,input:&[u8],decoded_len:usize)->Result<Vec<u8>,DecodeError>{
        let codec=Self::standard_codec(input)?;
        self.decode_owned(codec,input,decoded_len)
    }
    /// The caller supplies the expected output length from a trusted source.
    /// This bounds application-owned output; decoder internals are separate.
    pub fn decode_into(&mut self, codec: Codec, input: &[u8], out: &mut [u8]) -> Result<(), DecodeError> {
        if input.len() > self.limits.max_input || out.len() > self.limits.max_output {
            return Err(DecodeError::Limit);
        }
        let written = match codec {
            Codec::Raw => {
                if input.len() != out.len() { return Err(DecodeError::SizeMismatch); }
                out.copy_from_slice(input); input.len()
            }
            Codec::Zstd => self.zstd.decompress_to_buffer(input, out)
                .map_err(|_| DecodeError::InvalidData)?,
            Codec::Lz4Block => lz4_flex::block::decompress_into(input, out)
                .map_err(|_| DecodeError::InvalidData)?,
            Codec::Lz4Frame => return self.decode_lz4_frame_into(input,out),
        };
        if written != out.len() { return Err(DecodeError::SizeMismatch); }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn decoder() -> Decoder { Decoder::new(Limits { max_input: 8192, max_output: 8192 }).unwrap() }
    #[test] fn roundtrip_raw() {
        let mut d = decoder(); let mut out = [0; 3];
        d.decode_into(Codec::Raw, b"abc", &mut out).unwrap();
        assert_eq!(&out, b"abc");
    }
    #[test] fn zstd_and_reused_context() {
        let mut d = decoder();
        for level in [1, 3, 22] {
            let input = vec![level as u8; 4096];
            let encoded = zstd::bulk::compress(&input, level).unwrap();
            let mut out = vec![0; input.len()];
            d.decode_into(Codec::Zstd, &encoded, &mut out).unwrap();
            assert_eq!(out, input);
        }
    }
    #[test] fn concatenated_zstd_frames() {
        let mut encoded = zstd::bulk::compress(b"abc", 1).unwrap();
        encoded.extend(zstd::bulk::compress(b"def", 1).unwrap());
        let mut out = [0; 6];
        decoder().decode_into(Codec::Zstd, &encoded, &mut out).unwrap();
        assert_eq!(&out, b"abcdef");
        assert!(decoder().decode_into(Codec::Zstd, &encoded, &mut [0;3]).is_err());
    }
    #[test] fn lz4_roundtrip() {
        let input = b"ordinary test data ordinary test data";
        let encoded = lz4_flex::block::compress(input);
        let mut out = vec![0; input.len()];
        decoder().decode_into(Codec::Lz4Block, &encoded, &mut out).unwrap();
        assert_eq!(out.as_slice(), input);
    }
    #[test] fn standard_lz4_frame(){
        use std::io::Write;
        let raw=b"ordinary frame data ordinary frame data";
        let mut e=lz4_flex::frame::FrameEncoder::new(Vec::new());
        e.write_all(raw).unwrap();let input=e.finish().unwrap();
        let mut d=decoder();let mut out=vec![0;raw.len()];
        d.decode_lz4_frame_into(&input,&mut out).unwrap();assert_eq!(out.as_slice(),raw);
        out.fill(0);
        d.decode_into(Codec::Lz4Frame,&input,&mut out).unwrap();
        assert_eq!(out.as_slice(),raw);
        out.fill(0);
        d.decode_standard_into(&input,&mut out).unwrap();
        assert_eq!(out.as_slice(),raw);
        assert!(d.decode_lz4_frame_into(&input,&mut out[..raw.len()-1]).is_err());
        assert!(d.decode_lz4_frame_into(&input,&mut vec![0;raw.len()+1]).is_err());
        assert!(d.decode_lz4_frame_into(b"bad",&mut out).is_err());
        assert_eq!(d.decode_lz4_frame_into(&input,&mut vec![0;8193]),Err(DecodeError::Limit));
    }
    #[test] fn strict_zstd_frame_contract(){
        use std::io::Write;
        let mut encoder=zstd::stream::Encoder::new(Vec::new(),3).unwrap();
        encoder.include_checksum(true).unwrap();
        encoder.write_all(b"ordinary test data").unwrap();
        let data=encoder.finish().unwrap();
        assert!(Decoder::check_zstd_frame(&data).is_ok());
        let mut trailing=data.clone();trailing.push(0);
        assert!(Decoder::check_zstd_frame(&trailing).is_err());
        let mut two=data.clone();two.extend_from_slice(&data);
        assert!(Decoder::check_zstd_frame(&two).is_err());
        assert!(Decoder::check_zstd_frame(&data[..data.len()-1]).is_err());
        assert!(Decoder::check_zstd_frame(&zstd::bulk::compress(b"test",3).unwrap()).is_err());
    }
    #[test] fn output_limit() {
        let mut d = Decoder::new(Limits { max_input: 10, max_output: 2 }).unwrap();
        assert_eq!(d.decode_into(Codec::Raw, b"abc", &mut [0;3]), Err(DecodeError::Limit));
    }
    #[test] fn io_error_preserves_decode_cause(){
        use std::io::{Error,ErrorKind};
        for (cause,kind) in [(DecodeError::Limit,ErrorKind::InvalidInput),
            (DecodeError::InvalidData,ErrorKind::InvalidData),
            (DecodeError::SizeMismatch,ErrorKind::InvalidData),
            (DecodeError::Initialization,ErrorKind::Other)]{
            let error=Error::from(cause);
            assert_eq!(error.kind(),kind);
            assert_eq!(error.get_ref().unwrap().downcast_ref::<DecodeError>(),Some(&cause));
        }
    }
    #[test] fn owned_output_uses_common_codec_and_limits(){
        let mut d=decoder();
        let data=b"ordinary sample";
        assert_eq!(d.decode_owned(Codec::Raw,data,data.len()).unwrap(),data);
        assert_eq!(d.decode_owned(Codec::Raw,data,usize::MAX),Err(DecodeError::Limit));
        assert_eq!(d.decode_owned(Codec::Raw,data,1),Err(DecodeError::SizeMismatch));
        let z=zstd::bulk::compress(data,3).unwrap();
        assert_eq!(d.decode_standard_owned(&z,data.len()).unwrap(),data);
        assert_eq!(d.decode_standard_owned(&z,usize::MAX),Err(DecodeError::Limit));
        assert_eq!(d.decode_standard_owned(b"unknown",1),Err(DecodeError::InvalidData));
        use std::io::Write;
        let mut e=lz4_flex::frame::FrameEncoder::new(Vec::new());
        e.write_all(data).unwrap();
        assert_eq!(d.decode_standard_owned(&e.finish().unwrap(),data.len()).unwrap(),data);
    }
    #[test] fn error_descriptions(){
        assert_eq!(DecodeError::Limit.to_string(),"decoder byte limit exceeded");
        assert_eq!(DecodeError::SizeMismatch.to_string(),"decoded size does not match expected size");
    }
    #[test] fn wrong_size_and_bad_frame() {
        let mut d = decoder();
        assert_eq!(d.decode_into(Codec::Raw, b"abc", &mut [0;2]), Err(DecodeError::SizeMismatch));
        assert!(d.decode_into(Codec::Zstd, b"invalid", &mut [0;8]).is_err());
    }
}
