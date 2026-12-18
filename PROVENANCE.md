# Source provenance

Monkey Engine 5 is developed as an independent engine implementation.
Monkey Mount v4.4-rc8 (commit bf51bfcc9251b747425b26dfd167f3dafa535c59)
remains a historical starting point and visual and behavioral development
reference. This repository starts with a separate Git history.

## Historical source imports

| Destination | Historical source path | Original Git blob |
| --- | --- | --- |
| src/archive_metadata_cache.rs | rc6/vendor/kraken-runtime/src/archive_metadata_cache.rs | 92279dffa8a16fa8fb85bcf7d4f8cb839f1e2e4f |
| tools/archive-metadata-compare.cjs | rc6/tools/archive-metadata-compare.cjs | c54f8479ec01aac05fc65075bdc05938fcaef981 |
| tests/archive-metadata-compare.test.cjs | rc6/tests/archive-metadata-compare.test.cjs | 3f10ab9b75d1fbfb4fd00bac995ec131d853eba6 |

These files were modified after import. The blob IDs identify original
sources, not current file contents. Historical paths refer to the earlier
Monkey Mount repository, not directories bundled in this repository.
Original attribution and applicable license obligations remain in effect.
The historical license reference is rc6/vendor/kraken-runtime/LICENSE
and associated notices in that repository. See COPYING for GPL version 3.

## Visual reference

tools/rc8-theme.css is a retained stylesheet from the earlier project.
The host laboratory was designed to use the historical static UI at
rc6/vendor/kraken-runtime/src/ui.html and assets rc6/newui/icon0.png and
rc6/newui/monkey-mascot.webp. These reference files are not included in
this snapshot. Reference-dependent tooling may still require access to
the earlier development tree. The new host JavaScript and Python JSON
adapter were developed independently of the original console runtime script.

## Current package

The local reader components local_zstd_reader.rs, local_collection.rs and
multipart_source.rs are documented as independent implementations.
The direct Cargo dependencies are zstd, lz4_flex, sha2, serde_json and
crc32fast. No Kraken or AMPR runtime is declared as a Cargo dependency.
No claim of complete file-level copyright clearance or standalone operation
of every development tool is made. Historical attribution is not a claim
of a current runtime dependency.
