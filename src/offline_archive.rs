// SPDX-License-Identifier: GPL-3.0-or-later
//! Common local archive reading for explicitly selected ordinary immutable data.
use crate::storage::{FileSource,ReadSource};
use std::{io,path::{Path,PathBuf}};
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Format{Zstd,Lz4}
/// Detect the index by magic, not file extension. This is not validation.
/// A directory selects its conventional ZSTD index; LZ4 requires a file.
pub fn identify(index:&Path)->io::Result<Format>{
    let candidate=if index.is_dir(){index.join("ampr_zstd.index")}else{index.to_path_buf()};
    let mut f=FileSource::open(&candidate)?;
    let mut h=[0;8];f.read_exact_at(0,&mut h)?;
    match &h{
        b"AMPRZPK1"=>Ok(Format::Zstd),
        b"AMPRPAK4" if !index.is_dir()=>Ok(Format::Lz4),
        _=>Err(io::Error::new(io::ErrorKind::InvalidData,"unsupported archive index")),
    }
}
/// Format-independent metadata from a prepared ordinary local archive.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Summary{
    pub format:Format,
    pub files:u64,
    pub chunks:u64,
    pub volumes:u32,
    pub index_bytes:u64,
    /// Payload bytes in the volume metadata, excluding index and volume headers.
    /// This count alone does not establish payload integrity.
    pub packed_bytes:u64,
    pub logical_bytes:u64,
}
/// A read-only structural check or an explicit decode-and-discard audit.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum AuditMode{Structure,Decode}
/// Common report for ordinary local archive validation. Counts describe
/// referenced packed blocks; loose files are not checked by this operation.
/// Neither successful structural nor decode validation authenticates data.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct AuditReport{
    pub summary:Summary,
    pub raw_blocks:u64,
    pub compressed_blocks:u64,
    pub referenced_stored_bytes:u64,
    pub referenced_logical_bytes:u64,
    pub loose_files:u64,
    pub decode_checked:bool,
}
fn zstd_summary(s:&crate::archive_envelope::Envelope)->Summary{
    Summary{format:Format::Zstd,files:s.files,chunks:s.chunks,
        volumes:s.volumes.len()as u32,index_bytes:s.index_bytes,packed_bytes:s.packed_bytes,logical_bytes:s.logical_bytes}
}
fn lz4_summary(s:&crate::lz4_manifest_audit::ManifestSummary)->Summary{
    Summary{format:Format::Lz4,files:s.files,chunks:s.chunks,
        volumes:s.packs,index_bytes:s.index_bytes,packed_bytes:s.declared_payload_bytes,logical_bytes:s.logical_bytes}
}
/// Run the existing validated local format audit through one common API.
/// No extracted output, source mutation or automatic repair.
pub fn audit_archive(index:&Path,mode:AuditMode)->io::Result<AuditReport>{
    let decode=mode==AuditMode::Decode;
    match identify(index)?{
        Format::Zstd=>{
            let (s,a)=crate::archive_envelope::audit_with_summary(index,decode)?;
            Ok(AuditReport{summary:zstd_summary(&s),raw_blocks:a.raw_chunks,
                compressed_blocks:a.zstd_chunks,referenced_stored_bytes:a.packed_bytes,
                referenced_logical_bytes:a.logical_bytes,loose_files:0,
                decode_checked:a.decode_checked})
        }
        Format::Lz4=>{
            let (s,a)=crate::lz4_manifest_audit::audit(index,decode)?;
            Ok(AuditReport{summary:lz4_summary(&s),raw_blocks:a.raw_blocks,
                compressed_blocks:a.lz4_blocks,referenced_stored_bytes:a.stored_bytes,
                referenced_logical_bytes:a.decoded_bytes,loose_files:s.loose_files,
                decode_checked:a.decode_checked})
        }
    }
}
/// A physical volume referenced by an ordinary packed member.
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct PhysicalVolume{
    pub id:u32,
    pub path:PathBuf,
    pub bytes:u64,
}
/// Physical offset and codec of one block, in member logical order.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct PhysicalBlock{
    /// Original global chunk-table ordinal, shared by all equivalent sources.
    pub ordinal:u64,
    pub volume:u32,
    pub block:crate::prepared_file::BlockLayout,
}
/// Geometry only: no independently verified payload digests or runtime
/// eligibility. Volume IDs remain original archive IDs, not vector positions.
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct PhysicalMemberLayout{
    pub logical_bytes:u64,
    pub volumes:Vec<PhysicalVolume>,
    pub blocks:Vec<PhysicalBlock>,
}
impl PhysicalMemberLayout{
    pub fn into_single_volume(self)->io::Result<(PathBuf,Vec<crate::prepared_file::BlockLayout>)>{
        if self.volumes.len()!=1||self.blocks.iter().any(|b|b.volume!=self.volumes[0].id){
            return Err(io::Error::new(io::ErrorKind::Unsupported,"member spans several volumes or is empty"));
        }
        let mut volumes=self.volumes;
        let path=volumes.pop().expect("single volume").path;
        Ok((path,self.blocks.into_iter().map(|b|b.block).collect()))
    }
}
/// A logical file entry in a validated, immutable ordinary archive.
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct ArchiveMember{
    pub ordinal:u64,
    pub name:String,
    pub length:u64,
    pub packed:bool,
}
/// Normal selection state, with the actual retained physical map.
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct SelectedArchiveMember{
    pub entry:ArchiveMember,
    pub layout:Option<PhysicalMemberLayout>,
}
/// Bounded, read-only catalogue of ordinary archive geometry. A member's
/// extents occupy one contiguous range of the shared block vector. The
/// volume table stores each physical volume once, without per-member paths.
/// This is metadata inventory only, not a payload identity or launch map.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct CatalogueSummary{
    pub files:u64,
    pub mapped_files:u64,
    pub empty_files:u64,
    pub loose_files:u64,
    pub block_references:u64,
    pub referenced_volumes:u64,
    pub mapped_logical_bytes:u64,
    pub referenced_stored_bytes:u64,
}
struct CatalogueEntry{
    entry:ArchiveMember,
    range:std::ops::Range<usize>,
}
struct ArchiveCatalogue{
    entries:Vec<CatalogueEntry>,
    blocks:Vec<PhysicalBlock>,
    volumes:std::collections::BTreeMap<u32,PhysicalVolume>,
    summary:CatalogueSummary,
}
impl ArchiveCatalogue{
    fn build(archive:&mut PreparedArchive,max_files:usize,max_blocks:usize,retain:bool)->io::Result<Self>{
        use std::collections::{BTreeMap,BTreeSet};
        fn limit()->io::Error{io::Error::new(io::ErrorKind::InvalidInput,"archive catalogue budget exceeded")}
        fn invalid()->io::Error{io::Error::new(io::ErrorKind::InvalidData,"archive catalogue totals or geometry mismatch")}
        let s=archive.summary();
        if !(1..=250_000).contains(&max_files)||!(1..=4_000_000).contains(&max_blocks)
            ||s.files>max_files as u64{return Err(limit());}
        let mut catalogue=Self{
            entries:Vec::new(),blocks:Vec::new(),volumes:BTreeMap::new(),
            summary:CatalogueSummary{files:s.files,mapped_files:0,empty_files:0,loose_files:0,
                block_references:0,referenced_volumes:0,mapped_logical_bytes:0,referenced_stored_bytes:0},
        };
        if retain{catalogue.entries.try_reserve_exact(s.files as usize).map_err(|_|limit())?;}
        let mut block_count=0usize;
        let mut names=BTreeSet::new();
        let mut name_bytes=0usize;
        let mut logical=0u64;
        let mut ordinal=0u64;
        while ordinal<s.files{
            let page=archive.member_page(ordinal,64)?;
            if page.is_empty(){return Err(invalid());}
            for entry in page{
                if entry.ordinal!=ordinal{return Err(invalid());}
                ordinal+=1;
                name_bytes=name_bytes.checked_add(entry.name.len()).ok_or_else(limit)?;
                if name_bytes>64*1024*1024{return Err(limit());}
                // LZ4 lookups are ASCII-case-insensitive; preserve that rule
                // when checking the entire catalogue for duplicate names.
                if s.format==Format::Lz4&&!names.insert(entry.name.to_ascii_lowercase()){
                    return Err(io::Error::new(io::ErrorKind::InvalidData,"ambiguous LZ4 member name"));
                }
                logical=logical.checked_add(entry.length).ok_or_else(invalid)?;
                let begin=block_count;
                if !entry.packed{catalogue.summary.loose_files+=1;}
                else if entry.length==0{catalogue.summary.empty_files+=1;}
                else{
                    let budget=max_blocks.checked_sub(begin).filter(|n|*n>0).ok_or_else(limit)?.min(1_000_000);
                    let layout=archive.catalogue_layout(&entry,budget)
                        .map_err(|e|io::Error::new(e.kind(),format!("member {}: {e}",entry.ordinal)))?;
                    if layout.logical_bytes!=entry.length||layout.blocks.is_empty(){return Err(invalid());}
                    let mut member_total=0u64;
                    for v in layout.volumes{
                        if let Some(old)=catalogue.volumes.get(&v.id){
                            if old!=&v{return Err(invalid());}
                        }else{catalogue.volumes.insert(v.id,v);}
                    }
                    if retain{catalogue.blocks.try_reserve(layout.blocks.len()).map_err(|_|limit())?;}
                    for b in layout.blocks{
                        let v=catalogue.volumes.get(&b.volume).ok_or_else(invalid)?;
                        let packed=b.block.packed_len as u64;
                        let decoded=b.block.decoded_len as u64;
                        if packed==0||decoded==0||b.block.offset.checked_add(packed).is_none_or(|end|end>v.bytes){
                            return Err(invalid());
                        }
                        member_total=member_total.checked_add(decoded).ok_or_else(invalid)?;
                        catalogue.summary.referenced_stored_bytes=catalogue.summary.referenced_stored_bytes
                            .checked_add(packed).ok_or_else(invalid)?;
                        block_count=block_count.checked_add(1).ok_or_else(limit)?;
                        if retain{catalogue.blocks.push(b);}
                    }
                    if member_total!=entry.length||block_count>max_blocks{return Err(invalid());}
                    catalogue.summary.mapped_files+=1;
                    catalogue.summary.mapped_logical_bytes=catalogue.summary.mapped_logical_bytes
                        .checked_add(member_total).ok_or_else(invalid)?;
                }
                if retain{catalogue.entries.push(CatalogueEntry{entry,range:begin..block_count});}
            }
        }
        if logical!=s.logical_bytes||ordinal!=s.files||
            (s.format==Format::Zstd&&block_count as u64!=s.chunks){return Err(invalid());}
        catalogue.summary.block_references=block_count as u64;
        catalogue.summary.referenced_volumes=catalogue.volumes.len()as u64;
        Ok(catalogue)
    }
    fn selection(&self,ordinal:u64,budget:usize)->io::Result<SelectedArchiveMember>{
        let index=usize::try_from(ordinal).map_err(|_|io::Error::other("member ordinal overflow"))?;
        let item=self.entries.get(index).ok_or_else(||io::Error::new(io::ErrorKind::NotFound,"archive member not found"))?;
        if !(1..=1_000_000).contains(&budget)||item.range.len()>budget{
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"member record budget"));
        }
        let layout=if item.range.is_empty(){None}else{
            let blocks=self.blocks[item.range.clone()].to_vec();
            let ids:std::collections::BTreeSet<_>=blocks.iter().map(|b|b.volume).collect();
            let volumes=ids.into_iter().map(|id|self.volumes.get(&id).cloned()
                .ok_or_else(||io::Error::other("missing catalogue volume"))).collect::<io::Result<Vec<_>>>()?;
            Some(PhysicalMemberLayout{logical_bytes:item.entry.length,volumes,blocks})
        };
        Ok(SelectedArchiveMember{entry:item.entry.clone(),layout})
    }
}
/// Owns the prepared index and current selection. Empty and loose entries
/// have no physical packed map. Structural readiness does not authenticate
/// contents or enable runtime execution.
/// Cached observations for all referenced packed volumes. A title-wide mode
/// is established only once every referenced volume has been verified.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct TitleSourceStatus{
    pub referenced:u64,
    pub verified:usize,
    pub available:usize,
    pub pending:usize,
    pub missing_copies:usize,
    pub mode:Option<crate::storage::CopyMode>,
}
/// A selected ordinary uncompressed member. Its proof is separate from the
/// packed chunk map; the system verifies reads without invoking a decoder.
struct LooseMember{
    source:crate::storage::CopyHandle,
    proof:crate::storage::VolumeProof,
}
static NEXT_PREPARED_MEMBER:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(1);
fn next_prepared_member()->io::Result<u64>{
    use std::sync::atomic::Ordering;
    NEXT_PREPARED_MEMBER.try_update(Ordering::Relaxed,Ordering::Relaxed,|n|n.checked_add(1))
        .map_err(|_|io::Error::other("prepared member identity exhausted"))
}
/// Bounded read of an ordinary catalogue member.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct MemberRead {
    pub ordinal:u64,
    pub offset:u64,
    pub length:usize,
}

