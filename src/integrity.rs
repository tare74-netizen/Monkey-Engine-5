// SPDX-License-Identifier: GPL-3.0-or-later
//! System-side integrity checks for untrusted input and explicit audit output.
use crate::decoder::{Codec,Decoder,DecodeError};
/// Explicit corruption checks for ordinary local data. A CRC or embedded
/// frame checksum is not cryptographic identity and must not be used to
/// authorize replica substitution or populate digest-verified caches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackedCheck {
    Sha256(crate::disk_cache::Key),
    Crc32(u32),
    CheckedZstdFrame,
    Crc32AndCheckedZstdFrame(u32),
    Sha256AndCheckedZstdFrame(crate::disk_cache::Key),
}
/// A stored-byte or frame check is mandatory; the optional output digest
/// must come from an independent reference, never from the decoded result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntegritySpec {
    pub packed: PackedCheck,
    pub decoded_sha256: Option<crate::disk_cache::Key>,
}
impl IntegritySpec {
    /// Build a corruption-check specification from explicitly supplied
    /// ordinary file metadata. Missing CRC is not CRC zero. Frame checks
    /// apply only to ZSTD, and both checks are retained when supplied.
    pub fn from_format_checks(codec:Codec,crc32:Option<u32>,checked_zstd_frame:bool,
        decoded_sha256:Option<crate::disk_cache::Key>)->Result<Self,DecodeError>{
        if checked_zstd_frame&&codec!=Codec::Zstd{return Err(DecodeError::InvalidData);}
        let packed=match (crc32,checked_zstd_frame){
            (Some(crc),true)=>PackedCheck::Crc32AndCheckedZstdFrame(crc),
            (Some(crc),false)=>PackedCheck::Crc32(crc),
            (None,true)=>PackedCheck::CheckedZstdFrame,
            (None,false)=>return Err(DecodeError::InvalidData),
        };
        Ok(Self{packed,decoded_sha256})
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CheckedDecodeError { Integrity, Decode(DecodeError) }
impl From<DecodeError> for CheckedDecodeError{
    fn from(e:DecodeError)->Self{Self::Decode(e)}
}

pub(crate) fn verify_packed(codec:Codec,input:&[u8],integrity:IntegritySpec)->Result<(),CheckedDecodeError>{
        match integrity.packed {
            PackedCheck::Sha256(expected) => {
                if crate::disk_cache::key(input)!=expected {return Err(CheckedDecodeError::Integrity);}
            }
            PackedCheck::Crc32(expected) => {
                if crc32fast::hash(input)!=expected {return Err(CheckedDecodeError::Integrity);}
            }
            PackedCheck::CheckedZstdFrame => {
                if codec!=Codec::Zstd {return Err(DecodeError::InvalidData.into());}
                Decoder::check_zstd_frame(input)?;
            }
            PackedCheck::Crc32AndCheckedZstdFrame(expected) => {
                if codec!=Codec::Zstd {return Err(DecodeError::InvalidData.into());}
                if crc32fast::hash(input)!=expected {return Err(CheckedDecodeError::Integrity);}
                Decoder::check_zstd_frame(input)?;
            }
            PackedCheck::Sha256AndCheckedZstdFrame(expected) => {
                if codec!=Codec::Zstd {return Err(DecodeError::InvalidData.into());}
                if crate::disk_cache::key(input)!=expected {
                    return Err(CheckedDecodeError::Integrity);
                }
                Decoder::check_zstd_frame(input)?;
            }
        }
    Ok(())
}
pub(crate) fn verify_decoded(output:&[u8],integrity:IntegritySpec)->Result<(),CheckedDecodeError>{
    if integrity.decoded_sha256.is_some_and(|expected|crate::disk_cache::key(output)!=expected){
        return Err(CheckedDecodeError::Integrity);
    }
    Ok(())
}
/// Explicit local audit adapter. No integrity metadata enters the decoder.
pub fn decode_checked(decoder:&mut Decoder,codec:Codec,input:&[u8],decoded_len:usize,integrity:IntegritySpec)->Result<Vec<u8>,DecodeError>{
    decoder.check_lengths(input.len(),decoded_len)?;
    let map=|e|match e{CheckedDecodeError::Integrity=>DecodeError::InvalidData,CheckedDecodeError::Decode(e)=>e};
    verify_packed(codec,input,integrity).map_err(map)?;
    let output=decoder.decode_owned(codec,input,decoded_len)?;
    verify_decoded(&output,integrity).map_err(map)?;
    Ok(output)
}
#[cfg(test)]
mod tests{
    use super::*;
    use crate::decoder::Limits;
    fn decoder()->Decoder{Decoder::new(Limits{max_input:8192,max_output:8192}).unwrap()}
    #[test] fn checked_local_decode_preserves_checks_and_limits() {
        use crate::disk_cache::key;
        let raw=b"ordinary test content ordinary test content";
        let packed=lz4_flex::block::compress(raw);
        let spec=IntegritySpec{packed:PackedCheck::Crc32(crc32fast::hash(&packed)),
            decoded_sha256:Some(key(raw))};
        let mut d=decoder();
        assert_eq!(decode_checked(&mut d,Codec::Lz4Block,&packed,raw.len(),spec).unwrap(),raw);
        assert!(decode_checked(&mut d,Codec::Lz4Block,&packed,raw.len(),
            IntegritySpec{packed:PackedCheck::Crc32(crc32fast::hash(&packed)^1),..spec}).is_err());
        assert!(decode_checked(&mut d,Codec::Lz4Block,&packed,raw.len(),
            IntegritySpec{decoded_sha256:Some([0;32]),..spec}).is_err());
        assert_eq!(decode_checked(&mut d,Codec::Lz4Block,&packed,usize::MAX,spec),Err(DecodeError::Limit));
        let sha=IntegritySpec{packed:PackedCheck::Sha256(key(raw)),decoded_sha256:Some(key(raw))};
        assert_eq!(decode_checked(&mut d,Codec::Raw,raw,raw.len(),sha).unwrap(),raw);
        let frame=IntegritySpec{packed:PackedCheck::CheckedZstdFrame,decoded_sha256:None};
        assert!(decode_checked(&mut d,Codec::Raw,raw,raw.len(),frame).is_err());
    }
    #[test] fn format_checks_reject_missing_and_conflicting_metadata(){
        assert_eq!(IntegritySpec::from_format_checks(Codec::Raw,None,false,None),
            Err(DecodeError::InvalidData));
        assert_eq!(IntegritySpec::from_format_checks(Codec::Lz4Block,Some(0),true,None),
            Err(DecodeError::InvalidData));
        assert_eq!(IntegritySpec::from_format_checks(Codec::Raw,Some(0),false,None).unwrap().packed,
            PackedCheck::Crc32(0));
    }
    #[test] fn format_checks_keep_both_crc_and_frame(){
        use std::io::Write;
        let raw=b"ordinary test content";
        let mut encoder=zstd::stream::Encoder::new(Vec::new(),3).unwrap();
        encoder.include_checksum(true).unwrap();
        encoder.write_all(raw).unwrap();
        let packed=encoder.finish().unwrap();
        let crc=crc32fast::hash(&packed);
        let spec=IntegritySpec::from_format_checks(Codec::Zstd,Some(crc),true,None).unwrap();
        let mut d=decoder();
        assert_eq!(decode_checked(&mut d,Codec::Zstd,&packed,raw.len(),spec).unwrap(),raw);
        let bad=IntegritySpec::from_format_checks(Codec::Zstd,Some(crc^1),true,None).unwrap();
        assert!(decode_checked(&mut d,Codec::Zstd,&packed,raw.len(),bad).is_err());
        let unchecked=zstd::bulk::compress(raw,3).unwrap();
        let spec=IntegritySpec::from_format_checks(Codec::Zstd,
            Some(crc32fast::hash(&unchecked)),true,None).unwrap();
        assert!(decode_checked(&mut d,Codec::Zstd,&unchecked,raw.len(),spec).is_err());
    }

}
