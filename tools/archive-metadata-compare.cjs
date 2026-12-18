'use strict';
// Read-only comparison of already generated archive summaries.
// No archive data reads, runtime calls, preparation or authorization decisions.
function compareArchiveMetadata(left, right) {
  const missing = [], differences = [];
  const obj = v => v !== null && typeof v === 'object' && !Array.isArray(v);
  const str = v => typeof v === 'string' && v.trim() !== '' ? v : null;
  const count = v => Number.isSafeInteger(v) && v > 0 ? v : null;
  const crc = v => typeof v === 'number' && Number.isInteger(v) && v >= 0 && v <= 0xffffffff
    ? v.toString(16).padStart(8, '0')
    : typeof v === 'string' && /^[0-9a-f]{1,8}$/i.test(v)
      ? v.toLowerCase().padStart(8, '0') : null;
  function compare(field, a, b) {
    if (a === null || b === null || a === undefined || b === undefined) missing.push(field);
    else if (a !== b) differences.push(field);
  }
  const a = obj(left) ? left : {}, b = obj(right) ? right : {};
  const x = obj(a.archive) ? a.archive : {}, y = obj(b.archive) ? b.archive : {};
  for (const k of ['title_id', 'version', 'package_name']) compare(k, str(a[k]), str(b[k]));
  compare('packed_bytes', count(a.packed_bytes), count(b.packed_bytes));
  compare('archive.format', str(x.format)?.toLowerCase(), str(y.format)?.toLowerCase());
  compare('archive.index_crc32', crc(x.index_crc32), crc(y.index_crc32));
  for (const k of ['files', 'chunks', 'logical_bytes']) compare('archive.' + k, count(x[k]), count(y[k]));
  // Missing, null and blank optional identifiers are unavailable.
  // An identifier available on only one side makes the result incomplete.
  const xid = str(x.archive_id), yid = str(y.archive_id);
  const invalidId = v => v != null && typeof v !== 'string';
  if (invalidId(x.archive_id) || invalidId(y.archive_id)) missing.push('archive.archive_id');
  else if (xid !== null || yid !== null) compare('archive.archive_id', xid, yid);
  function volumeMap(v) {
    if (!Array.isArray(v) || v.length === 0) return null;
    const m = new Map();
    for (const entry of v) {
      if (!obj(entry) || !str(entry.name) || count(entry.size) === null || m.has(entry.name)) return null;
      m.set(entry.name, entry);
    }
    return m;
  }
  const av = volumeMap(x.volumes), bv = volumeMap(y.volumes);
  if (!av || !bv) missing.push('archive.volumes');
  else {
    compare('archive.volumes.length', av.size, bv.size);
    for (const name of new Set([...av.keys(), ...bv.keys()])) {
      if (!av.has(name) || !bv.has(name)) { differences.push('archive.volumes.' + name); continue; }
      const u = av.get(name), v = bv.get(name), key = 'archive.volumes.' + name;
      compare(key + '.size', count(u.size), count(v.size));
      compare(key + '.header_crc32', crc(u.header_crc32), crc(v.header_crc32));
    }
  }
  return {
    status: missing.length ? 'metadata_incomplete' : differences.length ? 'metadata_mismatch' : 'metadata_match',
    differences, missing,
    payload_verified: false
  };
}
module.exports = { compareArchiveMetadata };
