// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared read-only ordinary archive API for the application owner.
//! Reuses the existing engine workers and cache. The caller owns a
//! prepared preview and serializes access to it.
use crate::{application_runtime::ApplicationRuntime,controller::Controller,
    home_lifecycle::HomeService,offline_archive::ArchiveSession,
    runtime_observation::{NO_BLOCK,Stage}};
use std::{io,time::Instant};

pub const MAX_READ:usize=1024*1024;

/// Process-local selection snapshot for the archive reader.
/// Valid only for the same runtime and current prepared member.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct Selection{
    pub generation:u64,
    pub prepared_member:u64,
    pub ordinal:u64,
    pub length:u64,
}

/// Current data preparation evidence for both host and platform owners.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct PreparationStatus {
    pub catalogue: Option<crate::offline_archive::CatalogueSummary>,
    pub member: Option<Selection>,
}

pub fn preparation_status<S:HomeService>(
    runtime:&ApplicationRuntime<S,ArchiveSession>
)->PreparationStatus {
    PreparationStatus {
        catalogue: runtime.preview().and_then(ArchiveSession::catalogue_summary),
        member: selection(runtime).ok(),
    }
}

/// Stage a local archive member before publishing it to the application owner.
/// The existing preview remains intact if any preparation step fails.
pub fn prepare_local_preview<S:HomeService>(
    runtime:&mut ApplicationRuntime<S,ArchiveSession>,
    path:&std::path::Path, ordinal:u64, settings:crate::settings::Settings,
    max_files:usize, max_blocks:usize, record_budget:usize,
)->io::Result<()> {
    let mut session=ArchiveSession::open(path)?;
    session.prepare_catalogue(max_files,max_blocks)?;
    let packed=session.select(ordinal,record_budget)?.entry.packed;
    if packed {
        session.initialize_selected_local_baseline(settings,record_budget)
            .map_err(|e|io::Error::other(format!("member preparation: {e:?}")))?;
    } else {
        session.initialize_selected_loose()?;
    }
    runtime.publish_preview(session)
}

/// Bounded multi-member delivery for the current ordinary archive preview.
/// A stale preview generation is rejected before touching the archive.
pub fn read_members<S:HomeService>(
    runtime:&mut ApplicationRuntime<S,ArchiveSession>, c:&mut Controller<'_>,
    generation:u64, requests:&[crate::offline_archive::MemberRead],
    config:&crate::offline_archive::MemberBatchConfig<'_>,
)->io::Result<Vec<Vec<u8>>> {
    if runtime.status().preview_generation!=generation||!runtime.has_preview(){
        return Err(io::Error::other("archive preview changed"));
    }
    runtime.sync_guard(c);
    c.set_observation_generation(generation);
    let session=runtime.preview_mut().ok_or_else(||io::Error::other("archive not prepared"))?;
    let t=Instant::now();
    let result=session.read_member_batch(c,requests,config)?;
    let elapsed=t.elapsed().as_micros().min(u128::from(u64::MAX))as u64;
    if let Some(title)=session.title_identity(){
        let bytes=result.iter().map(|b|b.len()as u64).sum();
        c.record_runtime_observation(title,NO_BLOCK,Stage::PreviewDelivery,bytes,elapsed);
    }
    Ok(result)
}

pub struct Delivery{
    pub bytes:Vec<u8>,
    pub elapsed_us:u64,
    pub source_reads:u64,
    pub packed_ram_hits:u64,
    pub decoded_ram_hits:u64,
    pub disk_hits:u64,
}

pub fn selection<S:HomeService>(runtime:&ApplicationRuntime<S,ArchiveSession>)->io::Result<Selection>{
    let generation=runtime.status().preview_generation;
    let session=runtime.preview().ok_or_else(||io::Error::other("archive not prepared"))?;
    let selected=session.selected().ok_or_else(||io::Error::other("no selected member"))?;
    if session.prepared_mode().is_none()&&!session.loose_prepared(){
        return Err(io::Error::other("member not prepared"));
    }
    let prepared_member=session.prepared_member_identity().ok_or_else(||io::Error::other("member identity unavailable"))?;
    Ok(Selection{generation,prepared_member,ordinal:selected.entry.ordinal,length:selected.entry.length})
}

/// All successful delivery observations originate here. Source verification,
/// cache hits, worker scheduling and learning remain owned by the controller.
/// Rejected requests do not start reads or publish delivery observations.
pub fn read<S:HomeService>(runtime:&mut ApplicationRuntime<S,ArchiveSession>,
    c:&mut Controller<'_>,expected:Selection,offset:u64,length:usize,pressure:bool)
    ->io::Result<Delivery>{
    if !(1..=MAX_READ).contains(&length)||
        offset.checked_add(length as u64).is_none_or(|end|end>expected.length){
        return Err(io::Error::new(io::ErrorKind::InvalidInput,"read range"));
    }
    if selection(runtime)?!=expected{
        return Err(io::Error::other("selection changed"));
    }
    // Refresh the existing system veto even if the caller has not polled
    // recently. Foreground data delivery is distinct from maintenance.
    // No additional payload verification or worker is introduced.
    runtime.sync_guard(c);
    let session=runtime.preview_mut().ok_or_else(||io::Error::other("archive not prepared"))?;
    c.set_observation_generation(expected.generation);
    let before=c.stats();
    let t=Instant::now();
    let bytes=session.read_selected(c,offset,length,pressure).map_err(io::Error::other)?;
    if bytes.len()!=length{return Err(io::Error::other("incomplete read"));}
    let elapsed_us=t.elapsed().as_micros().min(u128::from(u64::MAX))as u64;
    if let Some(title)=session.title_identity(){
        c.record_runtime_observation(title,NO_BLOCK,Stage::PreviewDelivery,bytes.len()as u64,elapsed_us);
    }
    let after=c.stats();
    Ok(Delivery{bytes,elapsed_us,
        source_reads:after.source_reads.saturating_sub(before.source_reads),
        packed_ram_hits:after.packed_ram_hits.saturating_sub(before.packed_ram_hits),
        decoded_ram_hits:after.decoded_ram_hits.saturating_sub(before.decoded_ram_hits),
        disk_hits:after.disk_hits.saturating_sub(before.disk_hits)})
}
