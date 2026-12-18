// SPDX-License-Identifier: GPL-3.0-or-later
//! Generic bounded memory cache for immutable data.
//! Hash lookup and a timestamp-ordered tree avoid scanning the whole LRU list.
//! Hits and individual removals are O(log n) expected, with bounded metadata.
use std::{collections::{BTreeMap, HashMap}, hash::Hash, sync::Arc};

struct Entry {
    bytes: Arc<Vec<u8>>,
    stamp: u64,
}

#[derive(Debug,Clone,Copy,Default,PartialEq,Eq)]
pub struct CacheUsage{
    pub bytes:usize,
    pub byte_limit:usize,
    pub entries:usize,
    pub entry_limit:usize,
}
pub struct MemoryCache<K> {
    entries: HashMap<K, Entry>,
    order: BTreeMap<u64, K>,
    clock: u64,
    used: usize,
    capacity: usize,
    max_entries: usize,
}
impl<K: Eq + Hash + Clone> MemoryCache<K> {
    pub fn new(capacity: usize, max_entries: usize) -> Self {
        Self { entries: HashMap::new(), order: BTreeMap::new(), clock: 0,
            used: 0, capacity, max_entries }
    }
    /// Change the payload budget, evicting least-recently-used entries only.
    pub fn resize(&mut self,capacity:usize){
        self.capacity=capacity;
        if capacity==0{
            self.clear();
            return;
        }
        while self.used>capacity{
            let Some((_,victim))=self.order.pop_first() else {break;};
            if let Some(old)=self.entries.remove(&victim){self.used-=old.bytes.capacity();}
        }
    }
    /// Set a new metadata entry limit. Evict oldest entries first.
    /// This does not change the byte budget or revoke shared caller buffers.
    pub fn resize_entries(&mut self,max_entries:usize){
        self.max_entries=max_entries;
        if max_entries==0{
            self.clear();
            return;
        }
        while self.entries.len()>max_entries{
            let Some((_,victim))=self.order.pop_first() else {break;};
            if let Some(old)=self.entries.remove(&victim){self.used-=old.bytes.capacity();}
        }
    }
    /// Apply both independent budgets, evicting least recently used entries.
    pub fn resize_limits(&mut self,capacity:usize,max_entries:usize){
        self.resize(capacity);
        self.resize_entries(max_entries);
    }
    pub fn usage(&self)->CacheUsage{
        CacheUsage{bytes:self.used,byte_limit:self.capacity,
            entries:self.entries.len(),entry_limit:self.max_entries}
    }
    pub fn max_entries(&self)->usize{self.max_entries}
    pub fn capacity(&self) -> usize { self.capacity }
    pub fn used_bytes(&self) -> usize { self.used }
    pub fn len(&self) -> usize { self.entries.len() }
    pub fn is_empty(&self) -> bool { self.entries.is_empty() }