/// Explicit immutable source configuration shared by the batch.
pub struct MemberBatchConfig<'a> {
    pub expected:&'a std::collections::BTreeMap<u32,crate::disk_cache::Key>,
    pub replicas:&'a std::collections::BTreeMap<u32,Vec<crate::storage::CopyEndpoint>>,
    pub settings:crate::settings::Settings,
    pub record_budget:usize,
    pub pressure:bool,
}

pub struct ArchiveSession{
    prepared_member:u64,
    loose:Option<LooseMember>,
    source_root:PathBuf,
    origin:crate::archive_origin::ArchiveOrigin,
    network_index:Option<crate::persistent_index::StagedIndex>,
    archive:PreparedArchive,
    selected:Option<SelectedArchiveMember>,
    prepared:Option<crate::prepared_volumes::PreparedVolumes>,
    catalogue:Option<ArchiveCatalogue>,
    disk_summary:Option<CatalogueSummary>,
    disk_index:Option<crate::persistent_index::StagedIndex>,
    retained_sources:std::collections::BTreeMap<u32,crate::storage::FileCopySet>,
    volume_proofs:std::collections::BTreeMap<u32,crate::storage::VolumeProof>,
    title:Option<crate::title_cache::Title>,
    forge_runtime:bool,
    refresh_cursor:Option<u32>,
    mounted_title:Option<crate::title_read_map::MountedTitle>,
}
impl ArchiveSession{
    pub fn open(path:&Path)->io::Result<Self>{
        let index=if path.is_dir(){path.join("ampr_zstd.index")}else{path.to_path_buf()};
        let root=index.canonicalize()?.parent().ok_or_else(||io::Error::other("archive root"))?.to_path_buf();
        Ok(Self::new(PreparedArchive::open(path)?,root,crate::archive_origin::ArchiveOrigin::Local,None))
    }
    fn new(archive:PreparedArchive,source_root:PathBuf,origin:crate::archive_origin::ArchiveOrigin,network_index:Option<crate::persistent_index::StagedIndex>)->Self{
        Self{prepared_member:0,loose:None,source_root,origin,network_index,archive,selected:None,prepared:None,catalogue:None,disk_summary:None,disk_index:None,retained_sources:std::collections::BTreeMap::new(),volume_proofs:std::collections::BTreeMap::new(),title:None,forge_runtime:false,refresh_cursor:None,mounted_title:None}
    }
    /// Stage only immutable index metadata. All volume reads use the explicit
    /// LAN endpoint, never a local file with the same name.
    pub fn open_network(address:std::net::SocketAddrV4,path:&str,root:&Path)->io::Result<Self>{
        Self::open_network_with_options(address,path,root,crate::bananapipe::Bnp2Options::default())
    }
    pub fn open_network_with_options(address:std::net::SocketAddrV4,path:&str,root:&Path,options:crate::bananapipe::Bnp2Options)->io::Result<Self>{
        use crate::{bananapipe::{Bnp2File,Bnp2Location},storage::ReadSource};
        let mut source=Bnp2File::open(&Bnp2Location::new(address,path.to_owned())?.with_options(options))?;
        if !(128..=512*1024*1024).contains(&source.len()){return Err(io::Error::other("network index size bounds"));}
        let key=source.sha256()?;
        let (_,index)=crate::persistent_index::stage_verified(&mut source,root,key)?;
        let origin=crate::archive_origin::ArchiveOrigin::network(address,path,index.path.parent().ok_or_else(||io::Error::other("index root"))?.to_path_buf())?.with_network_options(options);
        let archive=PreparedArchive::open_origin(&index.path,origin.clone())?;
        let source_root=index.path.parent().ok_or_else(||io::Error::other("index root"))?.to_path_buf();
        Ok(Self::new(archive,source_root,origin,Some(index)))
    }
    /// Open only a candidate obtained from the current Banana Network catalogue.
    /// No local share, path translation or SMB lookup is used.
    pub fn open_network_candidate(address:std::net::SocketAddrV4,candidate:&crate::bananapipe::CatalogueFile,root:&Path)->io::Result<Self>{
        let session=Self::open_network(address,&candidate.path,root)?;
        if session.network_index.as_ref().is_none_or(|i|i.bytes!=candidate.size){
            return Err(io::Error::other("BNP2 catalogue index changed"));
        }
        Ok(session)
    }
    /// Return the real transport endpoints for the selected member's map.
    /// Caller may inspect or compare these with independently admitted copies.
    pub fn selected_source_endpoints(&self)->io::Result<std::collections::BTreeMap<u32,crate::storage::CopyEndpoint>>{
        let layout=self.selected.as_ref().and_then(|s|s.layout.as_ref()).ok_or_else(||io::Error::other("member not selected"))?;
        layout.volumes.iter().map(|v|Ok((v.id,self.origin.endpoint(&v.path)?))).collect()
    }
    pub fn network_index(&self)->Option<&crate::persistent_index::StagedIndex>{self.network_index.as_ref()}
    pub fn summary(&self)->Summary{self.archive.summary()}
    pub fn title_identity(&self)->Option<crate::title_cache::Title>{self.title}
    fn observe_title_identity(&mut self)->io::Result<crate::title_cache::Title>{
        let blocks=u32::try_from(self.archive.summary().chunks).map_err(io::Error::other)?;
        if blocks>4_000_000{return Err(io::Error::other("title chunk bitmap budget"));}
        let index=match &mut self.archive{PreparedArchive::Zstd(a)=>a.index_digest()?,PreparedArchive::Lz4(a)=>a.index_digest()?};
        Ok(crate::title_cache::Title{index,blocks})
    }
    /// Build the complete bounded geometry inventory before publishing it.
    /// No source bytes are decoded, written or executed by this operation.
    pub fn prepare_catalogue(&mut self,max_files:usize,max_blocks:usize)->io::Result<CatalogueSummary>{
        if self.mounted_title.is_some(){return Err(io::Error::other("close mounted title first"));}
        self.prepared=None;self.loose=None;
        self.title=None;self.forge_runtime=false;self.refresh_cursor=None;
        self.selected=None;
        self.catalogue=None;
        self.retained_sources.clear();self.volume_proofs.clear();
        self.disk_summary=None;
        self.disk_index=None;
        let catalogue=ArchiveCatalogue::build(&mut self.archive,max_files,max_blocks,true)?;
        let summary=catalogue.summary;
        self.title=Some(self.observe_title_identity()?);
        self.catalogue=Some(catalogue);
        Ok(summary)
    }
    /// Stage the validated original index on private fixed storage. Validate
    /// the complete catalogue in bounded member-sized windows without retaining
    /// the full file or block vectors. Subsequent queries use the staged handle.
    pub fn prepare_disk_catalogue(&mut self,root:&Path,max_files:usize,max_blocks:usize)->io::Result<CatalogueSummary>{
        if self.mounted_title.is_some(){return Err(io::Error::other("close mounted title first"));}
        self.prepared=None;self.loose=None;self.title=None;self.forge_runtime=false;self.refresh_cursor=None;self.selected=None;self.catalogue=None;self.disk_summary=None;self.disk_index=None;self.retained_sources.clear();self.volume_proofs.clear();
        let info=if let Some(index)=&self.network_index{
            if index.path.parent()!=Some(root.canonicalize()?.as_path()){return Err(io::Error::other("network index root changed"));}
            index.clone()
        }else{match &mut self.archive{
            PreparedArchive::Zstd(a)=>a.stage_index(root)?,
            PreparedArchive::Lz4(a)=>a.stage_index(root)?,
        }};
        let summary=ArchiveCatalogue::build(&mut self.archive,max_files,max_blocks,false)?.summary;
        self.title=Some(self.observe_title_identity()?);
        self.disk_summary=Some(summary);self.disk_index=Some(info);
        Ok(summary)
    }
    pub fn disk_index(&self)->Option<&crate::persistent_index::StagedIndex>{self.disk_index.as_ref()}
    /// Metadata-only layout comparison for the complete prepared archive.
    pub fn title_layout(&self,index:&Path)->io::Result<crate::title_layout::TitleLayout>{
        if self.catalogue_summary().is_none(){return Err(io::Error::other("archive catalogue not prepared"));}
        let volumes=match &self.archive{
            PreparedArchive::Zstd(a)=>a.declared_volumes(),
            PreparedArchive::Lz4(a)=>a.declared_volumes(),
        };
        if let Some(remote)=&self.network_index{
            crate::title_layout::TitleLayout::read_origin(&remote.path,self.summary(),&volumes,&self.origin)
        }else{crate::title_layout::TitleLayout::read(index,self.summary(),&volumes)}
    }
    pub fn catalogue_summary(&self)->Option<CatalogueSummary>{
        self.catalogue.as_ref().map(|c|c.summary).or(self.disk_summary)
    }
    pub fn page(&mut self,start:u64,limit:usize)->io::Result<Vec<ArchiveMember>>{
        if let Some(c)=&self.catalogue{
            if !(1..=64).contains(&limit)||start>c.entries.len()as u64{
                return Err(io::Error::new(io::ErrorKind::InvalidInput,"catalogue page bounds"));
            }
            let start=start as usize;
            return Ok(c.entries[start..start.saturating_add(limit).min(c.entries.len())]
                .iter().map(|e|e.entry.clone()).collect());
        }
        self.archive.member_page(start,limit)
    }
    /// Prepare a whole title once, using the existing immutable archive
    /// geometry and request/digest format. An existing map can be reused by
    /// equivalent sources after their volumes have been admitted.
    pub(crate) fn prepare_title_mount(&mut self,root:&Path,assets:crate::title_read_map::PreparedAssets,
        settings:crate::settings::Settings,mut gate:impl FnMut()->io::Result<()>)->io::Result<()>{
        use crate::{multivolume_manifest::MultiVolumeManifest,storage::{CopyMode,FileCopySet},
            title_read_map::{ReadMapStore,MountedTitle,matches_layout}};
        if self.mounted_title.is_some(){return Err(io::Error::other("title reader already open"));}
        if self.catalogue.is_none(){self.prepare_catalogue(250_000,crate::extent_inventory::MAX_EXTENTS)?;}
        let catalogue=self.catalogue.as_ref().ok_or_else(||io::Error::other("title catalogue missing"))?;
        let layout=PhysicalMemberLayout{logical_bytes:catalogue.summary.mapped_logical_bytes,
            volumes:catalogue.volumes.values().cloned().collect(),blocks:catalogue.blocks.clone()};
        let budget=layout.blocks.len();
        if budget==0||layout.volumes.len()>crate::prepared_volumes::MAX_ENDPOINTS{
            return Err(io::Error::other("title read map or endpoint budget"));
        }
        let title=self.title.ok_or_else(||io::Error::other("title identity missing"))?;
        let store=ReadMapStore::open(root,title.index)?;
        gate()?;
        let existing=store.load(settings,budget).map_err(io::Error::other)?;
        let new_map=existing.is_none();
        let map=if let Some(map)=existing{
            if !matches_layout(&map,&layout){return Err(io::Error::other("stored read map differs from archive map"));}
            map
        }else{
            // The chosen ordinary source establishes the byte baseline.
            // Full verification is explicit preparation, not foreground I/O.
            let mut expected=std::collections::BTreeMap::new();
            for v in &layout.volumes{
                gate()?;
                expected.insert(v.id,ensure_volume_proof(&mut self.volume_proofs,v,None,&self.origin).map_err(io::Error::other)?);
            }
            MultiVolumeManifest::from_title_proofs(&layout,&expected,settings,budget,&self.volume_proofs,&self.origin,&mut gate)
                .map_err(io::Error::other)?
        };
        // Open and admit each source once. All subsequent member changes take
        // these same handles from the owner, never implicitly fingerprint a
        // volume during gameplay. Copy admission remains the existing policy.
        let mut sources=std::collections::BTreeMap::new();
        for v in &layout.volumes{
            gate()?;
            let digest=map.volumes.iter().find(|m|m.id==v.id).ok_or_else(||io::Error::other("read map volume missing"))?;
            let endpoint=self.origin.endpoint(&v.path)?;
            let (copies,_)=FileCopySet::prepare_mixed_verified(&[endpoint],v.bytes,digest.sha256)?;
            if copies.mode()!=CopyMode::Single{return Err(io::Error::other("title source unavailable"));}
            sources.insert(v.id,copies);
        }
        gate()?;
        let mounted=MountedTitle::new(map,catalogue.entries.iter().map(|e|e.entry.clone()),assets,!new_map)?;
        if new_map{store.publish(&mounted.map,settings,budget)?;}
        self.volume_proofs.clear();
        self.retained_sources=sources;
        self.forge_runtime=self.archive.summary().format==Format::Zstd;
        self.mounted_title=Some(mounted);
        Ok(())
    }
    /// Consume an unpublished reader so failed or interrupted verification
    /// cannot expose a partially paired title. Reuse its original map and
    /// open handles. Loose assets remain those of the primary preparation.
    pub fn with_local_replica(mut self,index:&Path,mut gate:impl FnMut()->io::Result<()>)->io::Result<Self>{
        use crate::storage::{CopyEndpoint,CopyMode,CopyRefresh};
        gate()?;
        if self.mounted_title.is_none()||self.prepared.is_some()||self.retained_sources.is_empty()
            ||self.retained_sources.len()>crate::prepared_volumes::MAX_ENDPOINTS/2{
            return Err(io::Error::other("dual reader unavailable or endpoint limit exceeded"));
        }
        let mut replica=Self::open(index)?;
        if Some(replica.observe_title_identity()?)!=self.title{
            return Err(io::Error::other("local and primary archive indexes differ"));
        }
        let catalogue=self.catalogue.as_ref().ok_or_else(||io::Error::other("title catalogue missing"))?;
        for (id,set) in &mut self.retained_sources{
            gate()?;
            let volume=catalogue.volumes.get(id).ok_or_else(||io::Error::other("volume missing"))?;
            let relative=volume.path.strip_prefix(&self.source_root).map_err(io::Error::other)?;
            let path=replica.source_root.join(relative);
            if path.canonicalize()?!=path||!std::fs::symlink_metadata(&path)?.is_file()
                ||set.mode()!=CopyMode::Single||set.pending_count()!=0
                ||!set.queue_candidate(CopyEndpoint::Local(path))?{
                return Err(io::Error::other("invalid or duplicate local volume"));
            }
            loop{
                gate()?;
                match set.refresh_step(){
                    CopyRefresh::Checking{..}=>continue,
                    CopyRefresh::Added if set.mode()==CopyMode::Dual=>break,
                    _=>return Err(io::Error::other(format!("local volume {id} failed dual verification"))),
                }
            }
        }
        gate()?;
        Ok(self)
    }

