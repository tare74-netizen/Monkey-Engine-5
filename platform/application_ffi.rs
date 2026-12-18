// SPDX-License-Identifier: GPL-3.0-or-later
//! Scoped C-callable read adapter for an explicitly prepared ordinary archive.
//! Compiled outside the portable core; not a console-native AMPR library.
use std::ffi::c_void;
use monkey_engine_core::{
    application_abi::{self,CompletionRecord,RequestRecord,SubmissionRecord,BUFFER_TOO_SMALL,INVALID_RECORD},
    application_data::MAX_READ,
    application_port::ReadPort,
    home_lifecycle::HomeService,
};

pub type ReadFn=unsafe extern "C" fn(*mut c_void,RequestRecord,*mut u8,u32)->CompletionRecord;
pub type VisitFn=unsafe extern "C" fn(*mut c_void,ReadFn)->i32;

fn failure(status:u32)->CompletionRecord{CompletionRecord{ticket:0,status,bytes:0}}

/// # Safety
/// The visitor must run synchronously, may not retain context or function
/// pointers, and must call the reader serially without reentry. Output
/// storage must be writable and disjoint from the Rust owner and context.
/// All callbacks must return normally (no foreign unwinding).
pub unsafe fn with_reader<S:HomeService>(port:&mut ReadPort<'_,'_,S>,visit:VisitFn)->i32{
    let context=(port as *mut ReadPort<'_,'_,S>).cast::<c_void>();
    // SAFETY: the caller guarantees the scoped foreign callback contract.
    unsafe{visit(context,read::<S>)}
}

unsafe extern "C" fn read<S:HomeService>(context:*mut c_void,req:RequestRecord,
    output:*mut u8,capacity:u32)->CompletionRecord{
    if context.is_null()||req.version!=application_abi::VERSION{return failure(INVALID_RECORD);}
    let n=req.length as usize;
    if n==0||n>MAX_READ{return failure(monkey_engine_core::application_port::Status::InvalidRange as u32);}
    if output.is_null()||(capacity as usize)<n{return failure(BUFFER_TOO_SMALL);}
    // SAFETY: with_reader provides exclusive synchronous access. Only the
    // requested initialized byte range is exposed, not arbitrary capacity.
    let port=unsafe{&mut *context.cast::<ReadPort<'_,'_,S>>()};
    let buffer=unsafe{std::slice::from_raw_parts_mut(output,n)};
    application_abi::read(port,req,buffer,false)
}

pub type SubmitFn=unsafe extern "C" fn(*mut c_void,RequestRecord)->SubmissionRecord;
pub type PollFn=unsafe extern "C" fn(*mut c_void,*mut u8,u32)->CompletionRecord;
pub type CancelFn=unsafe extern "C" fn(*mut c_void,u64)->CompletionRecord;
pub type QueueVisitFn=unsafe extern "C" fn(*mut c_void,SubmitFn,PollFn,CancelFn)->i32;

/// # Safety
/// Same synchronous visitor and exclusive initialized storage contract
/// as with_reader. The visitor must not retain tickets or callbacks.
pub unsafe fn with_queue<S:HomeService>(port:&mut ReadPort<'_,'_,S>,visit:QueueVisitFn)->i32{
    let context=(port as *mut ReadPort<'_,'_,S>).cast::<c_void>();
    unsafe{visit(context,submit::<S>,poll::<S>,cancel::<S>)}
}
unsafe extern "C" fn submit<S:HomeService>(context:*mut c_void,request:RequestRecord)->SubmissionRecord{
    if context.is_null(){return SubmissionRecord{ticket:0,status:INVALID_RECORD,reserved:0};}
    let port=unsafe{&mut *context.cast::<ReadPort<'_,'_,S>>()};
    application_abi::submit(port,request)
}
unsafe extern "C" fn poll<S:HomeService>(context:*mut c_void,output:*mut u8,capacity:u32)->CompletionRecord{
    if context.is_null(){return failure(INVALID_RECORD);}
    let port=unsafe{&mut *context.cast::<ReadPort<'_,'_,S>>()};
    let Some((_,request))=port.next_request()else{return failure(application_abi::QUEUE_EMPTY);};
    let n=request.length as usize;
    if output.is_null()||(capacity as usize)<n{return application_abi::poll(port,&mut[],false);}
    let buffer=unsafe{std::slice::from_raw_parts_mut(output,n)};
    application_abi::poll(port,buffer,false)
}
unsafe extern "C" fn cancel<S:HomeService>(context:*mut c_void,ticket:u64)->CompletionRecord{
    if context.is_null(){return failure(INVALID_RECORD);}
    let port=unsafe{&mut *context.cast::<ReadPort<'_,'_,S>>()};
    application_abi::cancel(port,ticket)
}
