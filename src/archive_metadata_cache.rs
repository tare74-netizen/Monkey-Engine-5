//! Standalone, read-only archive metadata diagnostics.
//! A metadata match is NOT a payload integrity check or runtime authorization.
//! No file I/O, network I/O, decompression or runtime integration.
use std::{collections::{BTreeMap, HashMap, HashSet},sync::Arc};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeSummary {
    pub name: String,
    pub size: u64,
    pub header_crc32: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveSummary {
    pub title_id: String,
    pub version: String,
    pub package_name: String,
    pub format: String,
    pub archive_id: Option<String>,
    pub index_crc32: u32,
    pub packed_bytes: u64,
    pub logical_bytes: u64,
    pub files: u64,
    pub chunks: u64,
    pub volumes: Vec<VolumeSummary>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MetadataComparison {
    Match,
    Mismatch(Vec<&'static str>),
    Incomplete,
}

fn volume_map(
    s: &ArchiveSummary
) -> Option<BTreeMap<&str, (u64, u32)>> {
    if s.volumes.is_empty() {
        return None;
    }

    let mut result = BTreeMap::new();

    for v in &s.volumes {
        if v.name.trim().is_empty()
            || v.size == 0
            || result.insert(
                v.name.as_str(),
                (v.size, v.header_crc32)
            ).is_some()
        {
            return None;
        }
    }

    Some(result)
}

pub fn compare_metadata(
    a: &ArchiveSummary,
    b: &ArchiveSummary
) -> MetadataComparison {
    use MetadataComparison::*;

    for s in [a, b] {
        if [
            &s.title_id,
            &s.version,
            &s.package_name,
            &s.format
        ]
        .iter()
        .any(|v| v.trim().is_empty())
            || s.files == 0
            || s.chunks == 0
            || s.packed_bytes == 0
            || s.logical_bytes == 0
        {
            return Incomplete;
        }
    }

    let (Some(av), Some(bv)) =
        (volume_map(a), volume_map(b))
    else {
        return Incomplete;
    };

    // An absent or blank optional identifier means unavailable.
    let aid = a.archive_id.as_deref().filter(|v| !v.trim().is_empty());
    let bid = b.archive_id.as_deref().filter(|v| !v.trim().is_empty());
    if aid.is_some() != bid.is_some() {
        return Incomplete;
    }

    let mut diff = Vec::new();

    macro_rules! field {
        ($name:ident) => {
            if a.$name != b.$name {
                diff.push(stringify!($name));
            }
        };
    }

    field!(title_id);
    field!(version);
    field!(package_name);

    if !a.format.eq_ignore_ascii_case(&b.format) {
        diff.push("format");
    }

    field!(index_crc32);
    field!(packed_bytes);
    field!(logical_bytes);
    field!(files);
    field!(chunks);

    if av != bv {
        diff.push("volumes");
    }

    if aid != bid {
        diff.push("archive_id");
    }

    if diff.is_empty() {
        Match
    } else {
        Mismatch(diff)
    }
}

struct Entry {
    revision: String,
    summary: Arc<ArchiveSummary>,
    extent_diagnostics: Option<Arc<ExtentDiagnostics>>,
}

/// In-memory cache of externally supplied summaries for diagnostic display.
/// The caller supplies an opaque revision token from its own metadata provider.
/// No claim is made that the token proves actual content integrity.
#[derive(Default)]
pub struct MetadataCache {
    sources: HashMap<String, Entry>,
}

impl MetadataCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn put(
        &mut self,
        source: String,
        revision: String,
        summary: ArchiveSummary
    ) {
        // Only structurally equal summaries share an allocation. A CRC
        // match alone is insufficient, and each source retains its revision.
        let shared=self.sources.values().find(|e|e.summary.as_ref()==&summary)
            .map(|e|Arc::clone(&e.summary)).unwrap_or_else(||Arc::new(summary));
        self.sources.insert(source,Entry{revision,summary:shared,extent_diagnostics:None});
    }

    pub fn get(
        &self,
        source: &str,
        revision: &str
    ) -> Option<&ArchiveSummary> {
        if revision.is_empty() {
            return None;
        }

        self.sources
            .get(source)
            .filter(|e| e.revision == revision)
            .map(|e| e.summary.as_ref())
    }

    /// Registered sources and distinct resident summary allocations.
    /// This describes metadata memory, not verified interchangeable payloads.
    pub fn occupancy(&self)->(usize,usize){
        let unique:HashSet<_>=self.sources.values().map(|e|Arc::as_ptr(&e.summary)).collect();
        (self.sources.len(),unique.len())
    }

    pub fn invalidate(&mut self, source: &str) {
        self.sources.remove(source);
    }

    pub fn clear(&mut self) {
        self.sources.clear();
    }

    pub fn compare(
        &self,
        a: (&str, &str),
        b: (&str, &str)
    ) -> MetadataComparison {
        match (
            self.get(a.0, a.1),
            self.get(b.0, b.1)
        ) {
            (Some(x), Some(y)) => {
                compare_metadata(x, y)
            }

            _ => MetadataComparison::Incomplete,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ArchiveSummary {
        ArchiveSummary {
            title_id: "SAMPLE".into(),
            version: "1".into(),
            package_name: "example".into(),
            format: "zstd".into(),
            archive_id: Some("example-id".into()),
            index_crc32: 123,
            packed_bytes: 4096,
            logical_bytes: 8192,
            files: 2,
            chunks: 4,

            volumes: vec![
                VolumeSummary {
                    name: "part-a".into(),
                    size: 2048,
                    header_crc32: 45
                },
                VolumeSummary {
                    name: "part-b".into(),
                    size: 2048,
                    header_crc32: 67
                },
            ],
        }
    }

    #[test]
    fn identical_and_reordered() {
        let a = sample();
        let mut b = a.clone();

        b.volumes.reverse();

        assert_eq!(
            compare_metadata(&a, &b),
            MetadataComparison::Match
        );
    }

    #[test]
    fn optional_identifier_missing_precedes_mismatch() {
        let a = sample();
        let mut b = a.clone();
        b.archive_id = None;
        b.title_id = "OTHER".into();
        assert_eq!(compare_metadata(&a, &b), MetadataComparison::Incomplete);
        assert_eq!(compare_metadata(&b, &a), MetadataComparison::Incomplete);
    }

    #[test]
    fn absent_and_blank_optional_identifiers() {
        for left in [None, Some("".to_string()), Some(" ".to_string())] {
            for right in [None, Some("".to_string()), Some(" ".to_string())] {
                let mut a = sample(); let mut b = sample();
                a.archive_id = left.clone(); b.archive_id = right;
                assert_eq!(compare_metadata(&a, &b), MetadataComparison::Match);
            }
        }
    }

    #[test]
    fn different_nonempty_optional_identifiers() {
        let a = sample(); let mut b = a.clone();
        b.archive_id = Some("different".into());
        assert_eq!(compare_metadata(&a, &b), MetadataComparison::Mismatch(vec!["archive_id"]));
    }

    #[test]
    fn different_crc() {
        let a = sample();
        let mut b = a.clone();

        b.index_crc32 += 1;

        assert_eq!(
            compare_metadata(&a, &b),
            MetadataComparison::Mismatch(
                vec!["index_crc32"]
            )
        );
    }

    #[test]
    fn different_volume_crc() {
        let a = sample();
        let mut b = a.clone();

        b.volumes[0].header_crc32 += 1;

        assert_eq!(
            compare_metadata(&a, &b),
            MetadataComparison::Mismatch(
                vec!["volumes"]
            )
        );
    }

    #[test]
    fn missing_volume_metadata() {
        let a = sample();
        let mut b = a.clone();

        b.volumes.clear();

        assert_eq!(
            compare_metadata(&a, &b),
            MetadataComparison::Incomplete
        );
    }

    #[test]
    fn revision_invalidation() {
        let mut c = MetadataCache::new();

        c.put("a".into(), "r1".into(), sample());
        c.put("b".into(), "r1".into(), sample());

        assert_eq!(
            c.compare(("a", "r1"), ("b", "r1")),
            MetadataComparison::Match
        );

        assert_eq!(
            c.compare(("a", "r2"), ("b", "r1")),
            MetadataComparison::Incomplete
        );

        c.invalidate("b");

        assert_eq!(
            c.compare(("a", "r1"), ("b", "r1")),
            MetadataComparison::Incomplete
        );
    }
}

/// A revision-pinned source reference in a read-only archive catalogue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRevision {
    pub source: String,
    pub revision: String,
}

/// One shared metadata record with independently identified sources.
/// Matching metadata does not establish interchangeable payloads.
#[derive(Clone, Debug)]
pub struct ArchiveMapGroup {
    pub summary: Arc<ArchiveSummary>,
    pub sources: Vec<SourceRevision>,
}

/// A bounded snapshot for inventory and diagnostic presentation.
/// This contains no physical read offsets, source handles or runtime actions.
#[derive(Clone, Debug, Default)]
pub struct ArchiveMap {
    pub groups: Vec<ArchiveMapGroup>,
    pub incomplete: Vec<SourceRevision>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapError {
    TooManySources,
    InvalidReference,
    DuplicateSource,
}

// Normalized metadata identity, deliberately not a physical read map or
// content digest. Compare fields exactly; do not rely on CRC alone.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct SummaryKey<'a> {
    title: &'a str,
    version: &'a str,
    package: &'a str,
    format: String,
    archive: Option<&'a str>,
    index_crc32: u32,
    packed_bytes: u64,
    logical_bytes: u64,
    files: u64,
    chunks: u64,
    volumes: BTreeMap<&'a str,(u64,u32)>,
}
impl<'a> SummaryKey<'a> {
    fn new(s:&'a ArchiveSummary)->Option<Self>{
        if [&s.title_id,&s.version,&s.package_name,&s.format].iter().any(|v|v.trim().is_empty())
            || s.files==0||s.chunks==0||s.packed_bytes==0||s.logical_bytes==0{
            return None;
        }
        Some(Self{title:&s.title_id,version:&s.version,package:&s.package_name,
            format:s.format.to_ascii_lowercase(),
            archive:s.archive_id.as_deref().filter(|v|!v.trim().is_empty()),
            index_crc32:s.index_crc32,packed_bytes:s.packed_bytes,logical_bytes:s.logical_bytes,
            files:s.files,chunks:s.chunks,volumes:volume_map(s)?})
    }
}
impl MetadataCache {
    /// Build a deterministic catalogue from explicit current source revisions.
    /// Reuse an existing summary allocation for every group, rather than
    /// duplicating summaries for each source in the snapshot. No source I/O.
    /// Old snapshots remain immutable when the cache is updated.
    pub fn archive_map(&self, references: &[(&str, &str)])
        -> Result<ArchiveMap, MapError>
    {
        if references.len() > 256 {
            return Err(MapError::TooManySources);
        }
        let mut ordered = references.to_vec();
        ordered.sort_unstable_by(|a, b| a.0.cmp(b.0));
        for &(source, revision) in &ordered {
            if source.trim().is_empty() || revision.trim().is_empty()
                || source.len() > 1024 || revision.len() > 1024
                || source.chars().any(char::is_control)
                || revision.chars().any(char::is_control)
            {
                return Err(MapError::InvalidReference);
            }
        }
        if ordered.windows(2).any(|p| p[0].0 == p[1].0) {
            return Err(MapError::DuplicateSource);
        }
        let mut map = ArchiveMap::default();
        // One normalized key per distinct Arc, shared across exact copies.
        let mut group_by_key=BTreeMap::new();
        let mut group_by_ptr:HashMap<*const ArchiveSummary,Option<usize>>=HashMap::new();
        for (source, revision) in ordered {
            let item = SourceRevision { source: source.into(), revision: revision.into() };
            let Some(entry) = self.sources.get(source).filter(|e| e.revision == revision) else {
                map.incomplete.push(item);
                continue;
            };
            let ptr=Arc::as_ptr(&entry.summary);
            let slot=if let Some(slot)=group_by_ptr.get(&ptr){*slot}else{
                let slot=SummaryKey::new(&entry.summary).map(|key|{
                    *group_by_key.entry(key).or_insert_with(||{
                        let index=map.groups.len();
                        map.groups.push(ArchiveMapGroup{summary:Arc::clone(&entry.summary),sources:Vec::new()});
                        index
                    })
                });
                group_by_ptr.insert(ptr,slot);
                slot
            };
            match slot{
                Some(i)=>map.groups[i].sources.push(item),
                None=>map.incomplete.push(item),
            }
        }
        Ok(map)
    }
}

/// Changes between two explicit metadata catalogue snapshots.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MapChanges {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub revision_changed: Vec<String>,
    pub metadata_changed: Vec<String>,
    pub completeness_changed: Vec<String>,
}
impl ArchiveMap {
    /// Compare catalogue snapshots by source identifier, independent of
    /// group order. A revision change is not proof of content change.
    pub fn changes_since(&self,older:&Self)->Result<MapChanges,MapError>{
        fn by_source(map:&ArchiveMap)->Result<BTreeMap<&str,(&str,Option<&ArchiveSummary>)>,MapError>{
            let mut out=BTreeMap::new();
            for (r,summary) in map.groups.iter().flat_map(|g|
                g.sources.iter().map(move |r|(r,Some(g.summary.as_ref()))))
                .chain(map.incomplete.iter().map(|r|(r,None))){
                if out.len()>=256{return Err(MapError::TooManySources);}
                if out.insert(r.source.as_str(),(r.revision.as_str(),summary)).is_some(){
                    return Err(MapError::DuplicateSource);
                }
            }
            Ok(out)
        }
        let old=by_source(older)?;
        let new=by_source(self)?;
        let mut changes=MapChanges::default();
        for (&id,(rev,summary)) in &new{
            match old.get(id){
                None=>changes.added.push(id.to_owned()),
                Some((old_rev,old_summary))=>{
                    if rev!=old_rev{changes.revision_changed.push(id.to_owned());}
                    match (old_summary,summary){
                        (Some(a),Some(b)) if compare_metadata(a,b)!=MetadataComparison::Match=>
                            changes.metadata_changed.push(id.to_owned()),
                        (None,Some(_))|(Some(_),None)=>changes.completeness_changed.push(id.to_owned()),
                        _=>{},
                    }
                }
            }
        }
        for &id in old.keys(){
            if !new.contains_key(id){changes.removed.push(id.to_owned());}
        }
        Ok(changes)
    }
}

/// Inventory-only cardinality. It is not a read scheduler or a statement
/// that payloads may be substituted for one another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetadataCardinality { Empty, Single, Dual, Multiple }
impl MetadataCardinality {
    pub fn from_count(count: usize) -> Self {
        match count { 0 => Self::Empty, 1 => Self::Single, 2 => Self::Dual, _ => Self::Multiple }
    }
}

/// A source's last recorded I/O observations, not a live connectivity probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObservationState {
    NotRegistered,
    NoReadObserved,
    LastReadSucceeded,
    FailureRecorded,
}
#[derive(Clone, Debug)]
pub struct SourceObservation {
    pub reference: SourceRevision,
    pub status: Option<crate::source_catalog::SourceStatus>,
    pub state: ObservationState,
}
#[derive(Clone, Debug)]
pub struct GroupObservation {
    pub summary: Arc<ArchiveSummary>,
    pub cardinality: MetadataCardinality,
    pub sources: Vec<SourceObservation>,
}
#[derive(Clone, Debug)]
pub struct ArchiveMapReport {
    pub groups: Vec<GroupObservation>,
    pub incomplete: Vec<SourceObservation>,
}
impl ArchiveMap {
    /// Join an immutable metadata snapshot to a supplied catalogue status
    /// snapshot. No reads, reconnects or decisions about source eligibility.
    /// The caller is responsible for matching the status collection epoch
    /// to the revisions used to prepare the map.
    pub fn report(&self, statuses: &[crate::source_catalog::SourceStatus])
        -> Result<ArchiveMapReport, MapError>
    {
        if statuses.len() > 256 { return Err(MapError::TooManySources); }
        let mut by_id = BTreeMap::new();
        for status in statuses {
            if status.id.trim().is_empty() || status.id.len() > 128 ||
                status.id.chars().any(char::is_control) {
                return Err(MapError::InvalidReference);
            }
            if by_id.insert(status.id.as_str(), status).is_some() {
                return Err(MapError::DuplicateSource);
            }
        }
        let describe = |reference: &SourceRevision| {
            let status = by_id.get(reference.source.as_str()).map(|s| (**s).clone());
            let state = match &status {
                None => ObservationState::NotRegistered,
                Some(s) if s.reads.consecutive_failures != 0 ||
                    s.recovery.last_error.is_some() => ObservationState::FailureRecorded,
                Some(s) if s.reads.successful_reads == 0 => ObservationState::NoReadObserved,
                Some(_) => ObservationState::LastReadSucceeded,
            };
            SourceObservation { reference: reference.clone(), status, state }
        };
        Ok(ArchiveMapReport {
            groups: self.groups.iter().map(|g| GroupObservation {
                summary: Arc::clone(&g.summary),
                cardinality: MetadataCardinality::from_count(g.sources.len()),
                sources: g.sources.iter().map(&describe).collect(),
            }).collect(),
            incomplete: self.incomplete.iter().map(describe).collect(),
        })
    }
}

/// Diagnostic grouping of two independently supplied index summaries.
/// SharedMetadata means only that one metadata display is sufficient.
/// It neither publishes a read map nor enables a runtime source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexReport {
    SharedMetadata,
    SeparateMetadata(Vec<&'static str>),
    Incomplete,
}

impl MetadataCache {
    pub fn index_report(
        &self,
        a: (&str, &str),
        b: (&str, &str)
    ) -> IndexReport {
        if a.0.is_empty()
            || b.0.is_empty()
            || a.0 == b.0
        {
            return IndexReport::Incomplete;
        }

        match self.compare(a, b) {
            MetadataComparison::Match => {
                IndexReport::SharedMetadata
            }

            MetadataComparison::Mismatch(fields) => {
                IndexReport::SeparateMetadata(fields)
            }

            MetadataComparison::Incomplete => {
                IndexReport::Incomplete
            }
        }
    }
}

#[cfg(test)]
mod index_report_tests {
    use super::*;

    fn sample() -> ArchiveSummary {
        ArchiveSummary {
            title_id: "SAMPLE".into(),
            version: "1".into(),
            package_name: "example".into(),
            format: "zstd".into(),
            archive_id: Some("example-id".into()),
            index_crc32: 123,
            packed_bytes: 4096,
            logical_bytes: 8192,
            files: 2,
            chunks: 4,

            volumes: vec![
                VolumeSummary {
                    name: "part-a".into(),
                    size: 4096,
                    header_crc32: 45
                }
            ],
        }
    }

    fn cache_with(
        b: ArchiveSummary
    ) -> MetadataCache {
        let mut c = MetadataCache::new();

        c.put(
            "local".into(),
            "a1".into(),
            sample()
        );

        c.put(
            "remote".into(),
            "b1".into(),
            b
        );

        c
    }

    #[test]
    fn equal_summaries_share_storage_with_independent_revisions(){
        let mut c=cache_with(sample());
        c.put("third".into(),"c1".into(),sample());
        assert_eq!(c.occupancy(),(3,1));
        assert!(std::ptr::eq(c.get("local","a1").unwrap(),c.get("remote","b1").unwrap()));
        assert!(c.get("remote","a1").is_none());
        let mut changed=sample();
        changed.volumes[0].header_crc32+=1;
        c.put("remote".into(),"b2".into(),changed);
        assert_eq!(c.occupancy(),(3,2));
        assert!(c.get("remote","b1").is_none());
        assert!(std::ptr::eq(c.get("local","a1").unwrap(),c.get("third","c1").unwrap()));
        c.invalidate("remote");
        assert_eq!(c.occupancy(),(2,1));
        c.clear();
        assert_eq!(c.occupancy(),(0,0));
    }

    #[test]
    fn archive_map_groups_revisions_and_reuses_allocation() {
        let mut c = cache_with(sample());
        let mut equivalent = sample();
        equivalent.format = "ZSTD".into();
        c.put("third".into(), "c1".into(), equivalent);
        let mut changed = sample();
        changed.index_crc32 += 1;
        c.put("different".into(), "d1".into(), changed);
        let map = c.archive_map(&[
            ("third", "c1"), ("remote", "b1"), ("local", "a1"),
            ("missing", "m1"), ("different", "d1")
        ]).unwrap();
        assert_eq!(map.groups.len(), 2);
        assert_eq!(map.groups[0].sources[0].source, "different");
        let group = &map.groups[1];
        assert_eq!(group.sources.iter().map(|s| s.source.as_str()).collect::<Vec<_>>(),
            vec!["local", "remote", "third"]);
        assert!(std::ptr::eq(group.summary.as_ref(), c.get("local", "a1").unwrap()));
        assert_eq!(map.incomplete[0].source, "missing");
        c.invalidate("remote");
        assert_eq!(group.sources.len(), 3); // immutable historical snapshot
        let fresh = c.archive_map(&[("local", "a1"), ("remote", "b1")]).unwrap();
        assert_eq!(fresh.groups[0].sources.len(), 1);
        assert_eq!(fresh.incomplete.len(), 1);
    }

    #[test]
    fn archive_map_rejects_duplicate_and_invalid_references() {
        let c = cache_with(sample());
        assert_eq!(c.archive_map(&[("local", "a1"), ("local", "a2")]).unwrap_err(),
            MapError::DuplicateSource);
        assert_eq!(c.archive_map(&[("local", " ")]).unwrap_err(), MapError::InvalidReference);
        assert_eq!(c.archive_map(&[("bad\nname", "a1")]).unwrap_err(), MapError::InvalidReference);
        assert_eq!(c.archive_map(&vec![("local", "a1"); 257]).unwrap_err(), MapError::TooManySources);
        assert!(c.archive_map(&[]).unwrap().groups.is_empty());
    }

    #[test]
    fn archive_map_does_not_group_incomplete_metadata() {
        let mut incomplete = sample();
        incomplete.volumes.clear();
        let c = cache_with(incomplete);
        let map = c.archive_map(&[("local", "a1"), ("remote", "b1")]).unwrap();
        assert_eq!(map.groups.len(), 1);
        assert_eq!(map.groups[0].sources.len(), 1);
        assert_eq!(map.incomplete[0].source, "remote");
    }

    #[test]
    fn normalized_group_key_matches_existing_comparison(){
        let a=sample();
        let mut b=a.clone();b.format="ZSTD".into();
        assert!(SummaryKey::new(&a)==SummaryKey::new(&b));
        b.index_crc32+=1;
        assert!(SummaryKey::new(&a)!=SummaryKey::new(&b));
        b=a.clone();b.archive_id=None;
        assert!(SummaryKey::new(&a)!=SummaryKey::new(&b));
        b.volumes.clear();
        assert!(SummaryKey::new(&b).is_none());
    }
    #[test]
    fn map_changes_distinguish_revision_metadata_and_completeness(){
        let mut c=cache_with(sample());
        c.put("gone".into(),"g1".into(),sample());
        let old=c.archive_map(&[("local","a1"),("remote","b1"),("gone","g1")]).unwrap();
        let mut changed=sample();changed.index_crc32+=1;
        c.put("local".into(),"a2".into(),changed);
        c.invalidate("remote");
        c.put("new".into(),"n1".into(),sample());
        let new=c.archive_map(&[("remote","b1"),("new","n1"),("local","a2")]).unwrap();
        let delta=new.changes_since(&old).unwrap();
        assert_eq!(delta.added,vec!["new"]);
        assert_eq!(delta.removed,vec!["gone"]);
        assert_eq!(delta.revision_changed,vec!["local"]);
        assert_eq!(delta.metadata_changed,vec!["local"]);
        assert_eq!(delta.completeness_changed,vec!["remote"]);
        assert_eq!(new.changes_since(&new).unwrap(),MapChanges::default());
    }

    #[test]
    fn report_joins_existing_observations_without_claiming_availability() {
        use crate::source_catalog::{SourceCatalog, SourceKind};
        use crate::storage::MemorySource;
        let mut c = cache_with(sample());
        c.put("third".into(), "c1".into(), sample());
        let map = c.archive_map(&[("local", "a1"), ("remote", "b1"), ("third", "c1")]).unwrap();
        let mut catalog = SourceCatalog::new(2);
        catalog.register("local".into(), SourceKind::Local, MemorySource(b"abc")).unwrap();
        catalog.register("remote".into(), SourceKind::External, MemorySource(b"abc")).unwrap();
        catalog.read("local", 0, 3, 3).unwrap();
        let before = catalog.statuses();
        let report = map.report(&before).unwrap();
        assert_eq!(report.groups[0].cardinality, MetadataCardinality::Multiple);
        assert_eq!(report.groups[0].sources[0].state, ObservationState::LastReadSucceeded);
        assert_eq!(report.groups[0].sources[1].state, ObservationState::NoReadObserved);
        assert_eq!(report.groups[0].sources[2].state, ObservationState::NotRegistered);
        assert!(Arc::ptr_eq(&map.groups[0].summary, &report.groups[0].summary));
        assert_eq!(catalog.statuses(), before);
        let mut failed = before.clone();
        failed[0].reads.consecutive_failures = 1;
        assert_eq!(map.report(&failed).unwrap().groups[0].sources[0].state,
            ObservationState::FailureRecorded);
        failed.push(failed[0].clone());
        assert_eq!(map.report(&failed).unwrap_err(), MapError::DuplicateSource);
        assert_eq!(MetadataCardinality::from_count(0), MetadataCardinality::Empty);
        assert_eq!(MetadataCardinality::from_count(1), MetadataCardinality::Single);
        assert_eq!(MetadataCardinality::from_count(2), MetadataCardinality::Dual);
    }

    #[test]
    fn same_metadata_one_display_group() {
        assert_eq!(
            cache_with(sample()).index_report(
                ("local", "a1"),
                ("remote", "b1")
            ),
            IndexReport::SharedMetadata
        );
    }

    #[test]
    fn index_diff_separate_groups() {
        let mut b = sample();
        b.index_crc32 += 1;

        assert_eq!(
            cache_with(b).index_report(
                ("local", "a1"),
                ("remote", "b1")
            ),
            IndexReport::SeparateMetadata(
                vec!["index_crc32"]
            )
        );
    }

    #[test]
    fn missing_source_or_revision() {
        let mut c = cache_with(sample());

        assert_eq!(
            c.index_report(
                ("local", "a1"),
                ("remote", "b2")
            ),
            IndexReport::Incomplete
        );

        c.invalidate("local");

        assert_eq!(
            c.index_report(
                ("local", "a1"),
                ("remote", "b1")
            ),
            IndexReport::Incomplete
        );
    }

    #[test]
    fn same_source_is_not_two_sources() {
        assert_eq!(
            cache_with(sample()).index_report(
                ("local", "a1"),
                ("local", "a1")
            ),
            IndexReport::Incomplete
        );
    }

    #[test]
    fn no_volume_info() {
        let mut b = sample();
        b.volumes.clear();

        assert_eq!(
            cache_with(b).index_report(
                ("local", "a1"),
                ("remote", "b1")
            ),
            IndexReport::Incomplete
        );
    }
}


/// Aggregate, read-only geometry evidence attached to one metadata revision.
/// This deliberately retains no extent offsets, data handles or read map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtentDiagnostics {
    pub totals: crate::extent_inventory::Totals,
    pub volumes: Vec<crate::extent_inventory::Coverage>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtentDiagnosticError {
    MissingOrStaleMetadata,
    IncompleteMetadata,
    VolumeMismatch,
}

#[derive(Clone, Debug)]
pub struct ExtentDiagnosticRow {
    pub reference: SourceRevision,
    pub state: ExtentDiagnosticState,
}

#[derive(Clone, Debug)]
pub enum ExtentDiagnosticState {
    MetadataUnavailable,
    NotPrepared,
    Recorded(Arc<ExtentDiagnostics>),
}

impl MetadataCache {
    /// Record aggregate evidence from a caller-owned validated inventory.
    /// Volume names must follow the exact ordinal order of the inventory and
    /// the current source summary. Equal lengths alone are not sufficient.
    /// Replacing or invalidating metadata also invalidates this evidence.
    pub fn record_extent_diagnostics(
        &mut self, source: &str, revision: &str,
        volume_names: &[&str], inventory: &crate::extent_inventory::ExtentInventory,
    ) -> Result<Arc<ExtentDiagnostics>, ExtentDiagnosticError> {
        use ExtentDiagnosticError::*;
        let entry = self.sources.get_mut(source)
            .filter(|e| !revision.is_empty() && e.revision == revision)
            .ok_or(MissingOrStaleMetadata)?;
        if SummaryKey::new(&entry.summary).is_none() {
            return Err(IncompleteMetadata);
        }
        let volumes = &entry.summary.volumes;
        if volumes.len() != volume_names.len() || volumes.len() != inventory.volumes().len()
            || volumes.iter().zip(volume_names).zip(inventory.volumes())
                .any(|((v, name), coverage)| v.name.as_str() != *name || v.size != coverage.length)
        {
            return Err(VolumeMismatch);
        }
        let totals = inventory.totals();
        // Compare borrowed evidence before allocating a new volume vector.
        if let Some(previous) = &entry.extent_diagnostics {
            if previous.totals == totals && previous.volumes.as_slice() == inventory.volumes() {
                return Ok(Arc::clone(previous));
            }
        }
        let shared = Arc::new(ExtentDiagnostics {
            totals,
            volumes: inventory.volumes().to_vec(),
        });
        entry.extent_diagnostics = Some(Arc::clone(&shared));
        Ok(shared)
    }

    /// Fetch only the aggregate evidence associated with the exact revision.
    /// No source probes, read scheduling or eligibility decisions take place.
    pub fn extent_diagnostics(&self, source: &str, revision: &str)
        -> Option<Arc<ExtentDiagnostics>>
    {
        self.sources.get(source)
            .filter(|e| !revision.is_empty() && e.revision == revision)
            .and_then(|e| e.extent_diagnostics.clone())
    }

    /// Bounded, deterministic diagnostic view for host presentation.
    /// An absent observation is distinct from incomplete metadata.
    pub fn extent_diagnostic_report(&self, references: &[(&str, &str)])
        -> Result<Vec<ExtentDiagnosticRow>, MapError>
    {
        let map = self.archive_map(references)?;
        let mut rows = Vec::with_capacity(references.len());
        for group in map.groups {
            for reference in group.sources {
                let state = match self.extent_diagnostics(&reference.source, &reference.revision) {
                    Some(report) => ExtentDiagnosticState::Recorded(report),
                    None => ExtentDiagnosticState::NotPrepared,
                };
                rows.push(ExtentDiagnosticRow { reference, state });
            }
        }
        rows.extend(map.incomplete.into_iter().map(|reference| ExtentDiagnosticRow {
            reference, state: ExtentDiagnosticState::MetadataUnavailable,
        }));
        rows.sort_unstable_by(|a,b| a.reference.source.cmp(&b.reference.source));
        Ok(rows)
    }
}

#[cfg(test)]
mod extent_diagnostic_tests {
    use super::*;
    use crate::extent_inventory::{Extent, ExtentInventory};

    fn summary() -> ArchiveSummary {
        ArchiveSummary {
            title_id: "ordinary".into(), version: "1".into(), package_name: "sample".into(),
            format: "example".into(), archive_id: None, index_crc32: 1,
            packed_bytes: 20, logical_bytes: 40, files: 1, chunks: 2,
            volumes: vec![
                VolumeSummary { name: "a".into(), size: 10, header_crc32: 2 },
                VolumeSummary { name: "b".into(), size: 10, header_crc32: 3 },
            ],
        }
    }

    #[test]
    fn exact_revision_and_volume_order_required() {
        let mut cache = MetadataCache::new();
        cache.put("local".into(), "r1".into(), summary());
        let inventory = ExtentInventory::build(&[10,10],
            &[Extent { volume: 0, offset: 2, length: 4 }]).unwrap();
        assert_eq!(cache.record_extent_diagnostics("local","r0",&["a","b"],&inventory)
            .unwrap_err(), ExtentDiagnosticError::MissingOrStaleMetadata);
        assert_eq!(cache.record_extent_diagnostics("local","r1",&["b","a"],&inventory)
            .unwrap_err(), ExtentDiagnosticError::VolumeMismatch);
        let one = cache.record_extent_diagnostics("local","r1",&["a","b"],&inventory).unwrap();
        let two = cache.record_extent_diagnostics("local","r1",&["a","b"],&inventory).unwrap();
        assert!(Arc::ptr_eq(&one,&two));
        assert_eq!(one.totals.covered_bytes,4);
        cache.put("local".into(),"r2".into(),summary());
        assert!(cache.extent_diagnostics("local","r1").is_none());
        assert!(cache.extent_diagnostics("local","r2").is_none());
        assert_eq!(one.totals.covered_bytes,4);
    }

    #[test]
    fn report_distinguishes_unavailable_unprepared_and_recorded() {
        let mut cache = MetadataCache::new();
        cache.put("b".into(),"r1".into(),summary());
        cache.put("c".into(),"r1".into(),summary());
        let inventory = ExtentInventory::build(&[10,10],&[]).unwrap();
        let recorded = cache.record_extent_diagnostics("c","r1",&["a","b"],&inventory).unwrap();
        let rows = cache.extent_diagnostic_report(&[("c","r1"),("a","r1"),("b","r1")]).unwrap();
        assert_eq!(rows.iter().map(|r|r.reference.source.as_str()).collect::<Vec<_>>(),vec!["a","b","c"]);
        assert!(matches!(&rows[0].state,ExtentDiagnosticState::MetadataUnavailable));
        assert!(matches!(&rows[1].state,ExtentDiagnosticState::NotPrepared));
        assert!(matches!(&rows[2].state,ExtentDiagnosticState::Recorded(r) if Arc::ptr_eq(r,&recorded)));
        cache.invalidate("c");
        assert!(cache.extent_diagnostics("c","r1").is_none());
    }
}


/// A source observation explicitly tagged by its caller with a metadata revision.
/// The tag is an opaque snapshot association, not proof of content identity.
#[derive(Clone, Debug)]
pub struct RevisionObservation {
    pub revision: String,
    pub status: crate::source_catalog::SourceStatus,
}

/// Combined inventory-only source view. No read scheduling or eligibility.
#[derive(Clone, Debug)]
pub struct CombinedDiagnosticRow {
    pub reference: SourceRevision,
    pub metadata: Option<Arc<ArchiveSummary>>,
    pub geometry: ExtentDiagnosticState,
    pub observation: Option<crate::source_catalog::SourceStatus>,
    pub observation_state: RevisionObservationState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevisionObservationState {
    NotRecorded,
    RevisionMismatch,
    NoReadObserved,
    LastReadSucceeded,
    FailureRecorded,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiagnosticOccupancy {
    pub recorded_sources: usize,
    pub volume_records: usize,
}

impl MetadataCache {
    /// Count resident diagnostic records, excluding snapshots owned by callers.
    /// This is a record count, not total process memory or allocator usage.
    pub fn diagnostic_occupancy(&self) -> DiagnosticOccupancy {
        let mut result = DiagnosticOccupancy::default();
        for entry in self.sources.values() {
            if let Some(evidence) = &entry.extent_diagnostics {
                result.recorded_sources += 1;
                result.volume_records = result.volume_records.saturating_add(evidence.volumes.len());
            }
        }
        result
    }

    /// Join metadata, aggregate geometry and recorded source status in a
    /// deterministic bounded report. An older status is never attributed
    /// to a newer revision. No source probes or payload reads are performed.
    pub fn combined_diagnostics(
        &self, references: &[(&str, &str)], observations: &[RevisionObservation],
    ) -> Result<Vec<CombinedDiagnosticRow>, MapError> {
        if observations.len() > 256 {
            return Err(MapError::TooManySources);
        }
        let mut by_id = BTreeMap::new();
        for observation in observations {
            let id = observation.status.id.as_str();
            let revision = observation.revision.as_str();
            if id.trim().is_empty() || id.len() > 128 || id.chars().any(char::is_control)
                || revision.trim().is_empty() || revision.len() > 1024
                || revision.chars().any(char::is_control)
            {
                return Err(MapError::InvalidReference);
            }
            if by_id.insert(id, observation).is_some() {
                return Err(MapError::DuplicateSource);
            }
        }
        let map = self.archive_map(references)?;
        let mut rows = Vec::with_capacity(references.len());
        let describe = |reference: SourceRevision, metadata: Option<Arc<ArchiveSummary>>| {
            use RevisionObservationState::*;
            let geometry = if metadata.is_none() {
                ExtentDiagnosticState::MetadataUnavailable
            } else {
                match self.extent_diagnostics(&reference.source, &reference.revision) {
                    Some(evidence) => ExtentDiagnosticState::Recorded(evidence),
                    None => ExtentDiagnosticState::NotPrepared,
                }
            };
            let (observation, observation_state) = match by_id.get(reference.source.as_str()) {
                None => (None, NotRecorded),
                Some(o) if o.revision != reference.revision => (None, RevisionMismatch),
                Some(o) => {
                    let s = &o.status;
                    let state = if s.reads.consecutive_failures != 0 || s.recovery.last_error.is_some() {
                        FailureRecorded
                    } else if s.reads.successful_reads == 0 {
                        NoReadObserved
                    } else {
                        LastReadSucceeded
                    };
                    (Some(s.clone()), state)
                }
            };
            CombinedDiagnosticRow { reference, metadata, geometry, observation, observation_state }
        };
        for group in map.groups {
            rows.extend(group.sources.into_iter().map(|r| describe(r, Some(Arc::clone(&group.summary)))));
        }
        rows.extend(map.incomplete.into_iter().map(|r| describe(r, None)));
        rows.sort_unstable_by(|a,b| a.reference.source.cmp(&b.reference.source));
        Ok(rows)
    }
}

#[cfg(test)]
mod combined_diagnostic_tests {
    use super::*;
    use crate::{extent_inventory::{Extent,ExtentInventory},source_catalog::{SourceCatalog,SourceKind},storage::MemorySource};

    fn summary() -> ArchiveSummary {
        ArchiveSummary {
            title_id: "sample".into(), version: "1".into(), package_name: "ordinary".into(),
            format: "example".into(), archive_id: None, index_crc32: 1,
            packed_bytes: 3, logical_bytes: 3, files: 1, chunks: 1,
            volumes: vec![VolumeSummary { name: "part".into(), size: 3, header_crc32: 2 }],
        }
    }

    #[test]
    fn joins_evidence_without_cross_revision_observations() {
        let mut cache = MetadataCache::new();
        cache.put("a".into(),"r2".into(),summary());
        cache.put("b".into(),"r1".into(),summary());
        let map = ExtentInventory::build(&[3], &[Extent {volume:0,offset:0,length:3}]).unwrap();
        let geometry = cache.record_extent_diagnostics("a","r2",&["part"],&map).unwrap();
        let mut catalog = SourceCatalog::new(2);
        catalog.register("a".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        catalog.register("b".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        catalog.read("b",0,3,3).unwrap();
        let observations = vec![
            RevisionObservation { revision:"r1".into(),status:catalog.status("a").unwrap() },
            RevisionObservation { revision:"r1".into(),status:catalog.status("b").unwrap() },
        ];
        let report = cache.combined_diagnostics(&[("b","r1"),("missing","r1"),("a","r2")],&observations).unwrap();
        assert_eq!(report.len(),3);
        assert_eq!(report[0].reference.source,"a");
        assert_eq!(report[0].observation_state,RevisionObservationState::RevisionMismatch);
        assert!(report[0].observation.is_none());
        assert!(matches!(&report[0].geometry,ExtentDiagnosticState::Recorded(g) if Arc::ptr_eq(g,&geometry)));
        assert_eq!(report[1].observation_state,RevisionObservationState::LastReadSucceeded);
        assert!(matches!(&report[1].geometry,ExtentDiagnosticState::NotPrepared));
        assert!(Arc::ptr_eq(report[0].metadata.as_ref().unwrap(),report[1].metadata.as_ref().unwrap()));
        assert!(report[2].metadata.is_none());
        assert!(matches!(&report[2].geometry,ExtentDiagnosticState::MetadataUnavailable));
        assert_eq!(cache.diagnostic_occupancy(),DiagnosticOccupancy {recorded_sources:1,volume_records:1});
        cache.invalidate("a");
        assert_eq!(cache.diagnostic_occupancy(),DiagnosticOccupancy::default());
        assert!(matches!(&report[0].geometry,ExtentDiagnosticState::Recorded(g) if g.totals.covered_bytes==3));
    }

    #[test]
    fn rejects_duplicate_and_invalid_observations() {
        let cache = MetadataCache::new();
        let mut catalog = SourceCatalog::new(1);
        catalog.register("a".into(),SourceKind::Local,MemorySource(b"abc")).unwrap();
        let mut o = RevisionObservation {revision:"r1".into(),status:catalog.status("a").unwrap()};
        assert_eq!(cache.combined_diagnostics(&[], &[o.clone(),o.clone()]).unwrap_err(),MapError::DuplicateSource);
        o.revision.clear();
        assert_eq!(cache.combined_diagnostics(&[], &[o]).unwrap_err(),MapError::InvalidReference);
    }
}
