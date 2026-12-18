// SPDX-License-Identifier: GPL-3.0-or-later
//! Monkey VFS: one read-only namespace per selected title.
//! Directory roots are trusted, caller-owned trees kept stable during access.
pub use crate::title_view::{TitleView as MonkeyVfs, TitleFile, check_home, check_metadata};
pub use crate::title_mount::{DirectoryEntry, Node, TitlePort};
#[cfg(unix)]
pub use crate::title_view::socket::SocketTitle;

use crate::{application_data::MAX_READ, storage::{FileSource, ReadSource}};
use std::{collections::BTreeMap, fs, io, path::{Path, PathBuf}};

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid Monkey VFS path")
}
fn name_ok(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && name.len() < 1024 &&
        !name.contains(['/', '\\', '\0', ':'])
}

/// An extracted directory, never treated as an archive or a package.
/// No recursive inventory, extraction or block-map creation is required.
pub struct Directory {
    root: PathBuf,
}
impl Directory {
    pub fn open(root: &Path) -> io::Result<Self> {
        if !root.is_absolute() || root.parent().is_none() ||
            !fs::symlink_metadata(root)?.is_dir() || root.canonicalize()? != root {
            return Err(invalid());
        }
        Ok(Self { root: root.to_owned() })
    }

    fn resolve(&self, path: &str) -> io::Result<(PathBuf, Node)> {
        if path.len() > 4096 { return Err(invalid()); }
        let mut full = self.root.clone();
        let mut node = Node::Directory;
        if !fs::symlink_metadata(&full)?.is_dir() { return Err(invalid()); }
        if !path.is_empty() {
            for part in path.split('/') {
                if !name_ok(part) || node != Node::Directory { return Err(invalid()); }
                full.push(part);
                let m = fs::symlink_metadata(&full)?;
                node = if m.is_dir() { Node::Directory }
                    else if m.is_file() { Node::File { length: m.len() } }
                    else { return Err(invalid()); };
            }
        }
        if full.canonicalize()? != full { return Err(invalid()); }
        Ok((full, node))
    }

    fn file(&self, path: &str) -> io::Result<FileSource> {
        let (full, node) = self.resolve(path)?;
        let Node::File { length } = node else { return Err(io::ErrorKind::IsADirectory.into()); };
        let file = FileSource::open(&full)?;
        if file.len() != length { return Err(io::Error::other("title file changed")); }
        Ok(file)
    }
}

impl MonkeyVfs for Directory {
    fn lookup(&mut self, path: &str) -> io::Result<Node> {
        self.resolve(path).map(|(_, node)| node)
    }

    fn page(&mut self, path: &str, after: Option<&str>) -> io::Result<Vec<DirectoryEntry>> {
        if after.is_some_and(|s| !name_ok(s)) { return Err(invalid()); }
        let (dir, node) = self.resolve(path)?;
        if node != Node::Directory { return Err(io::ErrorKind::NotADirectory.into()); }
        // Keep only the next page, even in directories with many siblings.
        let mut page = BTreeMap::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else { continue; };
            if !name_ok(&name) || name.as_str() <= after.unwrap_or("") ||
                path.len() + usize::from(!path.is_empty()) + name.len() > 4096 { continue; }
            let m = entry.metadata()?;
            let node = if m.is_dir() { Node::Directory }
                else if m.is_file() { Node::File { length: m.len() } }
                else { continue; };
            page.insert(name, node);
            if page.len() > 32 { page.pop_last(); }
        }
        Ok(page.into_iter().map(|(name, node)| DirectoryEntry {name, node}).collect())
    }

    fn range(&mut self, path: &str, offset: u64, count: usize) -> io::Result<Vec<u8>> {
        if !(1..=MAX_READ).contains(&count) { return Err(io::ErrorKind::InvalidInput.into()); }
        let mut file = self.file(path)?;
        let mut data = vec![0; count];
        file.read_exact_at(offset, &mut data)?;
        file.validate_length()?;
        Ok(data)
    }

    fn open_file<'a>(&'a mut self, path: &str) -> io::Result<TitleFile<'a, Self>> {
        Ok(TitleFile::from_directory(self.file(path)?))
    }
}
