'use strict';
const {compareArchiveMetadata}=require('../tools/archive-metadata-compare.cjs');
function runTests(compareArchiveMetadata) {
 const base = {
   title_id: 'PPSA99999', version: '01.000.000', package_name: 'Synthetic archive',
   packed_bytes: 4096,
   archive: {format:'zstd',index_crc32:'0012abcd',files:5,chunks:12,logical_bytes:8192,
     volumes:[{name:'part-000.pak',size:2048,header_crc32:123,path:'/sample/a'},
              {name:'part-001.pak',size:2048,header_crc32:456,path:'/sample/b'}]}
 };
 const copy = () => JSON.parse(JSON.stringify(base));
 const cases = [];
 function test(name, edit, expected, field) {
   const other = copy(); edit(other);
   const result = compareArchiveMetadata(base, other);
   if (result.status !== expected || result.payload_verified !== false ||
       (field && ![...result.differences,...result.missing].includes(field)))
     throw Error(name + ': ' + JSON.stringify(result));
   cases.push(name);
 }
 test('identical metadata', ()=>{}, 'metadata_match');
 test('different physical paths', b=>b.archive.volumes.forEach(v=>v.path='/elsewhere/'+v.name),'metadata_match');
 test('volume ordering', b=>b.archive.volumes.reverse(),'metadata_match');
 test('CRC representation', b=>{b.archive.index_crc32=0x12abcd;b.archive.volumes[0].header_crc32='0000007B';},'metadata_match');
 test('title ID differs',b=>b.title_id='PPSA99998','metadata_mismatch','title_id');
 test('version differs',b=>b.version='02.000.000','metadata_mismatch','version');
 test('package name differs',b=>b.package_name='Different','metadata_mismatch','package_name');
 test('packed size differs',b=>b.packed_bytes++,'metadata_mismatch','packed_bytes');
 test('format differs',b=>b.archive.format='lz4','metadata_mismatch','archive.format');
 test('index CRC differs',b=>b.archive.index_crc32='ffffffff','metadata_mismatch','archive.index_crc32');
 test('file count differs',b=>b.archive.files++,'metadata_mismatch','archive.files');
 test('chunk count differs',b=>b.archive.chunks++,'metadata_mismatch','archive.chunks');
 test('logical size differs',b=>b.archive.logical_bytes++,'metadata_mismatch','archive.logical_bytes');
 test('volume size differs',b=>b.archive.volumes[0].size++,'metadata_mismatch','archive.volumes.part-000.pak.size');
 test('volume CRC differs',b=>b.archive.volumes[0].header_crc32++,'metadata_mismatch','archive.volumes.part-000.pak.header_crc32');
 test('volume name differs',b=>b.archive.volumes[0].name='other.pak','metadata_mismatch');
 test('missing volume',b=>b.archive.volumes.pop(),'metadata_mismatch','archive.volumes.length');
 test('missing index CRC',b=>delete b.archive.index_crc32,'metadata_incomplete','archive.index_crc32');
 test('invalid count',b=>b.archive.files=-1,'metadata_incomplete','archive.files');
 test('duplicate volume name',b=>b.archive.volumes[1].name=b.archive.volumes[0].name,'metadata_incomplete','archive.volumes');
 test('one-sided archive identifier',b=>b.archive.archive_id='sample','metadata_incomplete','archive.archive_id');
 test('missing archive',b=>delete b.archive,'metadata_incomplete');
 test('mismatch with incomplete fields',b=>{b.title_id='PPSA99998';delete b.archive.index_crc32;},'metadata_incomplete','archive.index_crc32');
 test('one-sided identifier with differing title',b=>{b.archive.archive_id='sample';b.title_id='other';},'metadata_incomplete','archive.archive_id');
 for (const left of [undefined,null,'',' ']) {
   for (const right of [undefined,null,'',' ']) {
     const a=copy(), b=copy();
     a.archive.archive_id=left; b.archive.archive_id=right;
     const r=compareArchiveMetadata(a,b);
     if(r.status!=='metadata_match'||r.payload_verified!==false) throw Error('optional IDs: '+JSON.stringify(r));
   }
 }
 cases.push('absent and blank optional identifiers');
 {
   const a=copy(), b=copy(); a.archive.archive_id='first'; b.archive.archive_id='second';
   if(compareArchiveMetadata(a,b).status!=='metadata_mismatch') throw Error('different IDs');
   cases.push('different nonempty optional identifiers');
 }
 return cases;
}
for (const name of runTests(compareArchiveMetadata)) console.log('PASS '+name);
