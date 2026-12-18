// SPDX-License-Identifier: GPL-3.0-or-later
//! Snapshot of independently verified ordinary cache entries.
use crate::disk_cache::Key;
use std::collections::{BTreeMap,BTreeSet};
#[derive(Debug,Default)]
pub struct Inventory {
    verified:BTreeMap<Key,u64>,
    corrupt:BTreeSet<Key>,
}
impl Inventory{
    pub(crate) fn ready(&mut self,k:Key,bytes:u64){self.verified.insert(k,bytes);self.corrupt.remove(&k);}
    pub(crate) fn bad(&mut self,k:Key){self.verified.remove(&k);self.corrupt.insert(k);}
    pub fn location(&self,k:&Key)->Option<u64>{self.verified.get(k).copied()}
    pub fn verified(&self)->&BTreeMap<Key,u64>{&self.verified}
    pub fn corrupt(&self)->&BTreeSet<Key>{&self.corrupt}
}
pub fn parse_key(s:&str)->Option<Key>{
    if s.len()!=64 || !s.bytes().all(|b|b.is_ascii_digit()||(b'a'..=b'f').contains(&b)){return None;}
    let mut k=[0u8;32];
    for (i,p) in k.iter_mut().enumerate(){*p=u8::from_str_radix(&s[i*2..i*2+2],16).ok()?;}
    Some(k)
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test] fn exact_digest_names(){
        assert_eq!(parse_key(&"ab".repeat(32)),Some([0xab;32]));
        assert!(parse_key(&"AB".repeat(32)).is_none());
        assert!(parse_key("invalid").is_none());
    }
}