    /// The complete ordinary title is available through the application
    /// owner, not yet through a native filesystem mount.
    pub fn read_map_reused(&self)->Option<bool>{self.mounted_title.as_ref().map(|m|m.map_reused)}
    pub fn mounted_title_files(&self)->Option<usize>{self.mounted_title.as_ref().map(|m|m.files())}
    pub fn mounted_title_stat(&self,path:&str)->io::Result<crate::title_mount::Node>{
        self.mounted_title.as_ref().ok_or_else(||io::Error::other("title reader not open"))?
            .stat(path).ok_or_else(||io::Error::new(io::ErrorKind::NotFound,"title path not found"))
    }
    pub fn mounted_title_directory(&self,path:&str,after:Option<&str>,limit:usize)
        ->io::Result<Vec<crate::title_mount::DirectoryEntry>>{
        self.mounted_title.as_ref().ok_or_else(||io::Error::other("title reader not open"))?.directory_page(path,after,limit)
    }
    pub fn read_mounted_file(&mut self,controller:&mut crate::controller::Controller<'_>,
        path:&str,offset:u64,length:usize,pressure:bool)->io::Result<Vec<u8>>{
        use crate::{title_read_map::MountedEntry,prepared_volumes::PreparedVolumes,
            multivolume_manifest::MultiVolumeManifest,storage::CopyMode};
        let mount=self.mounted_title.as_ref().ok_or_else(||io::Error::other("title reader not mounted"))?;
        let (size,entry)=mount.file(path).ok_or_else(||io::Error::new(io::ErrorKind::NotFound,"title file not found"))?;
        if length>crate::application_data::MAX_READ||offset.checked_add(length as u64).is_none_or(|end|end>size){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"mounted file range"));
        }
        if length==0{return Ok(Vec::new());}
        let ordinal=match entry{
            MountedEntry::Loose(path)=>return mount.read_loose(&path,offset,length),
            MountedEntry::Packed(ordinal)=>ordinal,
        };
        if self.selected.as_ref().is_some_and(|s|s.entry.ordinal==ordinal)&&self.prepared.is_some(){
            return self.read_selected(controller,offset,length,pressure).map_err(io::Error::other);
        }
        // Select the range from the fixed map; no digest generation or
        // decoder preflight is allowed in this foreground selection path.
        let item=self.catalogue.as_ref().and_then(|c|c.entries.get(ordinal as usize))
            .ok_or_else(||io::Error::other("mounted file catalogue changed"))?;
        let range=item.range.clone();
        let budget=range.len();
        if budget==0{return Err(io::Error::other("empty packed member"));}
        let blocks=mount.map.blocks.get(range).ok_or_else(||io::Error::other("mounted member map bounds"))?.to_vec();
        let ids=blocks.iter().map(|b|b.volume).collect::<std::collections::BTreeSet<_>>();
        let volumes=mount.map.volumes.iter().filter(|v|ids.contains(&v.id)).copied().collect::<Vec<_>>();
        let manifest=MultiVolumeManifest{logical_length:size,volumes,blocks};
        let layout=self.select_retaining_sources_inner(ordinal,budget)?.layout.as_ref().ok_or_else(||io::Error::other("mounted member layout"))?.clone();
        let mut endpoints=std::collections::BTreeMap::new();
        for v in &manifest.volumes{
            let set=self.retained_sources.get(&v.id).filter(|s|s.matches_identity(v.length,v.sha256))
                .ok_or_else(||io::Error::other("mounted source admission lost; reopen title"))?;
            if set.mode()==CopyMode::Unavailable{return Err(io::Error::other("mounted volume unavailable"));}
            endpoints.insert(v.id,set.endpoints().to_vec());
        }
        let mut prepared=PreparedVolumes::prepare_reusing(&endpoints,manifest,controller.current_settings(),budget,&mut self.retained_sources)
            .map_err(io::Error::other)?;
        let title=self.title.ok_or_else(||io::Error::other("mounted title identity missing"))?;
        prepared.bind_title(title,layout.blocks.iter().map(|b|b.ordinal).collect()).map_err(io::Error::other)?;
        if self.forge_runtime{prepared.enable_forge_runtime().map_err(io::Error::other)?;}
        self.prepared_member=next_prepared_member()?;
        self.prepared=Some(prepared);
        self.read_selected(controller,offset,length,pressure).map_err(io::Error::other)
    }
    pub fn selected(&self)->Option<&SelectedArchiveMember>{self.selected.as_ref()}
    fn title_source_sets(&self)->impl Iterator<Item=(&u32,&crate::storage::FileCopySet)>{
        self.retained_sources.iter().chain(self.prepared.iter().flat_map(|p|p.source_sets()))
    }
    /// No source I/O: observations can be stale until a read or refresh.
    /// SSD assistance is deliberately excluded from full-replica counts.
    pub fn title_source_status(&self)->Option<TitleSourceStatus>{
        use crate::storage::CopyMode;
        let referenced=self.catalogue_summary()?.referenced_volumes;
        let mut status=TitleSourceStatus{referenced,verified:0,available:0,pending:0,missing_copies:0,mode:None};
        let mut minimum=3;
        for (_,set) in self.title_source_sets(){
            status.verified+=1;
            status.pending+=set.pending_count();
            status.missing_copies+=set.available().iter().filter(|&&a|!a).count();
            let count=match set.mode(){
                CopyMode::Unavailable=>0,CopyMode::Single=>1,CopyMode::Dual=>2,CopyMode::MultiSource=>3,
            };
            status.available+=usize::from(count>0);
            minimum=minimum.min(count);
        }
        if referenced>0&&status.verified as u64==referenced{
            status.mode=Some(match minimum{
                0=>CopyMode::Unavailable,1=>CopyMode::Single,2=>CopyMode::Dual,_=>CopyMode::MultiSource,
            });
        }
        Some(status)
    }
    /// Fair, bounded maintenance across both current and dormant members'
    /// retained verified volume sets. At most one existing refresh step.
    pub fn refresh_title_sources(&mut self)->Option<crate::storage::CopyRefresh>{
        self.refresh_volume_step(false)
    }
    /// Skip healthy volumes during automatic recovery. Keep the same round-robin cursor.
    pub fn recover_missing_source(&mut self)->Option<crate::storage::CopyRefresh>{
        self.refresh_volume_step(true)
    }
    fn refresh_volume_step(&mut self,missing_only:bool)->Option<crate::storage::CopyRefresh>{
        let id=self.title_source_sets()
            .filter(|(_,set)|!missing_only||set.pending_count()>0||set.available().contains(&false))
            .map(|(&id,_)|id)
            .min_by_key(|&id|(self.refresh_cursor.is_some_and(|cursor|id<=cursor),id))?;
        self.refresh_cursor=Some(id);
        if let Some(set)=self.retained_sources.get_mut(&id){return Some(set.refresh_step());}
        self.prepared.as_mut()?.refresh_volume(id)
    }
    /// Aggregate actual completed verified reads for the selected member by
    /// endpoint class. No paths, addresses, identities or file names returned.
    pub fn selected_copy_io(&self)->Option<[(u64,u64,u64);2]>{
        let prepared=self.prepared.as_ref()?;
        let mut totals=[(0u64,0u64,0u64);2];
        for (_,set) in prepared.source_sets(){
            for (endpoint,stats) in set.endpoints().iter().zip(set.statistics()){
                let index=usize::from(matches!(endpoint,crate::storage::CopyEndpoint::BananaPipe(_)));
                let t=&mut totals[index];
                t.0=t.0.saturating_add(stats.completed_ranges);
                t.1=t.1.saturating_add(stats.verified_bytes);
                t.2=t.2.saturating_add(stats.failed_ranges);
            }
        }
        Some(totals)
    }
    /// Explicit opt-in for already verified immutable Forge ZSTD archives.
    /// A prepared title geometry and full volume/copy admission are required.
    /// Same-length silent media changes are not detected by runtime SHA-256;
    /// the owner must invalidate/rebuild on revision change or suspected damage.
    pub fn enable_forge_runtime(&mut self)->Result<(),crate::controller::Error>{
        use crate::controller::Error;
        if self.archive.summary().format!=Format::Zstd||self.title.is_none(){return Err(Error::Integrity);}
        self.prepared.as_mut().ok_or(Error::Integrity)?.enable_forge_runtime()?;
        self.forge_runtime=true;Ok(())
    }
    pub fn forge_runtime_enabled(&self)->bool{self.forge_runtime}
    pub fn prepared_mode(&self)->Option<crate::storage::CopyMode>{
        self.prepared.as_ref().map(|p|p.mode())
    }
    /// Attach explicit ordinary replicas to the selected member. Trusted
    /// fingerprints must come from an independent source. Missing fingerprints
    /// never imply trust. The existing Controller remains the sole cache owner.
    pub fn initialize_selected(&mut self,expected:&std::collections::BTreeMap<u32,crate::disk_cache::Key>,
        extra:&std::collections::BTreeMap<u32,Vec<crate::storage::CopyEndpoint>>,
        settings:crate::settings::Settings,record_budget:usize)
        ->Result<crate::storage::CopyMode,crate::controller::Error>{
        if self.mounted_title.is_some(){return Err(crate::controller::Error::Integrity);}
        self.prepared=None;self.retained_sources.clear();self.volume_proofs.clear();self.refresh_cursor=None;
        self.initialize_selected_reusing(expected,extra,settings,record_budget)
    }
    /// Reuse source handles for a member change in a single immutable title session.
    /// The caller must not change its authorized endpoint set during that session.
    pub fn initialize_selected_reusing(&mut self,expected:&std::collections::BTreeMap<u32,crate::disk_cache::Key>,
        extra:&std::collections::BTreeMap<u32,Vec<crate::storage::CopyEndpoint>>,
        settings:crate::settings::Settings,record_budget:usize)
        ->Result<crate::storage::CopyMode,crate::controller::Error>{
        if self.mounted_title.is_some(){return Err(crate::controller::Error::Integrity);}
        use crate::{controller::Error,multivolume_manifest::MultiVolumeManifest,
            prepared_volumes::PreparedVolumes};
        if let Some(prepared)=self.prepared.take(){self.retained_sources.extend(prepared.into_sources());}
        let layout=self.selected.as_ref().and_then(|s|s.layout.as_ref()).ok_or(Error::Integrity)?;
        let mut digests=std::collections::BTreeMap::new();
        let mut endpoints=std::collections::BTreeMap::new();
        for v in &layout.volumes{
            digests.insert(v.id,*expected.get(&v.id).ok_or(Error::Integrity)?);
            let mut candidates=vec![self.origin.endpoint(&v.path)?];
            if let Some(other)=extra.get(&v.id){candidates.extend(other.iter().cloned());}
            endpoints.insert(v.id,candidates);
        }
        for v in &layout.volumes{
            let digest=*digests.get(&v.id).ok_or(Error::Integrity)?;
            ensure_volume_proof(&mut self.volume_proofs,v,Some(digest),&self.origin)?;
        }
        let manifest=MultiVolumeManifest::from_volume_proofs(layout,&digests,settings,record_budget,&self.volume_proofs,&self.origin)?;
        let mut prepared=PreparedVolumes::prepare_reusing(&endpoints,manifest,settings,record_budget,&mut self.retained_sources)?;
        if let Some(title)=self.title{
            prepared.bind_title(title,layout.blocks.iter().map(|b|b.ordinal).collect())?;
        }
        if self.forge_runtime{prepared.enable_forge_runtime()?;}
        let mode=prepared.mode();
        self.prepared_member=next_prepared_member()?;
        self.prepared=Some(prepared);
        Ok(mode)
    }
    /// Explicit selected-source byte baseline for comparing ordinary replicas.
    /// Establishes equality to the chosen local or LAN files, not authenticity.
    /// The caller must keep the archive immutable. Full volumes are read.
    pub fn initialize_selected_local_baseline(&mut self,settings:crate::settings::Settings,record_budget:usize)
        ->Result<crate::storage::CopyMode,crate::controller::Error>{
        if self.mounted_title.is_some(){return Err(crate::controller::Error::Integrity);}
        self.prepared=None;self.retained_sources.clear();self.volume_proofs.clear();self.refresh_cursor=None;
        self.initialize_selected_local_reusing(settings,record_budget)
    }
    pub fn initialize_selected_local_reusing(&mut self,settings:crate::settings::Settings,record_budget:usize)
        ->Result<crate::storage::CopyMode,crate::controller::Error>{
        if self.mounted_title.is_some(){return Err(crate::controller::Error::Integrity);}
        use crate::controller::Error;
        let layout=self.selected.as_ref().and_then(|s|s.layout.as_ref()).ok_or(Error::Integrity)?;
        let mut expected=std::collections::BTreeMap::new();
        for v in &layout.volumes{
            expected.insert(v.id,ensure_volume_proof(&mut self.volume_proofs,v,None,&self.origin)?);
        }
        self.initialize_selected_reusing(&expected,&std::collections::BTreeMap::new(),settings,record_budget)
    }
    /// Stage a new primary for the same immutable ordinary archive.
    /// The caller retains the old session until this returns successfully.
    /// Match all previously established volume proofs, not just metadata.
    /// The current member is prepared without changing Controller state.
    /// Unseen volumes remain subject to the existing admission policy.
    pub fn verified_replacement(&self,mut next:Self,settings:crate::settings::Settings,
        record_budget:usize,retain_replicas:bool)->Result<Self,crate::controller::Error>{
        if self.mounted_title.is_some(){return Err(crate::controller::Error::Integrity);}
        use crate::{controller::Error,storage::CopyMode};
        let title=self.title.ok_or(Error::Integrity)?;
        if next.title!=Some(title)||self.summary()!=next.summary()||self.prepared.is_none(){
            return Err(Error::Integrity);
        }
        let selected=self.selected.as_ref().ok_or(Error::Integrity)?;
        let volumes=match &next.archive{
            PreparedArchive::Zstd(a)=>a.declared_volumes(),
            PreparedArchive::Lz4(a)=>a.declared_volumes(),
        };
        let mut expected=std::collections::BTreeMap::new();
        for (&id,proof) in &self.volume_proofs{
            let (path,bytes)=volumes.get(id as usize).ok_or(Error::Integrity)?;
            let v=PhysicalVolume{id,path:path.clone(),bytes:*bytes};
            if !proof.matches(*bytes,None){return Err(Error::Integrity);}
            let digest=ensure_volume_proof(&mut next.volume_proofs,&v,Some(proof.digest()),&next.origin)?;
            expected.insert(id,digest);
        }
        let entry=next.select_retaining_sources(selected.entry.ordinal,record_budget)?;
        if entry.entry!=selected.entry{return Err(Error::Integrity);}
        let ids=entry.layout.as_ref().ok_or(Error::Integrity)?.volumes.iter().map(|v|v.id).collect::<Vec<_>>();
        let mode=next.initialize_selected_reusing(&expected,&std::collections::BTreeMap::new(),settings,record_budget)?;
        if mode!=CopyMode::Single{return Err(Error::Integrity);}
        // Existing authorized copies can be proposed again, but are admitted
        // only by the existing idle verification path. No new paths discovered.
        if retain_replicas{
            for id in ids{
                if let Some((_,set))=self.title_source_sets().find(|(v,_)|**v==id){
                    for endpoint in set.authorized_endpoints(){
                        // The limit is intentional; the new primary remains
                        // usable even if all old replicas cannot be queued.
                        if next.queue_selected_replica(id,endpoint.clone()).is_err(){break;}
                    }
                }
            }
        }
        Ok(next)
    }
    /// Process-local identity of the prepared member, not a credential.
    pub fn prepared_member_identity(&self)->Option<u64>{
        (self.prepared_member!=0&&(self.prepared.is_some()||self.loose.is_some())).then_some(self.prepared_member)
    }
    pub fn loose_prepared(&self)->bool{self.loose.is_some()}
    /// Explicit selected-source baseline for one loose member. No external
    /// authenticity claim. The immutable archive name must stay below its
    /// selected source root, and local symlinks are refused component-wise.
    /// No packed map, SSD admission, decoder work or automatic loose replicas.
    pub fn initialize_selected_loose(&mut self)->io::Result<()>{
        if self.mounted_title.is_some(){return Err(io::Error::other("use mounted file read interface"));}
        use crate::storage::{VolumeProof,MAX_PROOF_WINDOWS};
        if self.loose.is_some(){return Ok(());}
        if self.title.is_none(){return Err(io::Error::other("archive not prepared"));}
        let entry=&self.selected.as_ref().ok_or_else(||io::Error::other("no selected member"))?.entry;
        if entry.packed||entry.length==0{return Err(io::Error::other("nonempty loose member required"));}
        let mut path=self.source_root.clone();
        for part in entry.name.split('/'){
            if part.is_empty()||part=="."||part==".."||part.chars().any(|c|c=='\\'||c==':'||c.is_control()){
                return Err(io::Error::other("unsafe loose member path"));
            }
            path.push(part);
            if !self.origin.is_network()&&std::fs::symlink_metadata(&path)?.file_type().is_symlink(){
                return Err(io::Error::other("loose member symlink"));
            }
        }
        if !self.origin.is_network(){
            path=path.canonicalize()?;
            if !path.starts_with(&self.source_root){return Err(io::Error::other("loose member outside root"));}
        }
        let mut source=self.origin.open(&path)?;
        if source.len()!=entry.length{return Err(io::Error::other("loose member length mismatch"));}
        let proof=VolumeProof::build(&mut source,None,MAX_PROOF_WINDOWS)?;
        self.prepared_member=next_prepared_member()?;
        self.loose=Some(LooseMember{source,proof});Ok(())
    }
    pub fn cancel_pending_candidates(&mut self)->usize{
        self.retained_sources.values_mut().map(crate::storage::FileCopySet::cancel_candidates).sum::<usize>()+
            self.prepared.as_mut().map_or(0,crate::prepared_volumes::PreparedVolumes::cancel_candidates)
    }
    pub fn read_selected(&mut self,controller:&mut crate::controller::Controller<'_>,
        offset:u64,length:usize,pressure:bool)->Result<Vec<u8>,crate::controller::Error>{
        if let Some(loose)=self.loose.as_mut(){
            // The system owns this ordinary direct read. Never submit it to
            // workers or count it as a packed cache hit.
            if length>1024*1024{return Err(crate::controller::Error::Budget);}
            let mut out=vec![0;length];
            loose.proof.reader(&mut loose.source)?.read(offset,&mut out)?;
            return Ok(out);
        }
        self.prepared.as_mut().ok_or(crate::controller::Error::Integrity)?
            .read(controller,offset,length,pressure)
    }
    /// Deliver multiple catalogue members in request order using the existing
    /// source handles and Controller. Execution is serialized; all ranges
    /// are checked before the first payload read. A failed delivery returns
    /// no partial results, but source observations may have advanced.
    pub fn read_member_batch(&mut self,controller:&mut crate::controller::Controller<'_>,
        requests:&[MemberRead],config:&MemberBatchConfig<'_>)->io::Result<Vec<Vec<u8>>>{
        if self.mounted_title.is_some(){return Err(io::Error::other("use mounted file read interface"));}
        const MAX_REQUESTS:usize=16;
        const MAX_TOTAL:usize=4*1024*1024;
        let invalid=||io::Error::new(io::ErrorKind::InvalidInput,"member batch bounds");
        let catalogue=self.catalogue_summary().ok_or_else(||io::Error::other("archive catalogue not prepared"))?;
        if !(1..=MAX_REQUESTS).contains(&requests.len())||
            !(1..=1_000_000).contains(&config.record_budget){return Err(invalid());}
        let mut total=0usize;
        for request in requests{
            total=total.checked_add(request.length).ok_or_else(invalid)?;
            if total>MAX_TOTAL||!(1..=crate::application_data::MAX_READ).contains(&request.length)||
                request.ordinal>=catalogue.files{return Err(invalid());}
            let entry=self.page(request.ordinal,1)?.pop().ok_or_else(invalid)?;
            if request.offset.checked_add(request.length as u64).is_none_or(|end|end>entry.length){
                return Err(invalid());
            }
        }
        // Validate every distinct member's geometry and required reference
        // digests before changing the current selection or reading payloads.
        let mut checked=std::collections::BTreeSet::new();
        for request in requests{
            if checked.insert(request.ordinal){
                let next=self.stage_selection(request.ordinal,config.record_budget)?;
                if let Some(layout)=next.layout{
                    if layout.volumes.iter().any(|v|!config.expected.contains_key(&v.id)){
                        return Err(io::Error::new(io::ErrorKind::InvalidInput,"member volume digest missing"));
                    }
                }
            }
        }
        let mut results=Vec::with_capacity(requests.len());
        let mut current=None;
        for request in requests{
            if current!=Some(request.ordinal){
                let packed=self.select_retaining_sources(request.ordinal,config.record_budget)?.entry.packed;
                if packed{
                    self.initialize_selected_reusing(config.expected,config.replicas,config.settings,config.record_budget)
                        .map_err(io::Error::other)?;
                }else{self.initialize_selected_loose()?;}
                current=Some(request.ordinal);
            }
            let bytes=self.read_selected(controller,request.offset,request.length,config.pressure)
                .map_err(io::Error::other)?;
            if bytes.len()!=request.length{return Err(io::Error::other("incomplete member read"));}
            results.push(bytes);
        }
        Ok(results)
    }
    pub fn queue_selected_replica(&mut self,volume:u32,endpoint:crate::storage::CopyEndpoint)->io::Result<bool>{
        self.prepared.as_mut().ok_or_else(||io::Error::other("member not prepared"))?.queue_replica(volume,endpoint)
    }
    pub fn selected_copy_statistics(&self)->Vec<(u32,usize,bool,bool,crate::storage::CopyStatistics)>{
        self.prepared.as_ref().map_or_else(Vec::new,|p|p.copy_statistics())
    }
    pub fn selected_pending_count(&self)->usize{
        self.prepared.as_ref().map_or(0,|p|p.pending_count())
    }
    pub fn assist_selected(&mut self,controller:&mut crate::controller::Controller<'_>,offset:u64,length:usize)
        ->Result<(usize,usize,usize),crate::controller::Error>{
        self.prepared.as_mut().ok_or(crate::controller::Error::Integrity)?.assist(controller,offset,length)
    }
    pub fn refresh_selected(&mut self)->Option<crate::storage::CopyRefresh>{
        self.prepared.as_mut().map(|p|p.refresh_step())
    }
    /// Publish the new selection only after complete physical geometry
    /// validation. No extraction, source mutation or implicit trust.
    pub fn select(&mut self,ordinal:u64,record_budget:usize)->io::Result<&SelectedArchiveMember>{
        if self.mounted_title.is_some(){return Err(io::Error::other("use mounted file read interface"));}
        let next=self.stage_selection(ordinal,record_budget)?;
        self.retained_sources.clear();self.volume_proofs.clear();self.refresh_cursor=None;
        Ok(self.publish_selection(next))
    }
    pub fn select_retaining_sources(&mut self,ordinal:u64,record_budget:usize)->io::Result<&SelectedArchiveMember>{
        if self.mounted_title.is_some(){return Err(io::Error::other("use mounted file read interface"));}
        self.select_retaining_sources_inner(ordinal,record_budget)
    }
    fn select_retaining_sources_inner(&mut self,ordinal:u64,record_budget:usize)->io::Result<&SelectedArchiveMember>{
        if self.selected.as_ref().is_some_and(|s|s.entry.ordinal==ordinal&&
            s.layout.as_ref().is_none_or(|l|l.blocks.len()<=record_budget))&&
            (1..=1_000_000).contains(&record_budget){
            // Preserve a previously prepared member on repeated selection.
            return Ok(self.selected.as_ref().expect("selected member"));
        }
        let next=self.stage_selection(ordinal,record_budget)?;
        if let Some(prepared)=self.prepared.take(){
            self.retained_sources.extend(prepared.into_sources());
            let mut used=0usize;
            self.retained_sources.retain(|_,set|{let n=set.endpoints().len()+set.pending_count();
                if used.saturating_add(n)>crate::prepared_volumes::MAX_ENDPOINTS{false}else{used+=n;true}});
        }
        Ok(self.publish_selection(next))
    }
    fn publish_selection(&mut self,next:SelectedArchiveMember)->&SelectedArchiveMember{
        self.prepared=None;self.loose=None;
        self.selected.insert(next)
    }
    fn stage_selection(&mut self,ordinal:u64,record_budget:usize)->io::Result<SelectedArchiveMember>{
        if !(1..=1_000_000).contains(&record_budget){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"record budget"));
        }
        if let Some(c)=&self.catalogue{
            return c.selection(ordinal,record_budget);
        }
        let entry=self.page(ordinal,1)?.pop()
            .ok_or_else(||io::Error::new(io::ErrorKind::NotFound,"archive member not found"))?;
        let layout=if entry.packed&&entry.length>0{
            let map=self.archive.catalogue_layout(&entry,record_budget)?;
            if map.logical_bytes!=entry.length{
                return Err(io::Error::new(io::ErrorKind::InvalidData,"selected logical length changed"));
            }
            Some(map)
        }else{None};
        Ok(SelectedArchiveMember{entry,layout})
    }
}
fn ensure_volume_proof(proofs:&mut std::collections::BTreeMap<u32,crate::storage::VolumeProof>,
    v:&PhysicalVolume,expected:Option<crate::disk_cache::Key>,origin:&crate::archive_origin::ArchiveOrigin)->Result<crate::disk_cache::Key,crate::controller::Error>{
    use crate::{controller::Error,storage::{VolumeProof,MAX_PROOF_WINDOWS}};
    if let Some(p)=proofs.get(&v.id).filter(|p|p.matches(v.bytes,expected)){return Ok(p.digest());}
    proofs.remove(&v.id);
    let used=proofs.values().map(VolumeProof::count).sum::<usize>();
    let mut file=origin.open(&v.path)?;
    if file.len()!=v.bytes{return Err(Error::Integrity);}
    let proof=VolumeProof::build(&mut file,expected,MAX_PROOF_WINDOWS.saturating_sub(used))?;
    let digest=proof.digest();proofs.insert(v.id,proof);Ok(digest)
}
/// Prepare local metadata once, then select an ordinary member explicitly.
pub enum PreparedArchive{
    Zstd(Box<crate::archive_envelope::PreparedArchive>),
    Lz4(Box<crate::lz4_manifest_audit::PreparedArchive>),
}
impl PreparedArchive{
    pub fn open(index:&Path)->io::Result<Self>{Self::open_origin(index,crate::archive_origin::ArchiveOrigin::Local)}
    fn open_origin(index:&Path,origin:crate::archive_origin::ArchiveOrigin)->io::Result<Self>{
        match identify(index)?{
            Format::Zstd=>Ok(Self::Zstd(Box::new(crate::archive_envelope::PreparedArchive::open_origin(index,origin)?))),
            Format::Lz4=>Ok(Self::Lz4(Box::new(crate::lz4_manifest_audit::PreparedArchive::open_origin(index,origin)?))),
        }
    }
    pub fn summary(&self)->Summary{
        match self{
            Self::Zstd(a)=>zstd_summary(a.summary()),
            Self::Lz4(a)=>lz4_summary(&a.summary()),
        }
    }
    pub fn member_page(&mut self,start:u64,limit:usize)->io::Result<Vec<ArchiveMember>>{
        match self{
            Self::Zstd(a)=>a.member_page(start,limit),
            Self::Lz4(a)=>a.member_page(start,limit),
        }
    }
    fn catalogue_layout(&mut self,entry:&ArchiveMember,budget:usize)->io::Result<PhysicalMemberLayout>{
        match self{
            Self::Zstd(a)=>a.physical_member_layout(&entry.name,budget),
            Self::Lz4(a)=>a.catalogue_member_layout(entry,budget),
        }
    }
    pub fn member_length(&mut self,name:&str)->io::Result<Option<u64>>{
        match self{Self::Zstd(a)=>a.member_length(name),Self::Lz4(a)=>a.member_length(name)}
    }
    /// The single volume holding a packed member, and its logical block map.
    /// Feed both to `FileManifest::from_reference`; this trusts no payload.
    pub fn member_layout(&mut self,name:&str,record_budget:usize)
        ->io::Result<(PathBuf,Vec<crate::prepared_file::BlockLayout>)>{
        match self{
            Self::Zstd(a)=>a.member_layout(name,record_budget),
            Self::Lz4(a)=>a.member_layout(name,record_budget),
        }
    }
    /// Physical layout across referenced volumes, preserving logical order.
    /// No payload reads or hash trust are implied by this metadata.
    pub fn physical_member_layout(&mut self,name:&str,record_budget:usize)->io::Result<PhysicalMemberLayout>{
        match self{
            Self::Zstd(a)=>a.physical_member_layout(name,record_budget),
            Self::Lz4(a)=>a.physical_member_layout(name,record_budget),
        }
    }
    pub fn open_member(self,name:&str,loose:Option<&Path>)->io::Result<Reader>{
        match self{
            Self::Zstd(a)=>{
                if loose.is_some(){return Err(io::Error::new(io::ErrorKind::InvalidInput,"ZSTD has no loose member option"));}
                Ok(Reader::Zstd(Box::new(a.open_member(name)?)))
            }
            Self::Lz4(a)=>Ok(Reader::Lz4(Box::new(a.open_member(name,loose)?))),
        }
    }
}
/// A reusable local offline session. The source must stay immutable.
/// No writes, mounting, transport or runtime integration.
pub enum Reader{
    Zstd(Box<crate::archive_envelope::OfflineFileReader>),
    Lz4(Box<crate::lz4_manifest_audit::OfflineFileReader>),
}
impl Reader{
    pub fn open(index:&Path,name:&str)->io::Result<Self>{Self::open_with_loose(index,name,None)}
    pub fn open_with_loose(index:&Path,name:&str,loose:Option<&Path>)->io::Result<Self>{
        PreparedArchive::open(index)?.open_member(name,loose)
    }
    /// Change the selected ordinary packed member without reopening the
    /// entire local archive. Input remains immutable for the session.
    pub fn select_member(&mut self,name:&str)->io::Result<()>{
        match self{Self::Zstd(r)=>r.select_member(name),Self::Lz4(r)=>r.select_member(name)}
    }
    pub fn format(&self)->Format{match self{Self::Zstd(_)=>Format::Zstd,Self::Lz4(_)=>Format::Lz4}}
    pub fn len(&self)->u64{match self{Self::Zstd(r)=>r.len(),Self::Lz4(r)=>r.len()}}
    pub fn is_empty(&self)->bool{self.len()==0}
    pub fn failed(&self)->bool{match self{Self::Zstd(r)=>r.failed(),Self::Lz4(r)=>r.failed()}}
    pub fn read(&mut self,offset:u64,length:usize)->io::Result<Vec<u8>>{
        match self{Self::Zstd(r)=>r.read(offset,length),Self::Lz4(r)=>r.read(offset,length)}
    }
    /// Read into reusable caller scratch. Do not consume it on error.
    pub fn read_into(&mut self,offset:u64,out:&mut[u8])->io::Result<()>{
        match self{Self::Zstd(r)=>r.read_into(offset,out),Self::Lz4(r)=>r.read_into(offset,out)}
    }
}
/// A fixed member of an explicitly chosen ordinary local archive, exposed
/// through the same read-only interface as other host data sources.
/// Reopen repeats validation and checks the original logical length.
/// This adapter does not authenticate data or provide interchangeable replicas.
pub struct MemberSource{
    index:PathBuf,
    member:String,
    loose:Option<PathBuf>,
    length:u64,
    format:Format,
    reader:Option<Reader>,
}
impl MemberSource{
    pub fn open(index:&Path,member:&str,loose:Option<&Path>)->io::Result<Self>{
        let reader=Reader::open_with_loose(index,member,loose)?;
        Ok(Self{index:index.to_path_buf(),member:member.to_owned(),
            loose:loose.map(Path::to_path_buf),length:reader.len(),format:reader.format(),
            reader:Some(reader)})
    }
    pub fn format(&self)->Format{self.format}
    pub fn connected(&self)->bool{self.reader.as_ref().is_some_and(|r|!r.failed())}
}
impl ReadSource for MemberSource{
    fn len(&self)->u64{self.length}
    fn read_exact_at(&mut self,offset:u64,out:&mut[u8])->io::Result<()>{
        if out.len()>16*1024*1024||offset.checked_add(out.len()as u64)
            .is_none_or(|end|end>self.length){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"offline member range"));
        }
        let reader=self.reader.as_mut().ok_or_else(||
            io::Error::new(io::ErrorKind::NotConnected,"offline member requires reopen"))?;
        match reader.read_into(offset,out){
            Ok(())=>Ok(()),
            Err(e)=>{if reader.failed(){self.reader=None;}Err(e)}
        }
    }
    fn reopen(&mut self)->io::Result<()>{
        self.reader=None;
        let reader=Reader::open_with_loose(&self.index,&self.member,self.loose.as_deref())?;
        if reader.len()!=self.length||reader.format()!=self.format{
            return Err(io::Error::new(io::ErrorKind::InvalidData,"archive member format or length changed"));
        }
        self.reader=Some(reader);
        Ok(())
    }
}
/// One-shot wrapper. No partial output is returned on errors.
pub fn read_range(index:&Path,name:&str,offset:u64,length:usize)->io::Result<Vec<u8>>{
    if length>16*1024*1024{return Err(io::Error::new(io::ErrorKind::InvalidInput,"offline range limit"));}
    Reader::open(index,name)?.read(offset,length)
}

