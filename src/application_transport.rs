// SPDX-License-Identifier-Identifier: GPL-3.0-or-later
//! Read-only request/reply transport for explicitly cooperating Monkey clients.
//! The caller provides a private, connected stream with established access
//! control and an I/O deadline. This module handles bounded read requests.
use crate::{
    application_abi::{self, CompletionRecord, RequestRecord},
    application_data::MAX_READ,
    application_port::{ReadPort, Status},
    home_lifecycle::HomeService,
};
use std::io::{self, Read, Write};

const FRAME: usize = 16;

fn request_bytes(request: RequestRecord) -> [u8; FRAME] {
    let mut bytes = [0; FRAME];
    bytes[..4].copy_from_slice(&request.version.to_le_bytes());
    bytes[4..8].copy_from_slice(&request.length.to_le_bytes());
    bytes[8..].copy_from_slice(&request.offset.to_le_bytes());
    bytes
}

fn decode_request(bytes: [u8; FRAME]) -> RequestRecord {
    RequestRecord {
        version: u32::from_le_bytes(bytes[..4].try_into().unwrap()),
        length: u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
        offset: u64::from_le_bytes(bytes[8..].try_into().unwrap()),
    }
}

fn reply_bytes(reply: CompletionRecord) -> [u8; FRAME] {
    let mut bytes = [0; FRAME];
    bytes[..8].copy_from_slice(&reply.ticket.to_le_bytes());
    bytes[8..12].copy_from_slice(&reply.status.to_le_bytes());
    bytes[12..].copy_from_slice(&reply.bytes.to_le_bytes());
    bytes
}

fn decode_reply(bytes: [u8; FRAME]) -> CompletionRecord {
    CompletionRecord {
        ticket: u64::from_le_bytes(bytes[..8].try_into().unwrap()),
        status: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
        bytes: u32::from_le_bytes(bytes[12..].try_into().unwrap()),
    }
}

/// Service exactly one request on a private stream. The caller must close
/// the stream on any I/O error and end the borrowed port before changing the
/// selected member. No request chooses a path or changes the selection.
pub fn serve_one<S: HomeService>(
    port: &mut ReadPort<'_, '_, S>,
    stream: &mut (impl Read + Write),
    pressure: bool,
) -> io::Result<CompletionRecord> {
    let mut frame = [0; FRAME];
    stream.read_exact(&mut frame)?;
    let request = decode_request(frame);
    let len = request.length as usize;
    let status = if request.version != application_abi::VERSION {
        application_abi::INVALID_RECORD
    } else if !(1..=MAX_READ).contains(&len)
        || request.offset.checked_add(u64::from(request.length))
            .is_none_or(|end| end > port.selection().length)
    {
        Status::InvalidRange as u32
    } else if port.pending() != 0 {
        Status::Busy as u32
    } else {
        Status::Ok as u32
    };
    let mut output = Vec::new();
    let reply = if status == Status::Ok as u32 {
        output.resize(len, 0);
        application_abi::read(port, request, &mut output, pressure)
    } else {
        CompletionRecord { ticket: 0, status, bytes: 0 }
    };
    stream.write_all(&reply_bytes(reply))?;
    if reply.status == Status::Ok as u32 {
        stream.write_all(&output[..reply.bytes as usize])?;
    }
    stream.flush()?;
    Ok(reply)
}

/// Cooperating client: send one bounded read and accept only a complete
/// successful response. No partial payload is returned on a broken stream.
/// Use sequentially; discard the stream after an I/O/protocol error.
pub fn read_from_owner(
    stream: &mut (impl Read + Write),
    offset: u64,
    length: u32,
) -> io::Result<Vec<u8>> {
    if !(1..=MAX_READ).contains(&(length as usize))
        || offset.checked_add(u64::from(length)).is_none()
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "read bounds"));
    }
    stream.write_all(&request_bytes(RequestRecord {
        version: application_abi::VERSION,
        length,
        offset,
    }))?;
    stream.flush()?;
    let mut frame = [0; FRAME];
    stream.read_exact(&mut frame)?;
    let reply = decode_reply(frame);
    if reply.status != Status::Ok as u32 {
        if reply.bytes != 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid error reply"));
        }
        return Err(io::Error::other(format!("archive read status {}", reply.status)));
    }
    if reply.ticket == 0 || reply.bytes != length {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid completion"));
    }
    let mut output = vec![0; length as usize];
    stream.read_exact(&mut output)?;
    Ok(output)
}
