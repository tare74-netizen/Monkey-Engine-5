# Source provenance

The new Monkey Engine is developed as an independent internal implementation.
Monkey Mount v4.4-rc8 (commit bf51bfcc9251b747425b26dfd167f3dafa535c59)
is the visual and user-facing behavior reference and historical repository
starting point, not a description of the current engine architecture.
The paths below identify specific historical imports; they do not imply that
the new engine as a whole is a modified RC6 or RC8 runtime.

| Destination | Original path | Git blob |
| --- | --- | --- |
| src/archive_metadata_cache.rs | rc6/vendor/kraken-runtime/src/archive_metadata_cache.rs | 92279dffa8a16fa8fb85bcf7d4f8cb839f1e2e4f |
| tools/archive-metadata-compare.cjs | rc6/tools/archive-metadata-compare.cjs | c54f8479ec01aac05fc65075bdc05938fcaef981 |
| tests/archive-metadata-compare.test.cjs | rc6/tests/archive-metadata-compare.test.cjs | 3f10ab9b75d1fbfb4fd00bac995ec131d853eba6 |

Original files are preserved. See the repository LICENSE, COPYING,
rc6/vendor/kraken-runtime/LICENSE and associated notices for license context.
New portable package files are GPL-3.0-or-later. Attribution is not removed.

No platform runtime binaries or platform-specific implementation were copied
into this package. The RC8 tree is inherited through the branch history only.

Review follow-up: the Rust and JS metadata comparators and JS tests in this independent directory were modified after import. The table records the original source blobs, not current blob IDs. Original RC8 files are unchanged.

## RC8 visual assets

The host laboratory reads the static part of the original
`rc6/vendor/kraken-runtime/src/ui.html` at the inherited RC8 baseline.
It also serves `rc6/newui/icon0.png` and `rc6/newui/monkey-mascot.webp`.
`tools/rc8-theme.css` is a retained copy of the original stylesheet.
All applicable original notices and credits remain in the repository and UI.
The new host JavaScript and Python JSON adapter are independent implementations;
they do not execute the original console runtime script.

## Local reader components

`local_zstd_reader.rs`, `local_collection.rs` and `multipart_source.rs`
are independent ordinary-data implementations. They share standard ZSTD
library decoding and existing portable storage, indexing and RAM-cache
primitives. Generic local block reading supports standard LZ4 frames with
caller-supplied stored CRC32, in addition to raw LZ4 blocks. This is not
a parser for the legacy AMPRPAK4 LZ4 archive index. The strict single-frame
ZSTD check is shared with the offline archive reader. No Kraken or AMPR
runtime dependency is introduced.