/// Result of comparing an ordinary local archive member against an
/// independently supplied original regular file. Timings include file I/O,
/// decompression and comparison; not a device throughput benchmark.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct Comparison{
    pub bytes:u64,
    pub windows:u64,
    pub elapsed_us:u64,
}
/// Read-only byte comparison using bounded, reused scratch. The caller must
/// keep both inputs immutable throughout. No output file is created.
pub fn compare_member(reader:&mut Reader,original:&Path,window:usize)->io::Result<Comparison>{
    let mut scratch=ComparisonScratch::new(window)?;
    scratch.compare(reader,original)
}
/// Reusable bounded buffers for read-only ordinary-file comparisons.
pub struct ComparisonScratch{
    window:usize,
    actual:Vec<u8>,
    expected:Vec<u8>,
}
impl ComparisonScratch{
    pub fn new(window:usize)->io::Result<Self>{
        if !(1..=16*1024*1024).contains(&window){
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"comparison window"));
        }
        Ok(Self{window,actual:Vec::new(),expected:Vec::new()})
    }
    pub fn compare(&mut self,reader:&mut Reader,original:&Path)->io::Result<Comparison>{
    let window=self.window;
    let mut file=FileSource::open(original)?;
    let length=reader.len();
    if file.len()!=length{
        return Err(io::Error::new(io::ErrorKind::InvalidData,"member and original lengths differ"));
    }
    let start=std::time::Instant::now();
    let capacity=length.min(window as u64)as usize;
    self.actual.resize(capacity,0);
    self.expected.resize(capacity,0);
    let actual=&mut self.actual;
    let expected=&mut self.expected;
    let mut offset=0u64;
    let mut windows=0u64;
    while offset<length{
        let n=(length-offset).min(window as u64)as usize;
        reader.read_into(offset,&mut actual[..n])?;
        file.read_exact_at(offset,&mut expected[..n])?;
        if actual[..n]!=expected[..n]{
            let i=actual[..n].iter().zip(&expected[..n]).position(|(a,b)|a!=b)
                .ok_or_else(||io::Error::other("comparison mismatch"))?;
            return Err(io::Error::new(io::ErrorKind::InvalidData,
                format!("member differs from original at byte {}",offset+i as u64)));
        }
        offset+=n as u64;
        windows+=1;
    }
    // Validate an empty member too, and check the final handle length.
    if length==0{reader.read_into(0,&mut [])?;}
    file.validate_length()?;
    Ok(Comparison{bytes:length,windows,
        elapsed_us:start.elapsed().as_micros().min(u64::MAX as u128)as u64})
}
}

