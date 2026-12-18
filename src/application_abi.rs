// SPDX-License-Identifier: GPL-3.0-or-later
//! Safe translation of Monkey-owned C data records. No native AMPR ABI.
//! The application owner supplies its existing port and output buffer.
use crate::{application_port::{ReadPort,Request,Status},
    home_lifecycle::HomeService};

pub const VERSION:u32=1;
pub const INVALID_RECORD:u32=7;
pub const BUFFER_TOO_SMALL:u32=8;
pub const QUEUE_EMPTY:u32=9;
pub const UNKNOWN_TICKET:u32=10;

#[repr(C)]
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct RequestRecord{
    pub version:u32,
    pub length:u32,
    pub offset:u64,
}
#[repr(C)]
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct CompletionRecord{
    pub ticket:u64,
    pub status:u32,
    pub bytes:u32,
}
fn failure(status:u32)->CompletionRecord{CompletionRecord{ticket:0,status,bytes:0}}

#[repr(C)]
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct SubmissionRecord{
    pub ticket:u64,
    pub status:u32,
    pub reserved:u32,
}
/// Accepted means queued, not delivered. No source I/O or output allocation.
pub fn submit<S:HomeService>(port:&mut ReadPort<'_,'_,S>,request:RequestRecord)->SubmissionRecord{
    let (ticket,status)=if request.version!=VERSION{(0,INVALID_RECORD)}else{
        match port.submit(Request{offset:request.offset,length:request.length}){
            Ok(t)=>(t.value(),Status::Ok as u32),
            Err(s)=>(0,s as u32),
        }
    };
    SubmissionRecord{ticket,status,reserved:0}
}
/// The owner services one request from its event loop. This can block on
/// ordinary I/O. A short buffer leaves the request queued without any I/O.
pub fn poll<S:HomeService>(port:&mut ReadPort<'_,'_,S>,output:&mut[u8],pressure:bool)->CompletionRecord{
    let Some((ticket,request))=port.next_request()else{return failure(QUEUE_EMPTY);};
    let n=request.length as usize;
    if output.len()<n{
        return CompletionRecord{ticket:ticket.value(),status:BUFFER_TOO_SMALL,bytes:0};
    }
    let Some(done)=port.service_next(pressure)else{return failure(Status::ReadFailed as u32);};
    if done.ticket!=ticket{return failure(Status::ReadFailed as u32);}
    let mut result=CompletionRecord{ticket:ticket.value(),status:done.status as u32,bytes:0};
    if done.status==Status::Ok{
        if let Some(delivery)=done.delivery.filter(|d|d.bytes.len()==n){
            output[..n].copy_from_slice(&delivery.bytes);
            result.bytes=request.length;
        }else{result.status=Status::ReadFailed as u32;}
    }
    result
}
/// Cancel a queued scope-local ID exactly once, without reading data.
pub fn cancel<S:HomeService>(port:&mut ReadPort<'_,'_,S>,ticket:u64)->CompletionRecord{
    match port.cancel_id(ticket){
        Some(done)=>CompletionRecord{ticket:done.ticket.value(),status:done.status as u32,bytes:0},
        None=>CompletionRecord{ticket,status:UNKNOWN_TICKET,bytes:0},
    }
}

/// Synchronous adapter for a single request. Do not mix it with pending
/// asynchronous descriptors: returning another request would be incorrect.
/// Invalid records and insufficient caller storage perform no I/O.
/// Only a complete successful delivery modifies the caller buffer.
pub fn read<S:HomeService>(port:&mut ReadPort<'_,'_,S>,request:RequestRecord,
    output:&mut[u8],pressure:bool)->CompletionRecord{
    if request.version!=VERSION{return failure(INVALID_RECORD);}
    let n=request.length as usize;
    if !(1..=crate::application_data::MAX_READ).contains(&n)||
        request.offset.checked_add(u64::from(request.length)).is_none_or(|end|end>port.selection().length){
        return failure(Status::InvalidRange as u32);
    }
    if output.len()<n{return failure(BUFFER_TOO_SMALL);}
    if port.pending()!=0{return failure(Status::Busy as u32);}
    let accepted=submit(port,request);
    if accepted.status!=Status::Ok as u32{return failure(accepted.status);}
    poll(port,output,pressure)
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn stable_c_record_layout(){
        assert_eq!(std::mem::size_of::<RequestRecord>(),16);
        assert_eq!(std::mem::offset_of!(RequestRecord,offset),8);
        assert_eq!(std::mem::size_of::<CompletionRecord>(),16);
        assert_eq!(std::mem::size_of::<SubmissionRecord>(),16);
        assert_eq!(std::mem::offset_of!(SubmissionRecord,status),8);
        assert_eq!(std::mem::offset_of!(CompletionRecord,status),8);
        assert_eq!(std::mem::offset_of!(CompletionRecord,bytes),12);
    }
}
