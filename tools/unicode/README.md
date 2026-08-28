# Reproducible Unicode property tables

S060 generates compact Rust ranges for Unicode width and extended-grapheme properties.
S062 ships the grapheme ranges for streaming segmentation while `char_width` continues to
use `unicode-width`; the width ranges and official boundary corpus remain test-only.

## Inputs and provenance

`sources.json` pins Unicode 17.0.0 URLs and SHA-256 values for
`DerivedEastAsianWidth.txt`, `GraphemeBreakProperty.txt`, `DerivedCoreProperties.txt`
(`Indic_Conjunct_Break`), `emoji-data.txt`, `emoji-variation-sequences.txt`, and the whole
`GraphemeBreakTest.txt` fixture. URLs are metadata only: `generate.py` has no downloader
and never accesses the network. Supply an already populated UCD directory with the paths
from the manifest.

The parity target is `libghostty-vt` 0.2.1 at Ghostty
`a887df42c56f6de86c0fe6da9c4eeca37931e083`. That commit pins uucode 0.2.0 through Zig
package hash `uucode-0.2.0-ZZjBPqZVVABQepOqZHR7vV_NcaN-wats0IB6o-Exj6m9`; its cached
archive SHA-256 is also recorded in the manifest. Ghostty/uucode, these generated tables,
and the shipped `unicode-width` 0.2.2 dependency all use Unicode 17.0.0, so the exact
version skew is `none` on both comparisons.

Ghostty tailors segmentation by treating isolated emoji modifiers differently from the
default UAX #29 rule and filters controls before its no-control grapheme kernel. The data
here remains canonical Unicode input: `Emoji_Modifier`, `Extended_Pictographic`, GCB, and
InCB are stored separately enough for S062 to implement and document that tailoring.

## Regenerate and verify

Use Python 3's standard library only. With the pinned uucode UCD directory already
available locally:

```sh
UNICODE_UCD_DIR=/path/to/uucode/ucd
rtk python3 tools/unicode/generate.py --source-dir "$UNICODE_UCD_DIR" --self-test
rtk python3 tools/unicode/generate.py --source-dir "$UNICODE_UCD_DIR" --write
rtk python3 tools/unicode/generate.py --source-dir "$UNICODE_UCD_DIR" --check
rtk python3 tools/unicode/generate.py --source-dir "$UNICODE_UCD_DIR" --check
```

Validation is fail-closed: every input is checksummed and its version header is checked
before parsing. `--self-test` also proves that a corrupted input and a checksum-valid file
with a wrong version marker are both rejected, and that two in-process generations are
byte-identical. `--write` and `--check` cover both `unicode_tables.rs` and the generated
test-only `grapheme_break_tests.rs` corpus.

For the generator RAM gate on macOS:

```sh
rtk proxy /usr/bin/time -l python3 tools/unicode/generate.py --source-dir "$UNICODE_UCD_DIR" --check
```

The generated format packs one inclusive range into one `u64`: 21 bits each for start and
end plus eight property bits. Both tables are sorted, normalized, non-overlapping, and
cover U+0000 through U+10FFFF without a 1,114,112-entry scalar array. Width entries combine
East_Asian_Width with Emoji_Presentation; grapheme entries combine
Grapheme_Cluster_Break, Indic_Conjunct_Break, Extended_Pictographic, and Emoji_Modifier.
The exact 371 emoji variation bases are emitted as a sorted `u32` lookup: 1,484 bytes,
with both VS15 and VS16 required for every accepted base.

The artifact contains 613 width ranges and 2,168 grapheme ranges: 22,248 packed bytes in
the generated source, of which the shipped grapheme payload is 17,344 bytes. Generation
emits all 766 official GraphemeBreakTest cases (1,990 code points and 2,756 boundary
markers) into the test-only corpus. Exact S060 generation measurements remain in its
session card; S062 records shipped table and conformance evidence separately.
