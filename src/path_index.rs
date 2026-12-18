// SPDX-License-Identifier: GPL-3.0-or-later
//! Generic in-memory directory index for ordinary relative UTF-8 paths.
//! Exact case-sensitive names; no filesystem access, platform hooks or archive assumptions.
use std::collections::{BTreeMap,BTreeSet};
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct FileEntry { pub id:usize, pub length:u64 }
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum IndexError { InvalidPath, Conflict, Limit }
#[derive(Default)]
pub struct PathIndex {
    files:BTreeMap<String,FileEntry>,
    directories:BTreeMap<String,BTreeSet<String>>,
    max_entries:usize,
}
fn valid(path:&str)->bool{
    !path.is_empty()&&path.len()<1024&&!path.contains(['\0','\\'])&&
        path.split('/').all(|p|!p.is_empty()&&p!="."&&p!="..")
}
impl PathIndex{
    pub fn new(max_entries:usize)->Self{
        let mut directories=BTreeMap::new();directories.insert(String::new(),BTreeSet::new());
        Self{files:BTreeMap::new(),directories,max_entries}
    }
    pub fn insert(&mut self,path:&str,entry:FileEntry)->Result<(),IndexError>{
        if !valid(path){return Err(IndexError::InvalidPath);}
        if self.files.contains_key(path)||self.directories.contains_key(path){return Err(IndexError::Conflict);}
        let parts:Vec<_>=path.split('/').collect();
        let mut parent=String::new();let mut missing=0usize;
        for p in &parts[..parts.len()-1]{
            if !parent.is_empty(){parent.push('/');}parent.push_str(p);
            if self.files.contains_key(&parent){return Err(IndexError::Conflict);}
            if !self.directories.contains_key(&parent){missing+=1;}
        }
        if self.files.len().saturating_add(self.directories.len()).saturating_add(missing).saturating_add(1)>self.max_entries{return Err(IndexError::Limit);}
        parent.clear();
        for (i,p) in parts.iter().enumerate(){
            self.directories.entry(parent.clone()).or_default().insert((*p).to_owned());
            if !parent.is_empty(){parent.push('/');}parent.push_str(p);
            if i+1<parts.len(){self.directories.entry(parent.clone()).or_default();}
        }
        self.files.insert(path.to_owned(),entry);Ok(())
    }
    pub fn file(&self,path:&str)->Option<FileEntry>{self.files.get(path).copied()}
    pub fn children(&self,path:&str)->Option<impl Iterator<Item=&str>>{
        self.directories.get(path).map(|s|s.iter().map(String::as_str))
    }
    pub fn counts(&self)->(usize,usize){(self.files.len(),self.directories.len())}
    /// Bounded, lexicographically ordered enumeration of ordinary file records.
    /// The cursor is the last returned path, exclusive. The index must remain
    /// unchanged between pages to obtain a consistent enumeration.
    pub fn files_page(&self,after:Option<&str>,limit:usize)
        ->Result<Vec<(&str,FileEntry)>,IndexError>{
        use std::ops::Bound::{Excluded,Unbounded};
        if !(1..=1024).contains(&limit){return Err(IndexError::Limit);}
        if after.is_some_and(|p|!valid(p)){return Err(IndexError::InvalidPath);}
        let start=after.map_or(Unbounded,|p|Excluded(p.to_owned()));
        Ok(self.files.range((start,Unbounded)).take(limit)
            .map(|(name,entry)|(name.as_str(),*entry)).collect())
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    fn e(id:usize)->FileEntry{FileEntry{id,length:100}}
    #[test]fn tree(){
        let mut p=PathIndex::new(100);
        p.insert("a/b/c",e(1)).unwrap();p.insert("a/b/d",e(2)).unwrap();p.insert("a/X",e(3)).unwrap();
        assert_eq!(p.children("").unwrap().collect::<Vec<_>>(),["a"]);
        assert_eq!(p.children("a").unwrap().collect::<Vec<_>>(),["X","b"]);
        assert_eq!(p.children("a/b").unwrap().collect::<Vec<_>>(),["c","d"]);
        assert_eq!(p.file("a/b/c"),Some(e(1)));assert!(p.file("a/x").is_none());
    }
    #[test]fn conflicts_and_invalid_atomic(){
        let mut p=PathIndex::new(100);p.insert("a/b",e(1)).unwrap();let before=p.counts();
        for s in ["a","a/b","a/b/c"]{assert_eq!(p.insert(s,e(2)),Err(IndexError::Conflict));}
        for s in ["","/a","a/","a//b","a/../b","a/./b","a\\b","a\0b"]{assert_eq!(p.insert(s,e(2)),Err(IndexError::InvalidPath));}
        assert_eq!(before,p.counts());
    }
    #[test]fn ordered_bounded_file_pages(){
        let mut p=PathIndex::new(100);
        for (i,name) in ["z","a/b","a/c","m"].into_iter().enumerate(){p.insert(name,e(i)).unwrap();}
        let first=p.files_page(None,2).unwrap();
        assert_eq!(first.iter().map(|(n,_)|*n).collect::<Vec<_>>(),["a/b","a/c"]);
        let next=p.files_page(Some(first[1].0),2).unwrap();
        assert_eq!(next.iter().map(|(n,_)|*n).collect::<Vec<_>>(),["m","z"]);
        assert!(p.files_page(Some("z"),2).unwrap().is_empty());
        assert_eq!(p.files_page(None,0),Err(IndexError::Limit));
        assert_eq!(p.files_page(Some("../x"),2),Err(IndexError::InvalidPath));
    }
    #[test]fn limit_and_unicode(){
        let mut p=PathIndex::new(4);p.insert("ä/深/文件",e(1)).unwrap();
        assert_eq!(p.insert("x",e(2)),Err(IndexError::Limit));
        assert_eq!(p.counts(),(1,3));assert_eq!(p.file("ä/深/文件"),Some(e(1)));
    }
}
