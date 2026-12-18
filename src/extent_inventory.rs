// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only geometry inventory of explicitly supplied ordinary-data extents.
//! No filesystem access, archive-format parsing, read dispatch or runtime hooks.

pub const MAX_VOLUMES:usize=4096;
pub const MAX_EXTENTS:usize=1_000_000;
pub const MAX_PAGE:usize=4096;

#[derive(Clone,Copy,Debug,PartialEq,Eq,PartialOrd,Ord)]
pub struct Extent{
    pub volume:usize,
    pub offset:u64,
    pub length:u64,
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum LayoutError{
    VolumeCount,
    ExtentCount,
    MissingVolume(usize),
    EmptyExtent(usize),
    EndOverflow(usize),
    OutsideVolume(usize),
    PageBounds,
    RecordBudget,
}

/// Caller-supplied geometry of one ordinary compressed-data record.
/// The logical range describes its decoded length, not payload identity.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct LogicalExtent{
    pub stored:Extent,
    pub logical_offset:u64,
    pub logical_length:u64,
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum LogicalLayoutError{
    Physical(LayoutError),
    EmptyLogicalRange(usize),
    NonContiguous(usize),
    LogicalOverflow(usize),
    LengthMismatch,
}
fn validate_extent(lengths:&[u64],i:usize,e:&Extent)->Result<(),LayoutError>{
    let length=*lengths.get(e.volume).ok_or(LayoutError::MissingVolume(i))?;
    if e.length==0{return Err(LayoutError::EmptyExtent(i));}
    let end=e.offset.checked_add(e.length).ok_or(LayoutError::EndOverflow(i))?;
    if end>length{return Err(LayoutError::OutsideVolume(i));}
    Ok(())
}
/// Inspect supplied geometry in logical order without allocating or reading
/// payloads. This checks ranges only, not correspondence to archive records,
/// content integrity, authentication or eligibility for runtime use.
pub fn validate_logical_layout(volume_lengths:&[u64],records:&[LogicalExtent],
    logical_length:u64,record_budget:usize)->Result<(),LogicalLayoutError>{
    ExtentInventory::validate_counts(volume_lengths,records.len(),record_budget)
        .map_err(LogicalLayoutError::Physical)?;
    let mut end=0u64;
    for (i,r) in records.iter().enumerate(){
        validate_extent(volume_lengths,i,&r.stored).map_err(LogicalLayoutError::Physical)?;
        if r.logical_length==0{return Err(LogicalLayoutError::EmptyLogicalRange(i));}
        if r.logical_offset!=end{return Err(LogicalLayoutError::NonContiguous(i));}
        end=end.checked_add(r.logical_length).ok_or(LogicalLayoutError::LogicalOverflow(i))?;
        if end>logical_length{return Err(LogicalLayoutError::LengthMismatch);}
    }
    if end!=logical_length{return Err(LogicalLayoutError::LengthMismatch);}
    Ok(())
}
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub struct Coverage{
    pub length:u64,
    pub extents:usize,
    /// Sum of lengths including duplicate and overlapping references.
    pub referenced_bytes:u128,
    /// Size of the union of all extents on this volume.
    pub covered_bytes:u64,
    /// Referenced bytes in excess of the union, with multiplicity.
    pub overlap_bytes:u128,
    pub overlapping_extents:usize,
    /// Complement of covered bytes, including leading and trailing gaps.
    pub uncovered_bytes:u64,
    pub gaps:usize,
}

/// Aggregate diagnostic accounting; u128 accommodates multiple large volumes.
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub struct Totals{
    pub volumes:usize,
    pub extents:usize,
    pub length:u128,
    pub referenced_bytes:u128,
    pub covered_bytes:u128,
    pub overlap_bytes:u128,
    pub uncovered_bytes:u128,
    pub overlapping_extents:usize,
    pub gaps:usize,
    pub duplicate_extents:usize,
}

#[derive(Clone,Debug)]
pub struct ExtentInventory{
    sorted:Vec<Extent>,
    coverage:Vec<Coverage>,
    starts:Vec<usize>,
    totals:Totals,
}
impl ExtentInventory{
    /// Validate every extent before constructing the sorted snapshot.
    /// Input order is not modified; overlap is reported, not silently rejected.
    pub fn build(volume_lengths:&[u64],extents:&[Extent])->Result<Self,LayoutError>{
        Self::validate_counts(volume_lengths,extents.len(),MAX_EXTENTS)?;
        Self::build_owned(volume_lengths,extents.to_vec(),MAX_EXTENTS)
    }
    fn validate_counts(lengths:&[u64],count:usize,record_budget:usize)->Result<(),LayoutError>{
        if lengths.is_empty()||lengths.len()>MAX_VOLUMES{return Err(LayoutError::VolumeCount);}
        if count>MAX_EXTENTS{return Err(LayoutError::ExtentCount);}
        if record_budget>MAX_EXTENTS||count>record_budget{return Err(LayoutError::RecordBudget);}
        Ok(())
    }
    /// Consume caller-owned records to avoid a second full record allocation.
    /// The caller sets a record-count budget within the hard library limit.
    /// This does not bound allocator overhead or total process RSS.
    pub fn build_owned(volume_lengths:&[u64],mut sorted:Vec<Extent>,record_budget:usize)
        ->Result<Self,LayoutError>{
        Self::validate_counts(volume_lengths,sorted.len(),record_budget)?;
        for (i,e) in sorted.iter().enumerate(){
            validate_extent(volume_lengths,i,e)?;
        }
        sorted.sort_unstable();
        let mut coverage=Vec::with_capacity(volume_lengths.len());
        let mut starts=Vec::with_capacity(volume_lengths.len()+1);
        let mut pos=0;
        let mut totals=Totals{volumes:volume_lengths.len(),extents:sorted.len(),..Totals::default()};
        for (volume,&length) in volume_lengths.iter().enumerate(){
            starts.push(pos);
            let mut c=Coverage{length,..Coverage::default()};
            let mut end=0;
            while let Some(e)=sorted.get(pos).filter(|e|e.volume==volume){
                let next=e.offset+e.length; // checked during validation
                c.extents+=1;
                if c.extents>1 && sorted[pos-1]==*e{totals.duplicate_extents+=1;}
                c.referenced_bytes+=u128::from(e.length);
                if e.offset>end{
                    c.gaps+=1;
                }else if e.offset<end{
                    c.overlapping_extents+=1;
                }
                c.covered_bytes+=next.saturating_sub(end.max(e.offset));
                end=end.max(next);
                pos+=1;
            }
            if end<length{c.gaps+=1;}
            c.uncovered_bytes=length-c.covered_bytes;
            c.overlap_bytes=c.referenced_bytes-u128::from(c.covered_bytes);
            totals.length+=u128::from(c.length);
            totals.referenced_bytes+=c.referenced_bytes;
            totals.covered_bytes+=u128::from(c.covered_bytes);
            totals.overlap_bytes+=c.overlap_bytes;
            totals.uncovered_bytes+=u128::from(c.uncovered_bytes);
            totals.overlapping_extents+=c.overlapping_extents;
            totals.gaps+=c.gaps;
            coverage.push(c);
        }
        starts.push(pos);
        Ok(Self{sorted,coverage,starts,totals})
    }
    pub fn volumes(&self)->&[Coverage]{&self.coverage}
    pub fn extent_count(&self)->usize{self.sorted.len()}
    /// Constant-time summary of the already validated geometry.
    pub fn totals(&self)->Totals{self.totals}
    pub fn has_overlaps(&self)->bool{self.totals.overlapping_extents!=0}
    /// Exact geometry comparison, ignoring original record ordering.
    /// A match says nothing about payload bytes, identity or read eligibility.
    pub fn same_geometry(&self,other:&Self)->bool{
        self.totals==other.totals&&self.coverage==other.coverage&&self.sorted==other.sorted
    }
    /// Bounded sorted record page for inspection, not a read operation.
    /// The cursor is an extent ordinal within the selected volume.
    pub fn page(&self,volume:usize,start:usize,limit:usize)->Result<&[Extent],LayoutError>{
        if !(1..=MAX_PAGE).contains(&limit){return Err(LayoutError::PageBounds);}
        let count=self.coverage.get(volume).ok_or(LayoutError::PageBounds)?.extents;
        if start>count{return Err(LayoutError::PageBounds);}
        let base=self.starts[volume];
        Ok(&self.sorted[base+start..base+start.saturating_add(limit).min(count)])
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    fn e(volume:usize,offset:u64,length:u64)->Extent{Extent{volume,offset,length}}
    #[test]
    fn coverage_counts_nested_duplicate_and_adjacent_extents(){
        let input=[e(0,12,3),e(0,2,8),e(0,4,2),e(0,2,8),e(0,10,2),e(1,0,4)];
        let map=ExtentInventory::build(&[20,4,7,0],&input).unwrap();
        assert_eq!(map.extent_count(),6);
        assert!(map.has_overlaps());
        assert_eq!(map.volumes()[0],Coverage{length:20,extents:5,
            referenced_bytes:23,covered_bytes:13,overlap_bytes:10,
            overlapping_extents:2,uncovered_bytes:7,gaps:2});
        assert_eq!(map.volumes()[1].gaps,0);
        assert_eq!(map.volumes()[2].gaps,1);
        assert_eq!(map.volumes()[3].gaps,0);
        assert_eq!(map.page(0,0,2).unwrap(),&[e(0,2,8),e(0,2,8)]);
        assert_eq!(map.page(0,4,8).unwrap(),&[e(0,12,3)]);
        assert!(map.page(0,5,1).unwrap().is_empty());
        assert_eq!(input[0],e(0,12,3));
    }
    #[test]
    fn checked_limits_and_bounds(){
        for (entry,error) in [
            (e(1,0,1),LayoutError::MissingVolume(0)),
            (e(0,0,0),LayoutError::EmptyExtent(0)),
            (e(0,u64::MAX,1),LayoutError::EndOverflow(0)),
            (e(0,9,2),LayoutError::OutsideVolume(0)),
        ]{
            assert_eq!(ExtentInventory::build(&[10],&[entry]).unwrap_err(),error);
        }
        assert_eq!(ExtentInventory::build(&[],&[]).unwrap_err(),LayoutError::VolumeCount);
        let m=ExtentInventory::build(&[10],&[e(0,0,10)]).unwrap();
        assert!(!m.has_overlaps());
        assert!(m.page(0,0,0).is_err());
        assert!(m.page(0,0,MAX_PAGE+1).is_err());
        assert!(m.page(0,2,1).is_err());
        assert!(m.page(1,0,1).is_err());
    }
    #[test]
    fn owned_records_budget_and_geometry_comparison(){
        let input=vec![e(0,4,2),e(0,0,2),e(0,0,2),e(1,0,5)];
        let a=ExtentInventory::build(&[10,5],&input).unwrap();
        let b=ExtentInventory::build_owned(&[10,5],input.iter().rev().copied().collect(),4).unwrap();
        assert!(a.same_geometry(&b));
        assert_eq!(a.totals(),Totals{volumes:2,extents:4,length:15,referenced_bytes:11,
            covered_bytes:9,overlap_bytes:2,uncovered_bytes:6,overlapping_extents:1,
            gaps:2,duplicate_extents:1});
        assert_eq!(ExtentInventory::build_owned(&[10,5],input.clone(),3).unwrap_err(),LayoutError::RecordBudget);
        assert!(ExtentInventory::build_owned(&[10,5],input.clone(),MAX_EXTENTS+1).is_err());
        let mut changed=input;changed[0].offset=5;
        let c=ExtentInventory::build_owned(&[10,5],changed,4).unwrap();
        assert_eq!(a.totals(),c.totals());
        assert!(!a.same_geometry(&c));
    }
    #[test]
    fn logical_layout_checks_contiguity_and_volume_bounds(){
        let a=LogicalExtent{stored:e(0,4,2),logical_offset:0,logical_length:8};
        let b=LogicalExtent{stored:e(1,4,3),logical_offset:8,logical_length:12};
        assert_eq!(validate_logical_layout(&[6,7],&[a,b],20,2),Ok(()));
        assert_eq!(validate_logical_layout(&[6,6],&[a,b],20,2),
            Err(LogicalLayoutError::Physical(LayoutError::OutsideVolume(1))));
        assert_eq!(validate_logical_layout(&[6],&[a,b],20,2),
            Err(LogicalLayoutError::Physical(LayoutError::MissingVolume(1))));
        for offset in [7,9]{
            assert_eq!(validate_logical_layout(&[6,7],&[a,LogicalExtent{logical_offset:offset,..b}],20,2),
                Err(LogicalLayoutError::NonContiguous(1)));
        }
        assert_eq!(validate_logical_layout(&[6,7],&[a,b],21,2),
            Err(LogicalLayoutError::LengthMismatch));
        assert_eq!(validate_logical_layout(&[6,7],&[a,b],19,2),
            Err(LogicalLayoutError::LengthMismatch));
        assert_eq!(validate_logical_layout(&[6,7],&[a,b],20,1),
            Err(LogicalLayoutError::Physical(LayoutError::RecordBudget)));
    }
    #[test]
    fn logical_layout_rejects_empty_ranges_and_overflow(){
        let a=LogicalExtent{stored:e(0,0,1),logical_offset:0,logical_length:u64::MAX};
        let b=LogicalExtent{stored:e(0,1,1),logical_offset:u64::MAX,logical_length:1};
        assert_eq!(validate_logical_layout(&[2],&[a,b],u64::MAX,2),
            Err(LogicalLayoutError::LogicalOverflow(1)));
        assert_eq!(validate_logical_layout(&[2],&[LogicalExtent{logical_length:0,..a}],0,1),
            Err(LogicalLayoutError::EmptyLogicalRange(0)));
        assert_eq!(validate_logical_layout(&[2],&[],0,0),Ok(()));
        assert_eq!(validate_logical_layout(&[2],&[],1,0),Err(LogicalLayoutError::LengthMismatch));
    }
    #[test]
    fn extreme_sizes_do_not_overflow(){
        let m=ExtentInventory::build(&[u64::MAX],&[e(0,0,u64::MAX),e(0,0,u64::MAX)]).unwrap();
        assert_eq!(m.volumes()[0].covered_bytes,u64::MAX);
        assert_eq!(m.volumes()[0].referenced_bytes,2*u128::from(u64::MAX));
        assert_eq!(m.volumes()[0].overlap_bytes,u128::from(u64::MAX));
        let m=ExtentInventory::build(&[u64::MAX,u64::MAX],&[e(0,0,u64::MAX),e(1,0,u64::MAX)]).unwrap();
        assert_eq!(m.totals().length,2*u128::from(u64::MAX));
        assert_eq!(m.totals().covered_bytes,m.totals().length);
        assert_eq!(m.totals().uncovered_bytes,0);
    }
}