    fn next_stamp(&mut self) -> u64 {
        // Preserve recency order even if the counter reaches its maximum.
        if self.clock == u64::MAX {
            let old = std::mem::take(&mut self.order);
            self.clock = 0;
            for (_, key) in old {
                self.clock += 1;
                self.entries.get_mut(&key).expect("LRU invariant").stamp = self.clock;
                self.order.insert(self.clock, key);
            }
        }
        self.clock += 1;
        self.clock
    }
    pub fn invalidate(&mut self, key: &K) {
        if let Some(old) = self.entries.remove(key) {
            self.used -= old.bytes.capacity();
            self.order.remove(&old.stamp);
        }
    }
    pub fn insert(&mut self, key: K, bytes: Vec<u8>) -> bool {
        self.insert_shared(key, Arc::new(bytes))
    }
    /// The budget covers cache-owned references, not buffers retained by callers.
    pub fn insert_shared(&mut self, key: K, bytes: Arc<Vec<u8>>) -> bool {
        let n = bytes.capacity();
        if bytes.is_empty() || n > self.capacity || self.max_entries == 0 { return false; }
        self.invalidate(&key);
        while self.used > self.capacity - n || self.entries.len() >= self.max_entries {
            let Some((_, victim)) = self.order.pop_first() else { return false; };
            if let Some(old) = self.entries.remove(&victim) { self.used -= old.bytes.capacity(); }
        }
        let stamp = self.next_stamp();
        self.used += n;
        self.order.insert(stamp, key.clone());
        self.entries.insert(key, Entry { bytes, stamp });
        true
    }
    fn touch(&mut self, key: &K) -> Option<&Entry> {
        if !self.entries.contains_key(key) { return None; }
        let stamp = self.next_stamp();
        let entry = self.entries.get_mut(key)?;
        self.order.remove(&entry.stamp);
        self.order.insert(stamp, key.clone());
        entry.stamp = stamp;
        Some(entry)
    }
    pub fn get(&mut self, key: &K) -> Option<&[u8]> {
        self.touch(key).map(|entry| entry.bytes.as_slice())
    }
    pub fn get_shared(&mut self, key: &K) -> Option<Arc<Vec<u8>>> {
        self.touch(key).map(|entry| Arc::clone(&entry.bytes))
    }
    /// Release cache-owned buffers and indexing allocations. Shared buffers
    /// retained by callers remain alive until their last reference is dropped.
    pub fn clear(&mut self) {
        self.entries = HashMap::new();
        self.order = BTreeMap::new();
        self.used = 0;
        self.clock = 0;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn lru_budget() {
        let mut c = MemoryCache::new(8, 8);
        assert!(c.insert(1, vec![1;4]));
        assert!(c.insert(2, vec![2;4]));
        assert_eq!(c.get(&1), Some(&[1;4][..]));
        assert!(c.insert(3, vec![3;4]));
        assert!(c.get(&2).is_none());
        assert_eq!(c.used_bytes(), 8);
    }
    #[test] fn entry_limit() {
        let mut c = MemoryCache::new(1024, 1);
        c.insert(1, vec![1]); c.insert(2, vec![2]);
        assert_eq!(c.len(), 1);
        assert!(c.get(&1).is_none());
    }
    #[test] fn oversized_replacement() {
        let mut c = MemoryCache::new(4, 2);
        c.insert(1, vec![1;4]);
        assert!(!c.insert(1, vec![2;5]));
        assert_eq!(c.get(&1), Some(&[1;4][..]));
    }
    #[test] fn allocated_capacity() {
        let mut c = MemoryCache::new(4, 2);
        let mut bytes = Vec::with_capacity(32); bytes.push(1);
        assert!(!c.insert(1, bytes));
    }
    #[test] fn clear_and_replace() {
        let mut c = MemoryCache::new(16, 4);
        c.insert(1, vec![1;8]); c.insert(1, vec![2;4]);
        assert_eq!(c.used_bytes(), 4);
        c.invalidate(&1); assert!(c.is_empty());
        c.insert(2, vec![3;4]); c.clear();
        assert_eq!(c.used_bytes(), 0);
    }
    #[test] fn repeated_hits_do_not_grow_metadata() {
        let mut c = MemoryCache::new(8, 2);
        c.insert(1, vec![1;4]); c.insert(2, vec![2;4]);
        for _ in 0..10000 { assert!(c.get(&1).is_some()); }
        assert_eq!(c.order.len(), 2);
        c.insert(3, vec![3;4]);
        assert!(c.get(&2).is_none());
        assert_eq!(c.order.len(), c.len());
    }
    #[test] fn timestamp_wrap_preserves_recency() {
        let mut c = MemoryCache::new(8, 2);
        c.insert(1, vec![1;4]); c.insert(2, vec![2;4]);
        c.clock = u64::MAX;
        assert!(c.get(&1).is_some());
        c.insert(3, vec![3;4]);
        assert!(c.get(&2).is_none());
        assert!(c.get(&1).is_some());
        assert_eq!(c.used_bytes(), 8);
    }
    #[test] fn shared_hits_preserve_allocation() {
        let mut c = MemoryCache::new(8, 2);
        let b = Arc::new(vec![1;4]);
        assert!(c.insert_shared(1,Arc::clone(&b)));
        let hit=c.get_shared(&1).unwrap();
        assert!(Arc::ptr_eq(&b,&hit));
        c.invalidate(&1);
        assert_eq!(c.used_bytes(),0);
        assert_eq!(hit.as_slice(),&[1;4]);
    }
    #[test] fn resize_preserves_recent_entries(){
        let mut c=MemoryCache::new(8,4);
        c.insert(1,vec![1;4]);c.insert(2,vec![2;4]);c.get(&1);
        c.resize(4);assert_eq!(c.used_bytes(),4);
        assert!(c.get(&1).is_some());assert!(c.get(&2).is_none());
        c.resize(0);assert!(c.is_empty());assert!(!c.insert(3,vec![3;4]));
        c.resize(8);assert!(c.insert(3,vec![3;4]));
    }
    #[test] fn clear_releases_index_allocation_and_preserves_shared_owner() {
        let mut c = MemoryCache::new(1024, 128);
        for i in 0..128 { assert!(c.insert(i, vec![1; 4])); }
        let held = c.get_shared(&0).unwrap();
        assert!(c.entries.capacity() > 0);
        c.resize(0);
        assert!(c.is_empty());
        assert_eq!(c.used_bytes(), 0);
        assert_eq!(c.entries.capacity(), 0);
        assert!(c.order.is_empty());
        assert_eq!(held.as_slice(), &[1; 4]);
        c.resize(1024);
        assert!(c.insert(0, vec![2; 4]));
    }
    #[test] fn resize_entry_budget_retains_recent_items_and_shared_buffers(){
        let mut c=MemoryCache::new(32,4);
        for i in 0..4{assert!(c.insert(i,vec![i;4]));}
        let held=c.get_shared(&0).unwrap();
        c.resize_entries(2);
        assert_eq!(c.max_entries(),2);
        assert_eq!(c.used_bytes(),8);
        assert!(c.get(&1).is_none());
        assert!(c.get(&2).is_none());
        assert!(c.get(&3).is_some());
        assert!(c.get(&0).is_some());
        c.resize_entries(0);
        assert_eq!(c.used_bytes(),0);
        assert!(!c.insert(4,vec![4;4]));
        assert_eq!(held.as_slice(),&[0;4]);
        c.resize_entries(2);
        assert!(c.insert(4,vec![4;4]));
    }
    #[test] fn combined_budget_and_usage(){
        let mut c=MemoryCache::new(32,8);
        for i in 0..4{assert!(c.insert(i,vec![i;4]));}
        let held=c.get_shared(&0).unwrap();
        c.resize_limits(8,1);
        assert_eq!(c.usage(),CacheUsage{bytes:4,byte_limit:8,entries:1,entry_limit:1});
        assert!(c.get(&0).is_some());
        assert_eq!(held.as_slice(),&[0;4]);
        c.resize_limits(0,0);
        assert_eq!(c.usage(),CacheUsage::default());
    }
    #[test] fn disabled() {
        let mut c = MemoryCache::new(0, 0);
        assert!(!c.insert(1, vec![1]));
        assert!(!c.insert(2, vec![]));
    }
}