/// Explicit ordinary packed-member comparison batch. Each entry supplies
/// its own independently retained original. Reuses one prepared reader and
/// one pair of scratch buffers; never extracts or writes source data.
/// Loose members are handled by the separate explicitly selected API.
pub fn compare_members(index:&Path,members:&[(&str,&Path)],window:usize)
    ->io::Result<Vec<Comparison>>{
    if !(1..=4096).contains(&members.len()){
        return Err(io::Error::new(io::ErrorKind::InvalidInput,"comparison member count"));
    }
    let mut scratch=ComparisonScratch::new(window)?;
    let mut reader=PreparedArchive::open(index)?.open_member(members[0].0,None)?;
    let mut reports=Vec::with_capacity(members.len());
    for (i,(name,original)) in members.iter().enumerate(){
        if i!=0{
            reader.select_member(name).map_err(|e|io::Error::new(e.kind(),
                format!("comparison item {}: {e}",i+1)))?;
        }
        let report=scratch.compare(&mut reader,original).map_err(|e|
            io::Error::new(e.kind(),format!("comparison item {}: {e}",i+1)))?;
        reports.push(report);
    }
    Ok(reports)
}

impl Summary {
    /// Convert a prepared archive summary into the standalone metadata diagnostics model.
    pub fn to_archive_summary(
        self,
        title_id: &str,
        version: &str,
        package_name: &str,
        archive_id: Option<String>,
        index_crc32: u32,
        volumes: Vec<crate::archive_metadata_cache::VolumeSummary>,
    ) -> crate::archive_metadata_cache::ArchiveSummary {
        let format = match self.format {
            Format::Zstd => "ZSTD".to_owned(),
            Format::Lz4 => "LZ4".to_owned(),
        };
        crate::archive_metadata_cache::ArchiveSummary {
            title_id: title_id.to_owned(),
            version: version.to_owned(),
            package_name: package_name.to_owned(),
            format,
            archive_id,
            index_crc32,
            packed_bytes: self.packed_bytes,
            logical_bytes: self.logical_bytes,
            files: self.files,
            chunks: self.chunks,
            volumes,
        }
    }
}

