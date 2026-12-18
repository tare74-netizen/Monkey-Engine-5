// SPDX-License-Identifier: GPL-3.0-or-later
//! Independently bounded RAM tiers for verified ordinary encoded and decoded bytes.
use crate::{decoder::Codec,disk_cache::{key,Key},memory_cache::MemoryCache,worker_pool::SharedBytes};
use std::io;
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum Tier{Packed,Decoded}
#[derive(Clone,Copy,Debug,PartialEq,Eq,Hash)]
pub(crate) struct DecodedIdentity {
    pub codec:Codec,
    pub packed_len:usize,
    pub decoded_len:usize,
    pub packed:Key,
    pub decoded:Key,
}
#[derive(Clone,Copy,Debug,PartialEq,Eq,Hash)]
enum DecodedIndex{Digest(Key),Decoded(DecodedIdentity)}
/// A disjoint borrow of the decoded cache. Only independently verified
/// ordinary-data associations may be published by the controller.
pub(crate) struct DecodedCache<'a>(&'a mut MemoryCache<DecodedIndex>);
impl DecodedCache<'_>{
    pub(crate) fn get(&mut self,k:DecodedIdentity)->Option<SharedBytes>{
        self.0.get_shared(&DecodedIndex::Decoded(k))
    }
    pub(crate) fn store(&mut self,k:DecodedIdentity,bytes:SharedBytes)->bool{
        if bytes.len()!=k.decoded_len{return false;}
        self.0.insert_shared(DecodedIndex::Decoded(k),bytes)
    }
}
pub struct DualRam{packed:MemoryCache<Key>,decoded:MemoryCache<DecodedIndex>}
impl DualRam{
    pub fn new(packed_bytes:usize,decoded_bytes:usize,entries_per_tier:usize)->Self{
        Self{packed:MemoryCache::new(packed_bytes,entries_per_tier),decoded:MemoryCache::new(decoded_bytes,entries_per_tier)}
    }
    pub fn get(&mut self,t:Tier,k:&Key)->Option<SharedBytes>{
        match t{Tier::Packed=>self.packed.get_shared(k),Tier::Decoded=>self.decoded.get_shared(&DecodedIndex::Digest(*k))}
    }
    pub fn store(&mut self,t:Tier,k:Key,bytes:SharedBytes)->io::Result<bool>{
        if key(bytes.as_slice())!=k{return Err(io::Error::new(io::ErrorKind::InvalidData,"RAM digest mismatch"));}
        Ok(match t{
            Tier::Packed=>self.packed.insert_shared(k,bytes),
            Tier::Decoded=>self.decoded.insert_shared(DecodedIndex::Digest(k),bytes),
        })
    }
    // Only the controller may publish an association from admitted input.
    pub(crate) fn store_packed_verified(&mut self,k:Key,bytes:SharedBytes)->bool{
        self.packed.insert_shared(k,bytes)
    }
    pub(crate) fn get_decoded(&mut self,k:DecodedIdentity)->Option<SharedBytes>{
        DecodedCache(&mut self.decoded).get(k)
    }
    pub(crate) fn store_decoded(&mut self,k:DecodedIdentity,bytes:SharedBytes)->bool{
        DecodedCache(&mut self.decoded).store(k,bytes)
    }
    /// Give the ordinary-data producer and consumer independent cache tiers.
    /// No shared mutex or changes to the existing memory budgets.
    pub(crate) fn split(&mut self)->(&mut MemoryCache<Key>,DecodedCache<'_>){
        (&mut self.packed,DecodedCache(&mut self.decoded))
    }
    pub fn resize(&mut self,packed:usize,decoded:usize){
        self.packed.resize(packed);self.decoded.resize(decoded);
    }
    pub fn capacities(&self)->(usize,usize){(self.packed.capacity(),self.decoded.capacity())}
    pub fn used(&self)->(usize,usize){(self.packed.used_bytes(),self.decoded.used_bytes())}
    pub fn clear(&mut self){self.packed.clear();self.decoded.clear();}
}
#[cfg(test)]
mod tests{
    use super::*;
    use std::sync::Arc;
    #[test] fn independent_budgets_and_shared_hits(){
        let mut c=DualRam::new(4,8,2);
        let b=Arc::new(vec![1;4]);let k=key(b.as_slice());
        c.store(Tier::Packed,k,Arc::clone(&b)).unwrap();
        assert!(c.get(Tier::Decoded,&k).is_none());
        c.store(Tier::Decoded,k,Arc::clone(&b)).unwrap();
        assert!(Arc::ptr_eq(&c.get(Tier::Decoded,&k).unwrap(),&b));
        assert_eq!(c.used(),(4,4));
        let next=Arc::new(vec![2;4]);c.store(Tier::Packed,key(next.as_slice()),next).unwrap();
        assert!(c.get(Tier::Packed,&k).is_none());assert!(c.get(Tier::Decoded,&k).is_some());
    }
    #[test] fn reject_bad_digest(){
        let mut c=DualRam::new(8,8,2);
        assert!(c.store(Tier::Decoded,[0;32],Arc::new(vec![1])).is_err());
        assert_eq!(c.used(),(0,0));
    }
}
