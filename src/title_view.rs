// SPDX-License-Identifier: GPL-3.0-or-later
//! Scoped, read-only files for application consumers of a whole-title reader.
use crate::{application_data::MAX_READ, home_lifecycle::HomeService,
    title_mount::{DirectoryEntry, Node, TitlePort}};
use crate::storage::{FileSource, ReadSource};
use std::io::{self, Read, Seek, SeekFrom};

#[cfg(unix)]
pub mod socket;

pub trait TitleView {
    fn lookup(&mut self, path: &str) -> io::Result<Node>;
    fn page(&mut self, path: &str, after: Option<&str>) -> io::Result<Vec<DirectoryEntry>>;
    fn range(&mut self, path: &str, offset: u64, count: usize) -> io::Result<Vec<u8>>;

    fn open_file<'a>(&'a mut self, path: &str) -> io::Result<TitleFile<'a, Self>> {
        let Node::File { length } = self.lookup(path)? else {
            return Err(io::Error::from(io::ErrorKind::IsADirectory));
        };
        Ok(TitleFile { backing: Backing::View(self, path.into()), pos: 0, length })
    }
}

impl<S: HomeService> TitleView for TitlePort<'_, '_, S> {
    fn lookup(&mut self, path: &str) -> io::Result<Node> { self.stat(path) }
    fn page(&mut self, path: &str, after: Option<&str>) -> io::Result<Vec<DirectoryEntry>> {
        self.directory(path, after, 32)
    }
    fn range(&mut self, path: &str, offset: u64, count: usize) -> io::Result<Vec<u8>> {
        self.read(path, offset, count, false)
    }
}

enum Backing<'a, V: TitleView + ?Sized> {
    View(&'a mut V, String),
    Directory(FileSource),
}

/// A file borrows its original session. Dropping it releases the view.
pub struct TitleFile<'a, V: TitleView + ?Sized> {
    backing: Backing<'a, V>,
    pos: u64,
    length: u64,
}
impl<V: TitleView + ?Sized> TitleFile<'_, V> {
    pub(crate) fn from_directory(file: FileSource) -> Self {
        Self { length: file.len(), backing: Backing::Directory(file), pos: 0 }
    }
    pub fn length(&self) -> u64 { self.length }
    pub fn read_at(&mut self, dst: &mut [u8], offset: u64) -> io::Result<usize> {
        let n = self.length.saturating_sub(offset).min(dst.len().min(MAX_READ) as u64) as usize;
        if n == 0 { return Ok(0); }
        let bytes = match &mut self.backing {
            Backing::View(view, path) => view.range(path, offset, n)?,
            Backing::Directory(file) => {
                file.validate_length()?;
                let mut buf = vec![0; n];
                file.read_exact_at(offset, &mut buf)?;
                file.validate_length()?;
                buf
            }
        };
        if bytes.len() != n {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "title range length changed"));
        }
        dst[..n].copy_from_slice(&bytes);
        Ok(n)
    }
}
impl<V: TitleView + ?Sized> Read for TitleFile<'_, V> {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        let n = self.read_at(dst, self.pos)?;
        self.pos += n as u64;
        Ok(n)
    }
}
impl<V: TitleView + ?Sized> Seek for TitleFile<'_, V> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.pos = match from {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(n) => self.pos.checked_add_signed(n),
            SeekFrom::End(n) => self.length.checked_add_signed(n),
        }.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.pos)
    }
}

/// Validate metadata without reading boot data during library enumeration.
pub fn check_metadata(view: &mut (impl TitleView + ?Sized), expected: &str) -> io::Result<()> {
    let mut param = view.open_file("sce_sys/param.json")?;
    if !(1..=crate::title_metadata::MAX_PARAM as u64).contains(&param.length()) {
        return Err(io::Error::other("title metadata bounds"));
    }
    let mut data = vec![0; param.length() as usize];
    param.read_exact(&mut data)?;
    let meta: serde_json::Value = serde_json::from_slice(&data).map_err(io::Error::other)?;
    if meta["titleId"].as_str() != Some(expected) || !crate::title_profiles::valid_id(expected) {
        return Err(io::Error::other("prepared title does not match installed application"));
    }
    Ok(())
}

/// Check the active view only. No registration or launch is performed.
pub fn check_home(view: &mut (impl TitleView + ?Sized), expected: &str) -> io::Result<()> {
    check_metadata(view, expected)?;
    let mut boot = view.open_file("eboot.bin")?;
    if boot.length() == 0 { return Err(io::Error::other("prepared title boot file empty")); }
    let mut sample = [0; 4096];
    let length = boot.length().min(4096) as usize;
    boot.read_exact(&mut sample[..length])
}