// This index-only reader cannot escape as a session or admit a source.
pub(crate) fn maintenance_layout(index:&Path)->io::Result<(crate::title_cache::Title,PhysicalMemberLayout)>{
    use crate::archive_origin::ArchiveOrigin;
    let mut archive=match identify(index)?{
        Format::Zstd=>PreparedArchive::Zstd(Box::new(crate::archive_envelope::PreparedArchive::open_mode(index,ArchiveOrigin::Local,true)?)),
        Format::Lz4=>PreparedArchive::Lz4(Box::new(crate::lz4_manifest_audit::PreparedArchive::open_mode(index,ArchiveOrigin::Local,true)?)),
    };
    let digest=|a:&mut PreparedArchive|match a{
        PreparedArchive::Zstd(z)=>z.index_digest(),PreparedArchive::Lz4(l)=>l.index_digest()
    };
    let id=digest(&mut archive)?;
    let blocks=u32::try_from(archive.summary().chunks).map_err(io::Error::other)?;
    if blocks>4_000_000{return Err(io::Error::other("title chunk bitmap budget"));}
    let c=ArchiveCatalogue::build(&mut archive,250_000,crate::extent_inventory::MAX_EXTENTS,true)?;
    if digest(&mut archive)?!=id{return Err(io::Error::other("archive index changed"));}
    Ok((crate::title_cache::Title{index:id,blocks},PhysicalMemberLayout{
        logical_bytes:c.summary.mapped_logical_bytes,volumes:c.volumes.into_values().collect(),blocks:c.blocks}))
}

#[cfg(test)]
mod metadata_summary_tests {
    use super::*;
    #[test]
    fn metadata_summary_keeps_payload_and_index_sizes_distinct() {
        for format in [Format::Zstd,Format::Lz4] {
            let summary=Summary{format,files:1,chunks:2,volumes:1,index_bytes:128,
                packed_bytes:2048,logical_bytes:4096};
            let metadata=summary.to_archive_summary("sample","1","ordinary",None,123,
                vec![crate::archive_metadata_cache::VolumeSummary{
                    name:"part".into(),size:2112,header_crc32:456}]);
            assert_eq!(metadata.packed_bytes,2048);
            assert_eq!(metadata.logical_bytes,4096);
            assert_eq!(summary.index_bytes,128);
        }
    }
}

mod usb_fill;
pub use usb_fill::UsbFill;
