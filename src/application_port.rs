// SPDX-License-Identifier: GPL-3.0-or-later
//! Monkey-owned application request surface for ordinary prepared archives.
//! This is not the Sony AMPR ABI. The application owner services pending
//! requests from its event loop; no second worker pool or payload cache.
use crate::{application_data::{self,Delivery,Selection,MAX_READ},
    application_runtime::ApplicationRuntime,controller::Controller,
    home_lifecycle::HomeService,offline_archive::ArchiveSession};
use std::io;

pub const MAX_PENDING:usize=16;
static NEXT_TICKET:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(1);

/// Stable Monkey-local status values, not platform error codes.
#[repr(u32)]
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum Status{
    Ok=0, InvalidRange=1, Busy=2, StaleSelection=3,
    ReadFailed=4, Cancelled=5, TicketExhausted=6,
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct Request{
    pub offset:u64,
    pub length:u32,
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct Ticket(u64);
impl Ticket{pub fn value(self)->u64{self.0}}
pub struct Completion{
    pub ticket:Ticket,
    pub status:Status,
    pub delivery:Option<Delivery>,
    pub error:Option<io::Error>,
}
/// Application-owned scheduling hints; not native platform priority values.
#[derive(Clone,Copy,Debug,PartialEq,Eq,PartialOrd,Ord)]
pub enum Priority{Background,Normal,Urgent}
struct Pending{
    ticket:Ticket,
    request:Request,
    priority:Priority,
}

/// One short-lived application-owner scope. Exclusive borrows prevent
/// source replacement, member selection, or release during this scope.
/// The owner must end the scope before performing platform maintenance.
/// Pending descriptors have no payload buffers; dropping the port
/// cancels any unserviced requests. Tickets are valid only in this scope,
/// and are never reused by a later port in the same process.
pub struct ReadPort<'a,'s,S:HomeService>{
    runtime:&'a mut ApplicationRuntime<S,ArchiveSession>,
    controller:&'a mut Controller<'s>,
    selection:Selection,
    pending:std::collections::VecDeque<Pending>,
    priority_burst:u8,
}
impl<'a,'s,S:HomeService> ReadPort<'a,'s,S>{
    pub fn open(runtime:&'a mut ApplicationRuntime<S,ArchiveSession>,
        controller:&'a mut Controller<'s>)->io::Result<Self>{
        let selection=application_data::selection(runtime)?;
        Ok(Self{runtime,controller,selection,pending:std::collections::VecDeque::with_capacity(MAX_PENDING),priority_burst:0})
    }
    pub fn selection(&self)->Selection{self.selection}
    pub fn pending(&self)->usize{self.pending.len()}
    /// Peek only at the next descriptor, allowing the caller to validate
    /// its output buffer before starting a read or consuming the ticket.
    pub fn next_request(&self)->Option<(Ticket,Request)>{
        self.pending.get(self.next_index()?).map(|p|(p.ticket,p.request))
    }
    /// Stable FIFO within each priority. After four bypasses, service the
    /// oldest request so sustained urgent traffic cannot starve the queue.
    fn next_index(&self)->Option<usize>{
        let first=self.pending.front()?;
        if self.priority_burst>=4{return Some(0);}
        let mut selected=0;let mut best=first.priority;
        for (i,p) in self.pending.iter().enumerate().skip(1){
            if p.priority>best{selected=i;best=p.priority;}
        }
        Some(selected)
    }
    /// IDs are valid only within the current borrowed port scope.
    pub fn cancel_id(&mut self,id:u64)->Option<Completion>{self.cancel(Ticket(id))}
    /// Submission records only a checked range; no I/O occurs here.
    pub fn submit(&mut self,request:Request)->Result<Ticket,Status>{
        self.submit_priority(request,Priority::Normal)
    }
    pub fn submit_priority(&mut self,request:Request,priority:Priority)->Result<Ticket,Status>{
        let length=request.length as usize;
        if !(1..=MAX_READ).contains(&length)||
            request.offset.checked_add(u64::from(request.length)).is_none_or(|end|end>self.selection.length){
            return Err(Status::InvalidRange);
        }
        if self.pending.len()>=MAX_PENDING{return Err(Status::Busy);}
        use std::sync::atomic::Ordering;
        let ticket=Ticket(NEXT_TICKET.try_update(Ordering::Relaxed,Ordering::Relaxed,|n|n.checked_add(1))
            .map_err(|_|Status::TicketExhausted)?);
        self.pending.push_back(Pending{ticket,request,priority});
        Ok(ticket)
    }
    /// Admit a group of ordinary archive reads atomically. Invalid ranges,
    /// insufficient queue capacity or ticket exhaustion leave the queue
    /// unchanged. The existing scheduler and controller service every read.
    pub fn submit_batch(&mut self, requests: &[(Request, Priority)]) -> Result<Vec<Ticket>, Status> {
        if requests.is_empty() {
            return Err(Status::InvalidRange);
        }
        if requests.len() > MAX_PENDING - self.pending.len() {
            return Err(Status::Busy);
        }
        for (request, _) in requests {
            if !(1..=MAX_READ).contains(&(request.length as usize))
                || request.offset.checked_add(u64::from(request.length))
                    .is_none_or(|end| end > self.selection.length)
            {
                return Err(Status::InvalidRange);
            }
        }
        use std::sync::atomic::Ordering;
        let count = requests.len() as u64;
        let first = NEXT_TICKET
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(count))
            .map_err(|_| Status::TicketExhausted)?;
        let mut tickets = Vec::with_capacity(requests.len());
        for (i, &(request, priority)) in requests.iter().enumerate() {
            let ticket = Ticket(first + i as u64);
            self.pending.push_back(Pending { ticket, request, priority });
            tickets.push(ticket);
        }
        Ok(tickets)
    }

    /// Cancel only an unserviced request. A completed ticket cannot be
    /// cancelled or reused. The caller receives the cancellation once.
    pub fn cancel(&mut self,ticket:Ticket)->Option<Completion>{
        let at=self.pending.iter().position(|p|p.ticket==ticket)?;
        let p=self.pending.remove(at)?;
        Some(Completion{ticket:p.ticket,status:Status::Cancelled,delivery:None,error:None})
    }
    /// Cancel all unserviced requests in submission order, returning each
    /// completion exactly once. No payload reads are started.
    pub fn cancel_all(&mut self)->Vec<Completion>{
        self.priority_burst=0;
        self.pending.drain(..).map(|p|Completion{
            ticket:p.ticket,status:Status::Cancelled,delivery:None,error:None,
        }).collect()
    }
    /// Complete one queued request using the existing shared controller.
    /// This method may block on ordinary source I/O. It is not a native
    /// asynchronous completion callback or a platform ABI.
    pub fn service_next(&mut self,pressure:bool)->Option<Completion>{
        let index=self.next_index()?;
        let p=self.pending.remove(index)?;
        if index==0{self.priority_burst=0;}else{self.priority_burst=self.priority_burst.saturating_add(1);}
        if application_data::selection(self.runtime).ok()!=Some(self.selection){
            return Some(Completion{ticket:p.ticket,status:Status::StaleSelection,delivery:None,error:None});
        }
        let result=application_data::read(self.runtime,self.controller,self.selection,
            p.request.offset,p.request.length as usize,pressure);
        Some(match result{
            Ok(delivery)=>Completion{ticket:p.ticket,status:Status::Ok,delivery:Some(delivery),error:None},
            Err(error)=>Completion{ticket:p.ticket,status:Status::ReadFailed,delivery:None,error:Some(error)},
        })
    }
}
