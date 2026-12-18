// SPDX-License-Identifier: GPL-3.0-or-later
//! Blocking consumer for a separate, cooperating process. Never call this
//! client on the thread responsible for polling the management socket.
use super::{DirectoryEntry, Node, TitleView, MAX_READ};
use serde_json::{json, Value};
use std::{io::{self, BufRead, BufReader, Read, Write}, os::unix::net::UnixStream,
    path::Path, time::Duration};

const HEADER_LIMIT: u64 = 256 * 1024;
fn invalid() -> io::Error { io::Error::from(io::ErrorKind::InvalidData) }

pub struct SocketTitle {
    stream: Option<BufReader<UnixStream>>,
    generation: u64,
    title: String,
}

impl SocketTitle {
    pub fn connect(path: &Path, generation: u64, title: &str) -> io::Result<Self> {
        Self::from_stream(UnixStream::connect(path)?, generation, title)
    }
    pub fn from_stream(stream: UnixStream, generation: u64, title: &str) -> io::Result<Self> {
        if generation == 0 || !crate::title_profiles::valid_id(title) {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        Ok(Self { stream: Some(BufReader::new(stream)), generation, title: title.into() })
    }
    pub fn check_home(&mut self) -> io::Result<()> {
        super::check_home(self, &self.title.clone())
    }
    fn exchange(&mut self, mut request: Value, limit: usize) -> io::Result<(Value, Vec<u8>)> {
        request["generation"] = json!(self.generation);
        request["title_id"] = json!(self.title);
        let mut line = serde_json::to_vec(&request)?;
        line.push(b'\n');
        if line.len() > 8192 { return Err(io::Error::from(io::ErrorKind::InvalidInput)); }
        // Never reuse a partially read frame or reconnect a stale handle.
        let mut stream = self.stream.take().ok_or(io::ErrorKind::NotConnected)?;
        stream.get_mut().write_all(&line)?;
        line.clear();
        (&mut stream).take(HEADER_LIMIT).read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') { return Err(invalid()); }
        let header: Value = serde_json::from_slice(&line).map_err(|_| invalid())?;
        let n = header["length"].as_u64().filter(|n| *n <= limit as u64).ok_or_else(invalid)?;
        match header["ok"].as_bool() {
            Some(false) if n == 0 => {
                let kind = match header["error"].as_str() {
                    Some("NotFound") => io::ErrorKind::NotFound,
                    Some("InvalidInput") => io::ErrorKind::InvalidInput,
                    _ => io::ErrorKind::Other,
                };
                self.stream = Some(stream);
                Err(kind.into())
            }
            Some(true) if header["result"].is_object() => {
                let mut bytes = vec![0; n as usize];
                stream.read_exact(&mut bytes)?;
                self.stream = Some(stream);
                Ok((header["result"].clone(), bytes))
            }
            _ => Err(invalid()),
        }
    }
}
fn node(v: &Value) -> io::Result<Node> {
    match v["directory"].as_bool() {
        Some(true) => Ok(Node::Directory),
        Some(false) => Ok(Node::File { length: v["bytes"].as_u64().ok_or_else(invalid)? }),
        None => Err(invalid()),
    }
}
impl TitleView for SocketTitle {
    fn lookup(&mut self, path: &str) -> io::Result<Node> {
        node(&self.exchange(json!({"op":"stat","path":path}), 0)?.0)
    }
    fn page(&mut self, path: &str, after: Option<&str>) -> io::Result<Vec<DirectoryEntry>> {
        let (reply, _) = self.exchange(json!({"op":"list","path":path,"after":after}), 0)?;
        let rows = reply["entries"].as_array().filter(|r| r.len() <= 32).ok_or_else(invalid)?;
        let mut last = after.unwrap_or("");
        let mut entries = Vec::new();
        for row in rows {
            let name = row["name"].as_str().ok_or_else(invalid)?;
            if name <= last || matches!(name, "." | "..") || name.contains(['/', '\\', '\0']) {
                return Err(invalid());
            }
            entries.push(DirectoryEntry { name: name.into(), node: node(row)? });
            last = name;
        }
        Ok(entries)
    }
    fn range(&mut self, path: &str, offset: u64, count: usize) -> io::Result<Vec<u8>> {
        if !(1..=MAX_READ).contains(&count) { return Err(io::ErrorKind::InvalidInput.into()); }
        let (_, data) = self.exchange(json!({"op":"read","path":path,"offset":offset,"length":count}), count)?;
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Seek;

    #[test]
    fn disconnect_does_not_reopen_or_advance_an_existing_file() {
        let (client, server) = UnixStream::pair().unwrap();
        let mut view = SocketTitle::from_stream(client, 1, "PPSA12345").unwrap();
        let worker = std::thread::spawn(move || {
            let mut socket = BufReader::new(server);
            let mut line = String::new();
            socket.read_line(&mut line).unwrap();
            let reply = json!({"ok":true,"length":0,"result":{"directory":false,"bytes":4096}});
            writeln!(socket.get_mut(),"{reply}").unwrap();
            line.clear();
            socket.read_line(&mut line).unwrap();
            socket.get_mut().write_all(b"{\"ok\":true,\"length\":4,\"result\":{}}\nab").unwrap();
        });
        let mut file = view.open_file("a/b.bin").unwrap();
        let mut dst = [7;4];
        assert!(file.read(&mut dst).is_err());
        assert_eq!(dst,[7;4]);
        assert_eq!(file.stream_position().unwrap(),0);
        assert_eq!(file.read(&mut dst).unwrap_err().kind(),io::ErrorKind::NotConnected);
        worker.join().unwrap();
    }
}
