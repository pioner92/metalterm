use super::unicode_tables::{
    EMOJI_VARIATION_BASE_COUNT, EMOJI_VARIATION_BASES, EMOJI_VARIATION_PAYLOAD_BYTES,
    EastAsianWidth, GENERATOR_FNV1A64, GRAPHEME_BREAK_TEST_BOUNDARIES, GRAPHEME_BREAK_TEST_CASES,
    GRAPHEME_BREAK_TEST_CODEPOINTS, GRAPHEME_RANGE_COUNT, GRAPHEME_RANGES, GraphemeClusterBreak,
    IndicConjunctBreak, MANIFEST_FNV1A64, MANIFEST_SHA256, PACKED_PAYLOAD_BYTES, SOURCE_SHA256S,
    UNICODE_VERSION, WIDTH_RANGE_COUNT, WIDTH_RANGES, grapheme_properties, is_emoji_variation_base,
    unpack_end, unpack_start, unpack_value, width_properties,
};
use super::{
    UNICODE_DATA_VERSION, UNICODE_WIDTH_RUNTIME_VERSION, VariationSelectorEffect, char_width,
    variation_selector_effect,
};
use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

const ASCII_CORPUS: &[u8; 64] = b"MetalTerm ASCII width benchmark: git log --oneline | head -20 01";
const DEFAULT_ROUNDS: usize = 1_000_000;
const GENERATOR: &[u8] = include_bytes!("../../../../tools/unicode/generate.py");
const MANIFEST: &[u8] = include_bytes!("../../../../tools/unicode/sources.json");
const GENERATED_SOURCE: &[u8] = include_bytes!("unicode_tables.rs");

struct CountingAllocator;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static TEST_ALLOCATOR: CountingAllocator = CountingAllocator;

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.realloc(pointer, layout, new_size) }
    }
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut digest = 0xcbf2_9ce4_8422_2325_u64;
    for &byte in bytes {
        digest ^= u64::from(byte);
        digest = digest.wrapping_mul(0x0000_0100_0000_01b3);
    }
    digest
}

fn char_width_digest() -> u64 {
    let mut digest = 0xcbf2_9ce4_8422_2325_u64;
    for scalar in 0..=0x10_ffff {
        if let Some(c) = char::from_u32(scalar) {
            digest ^= u64::from(char_width(c));
            digest = digest.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    digest
}

#[test]
fn baseline_pins_every_char_width_output() {
    assert_eq!(char_width_digest(), 0xbeed_90d2_4c8e_3933);
}

fn width_value(codepoint: u32) -> u8 {
    let properties = width_properties(codepoint);
    properties.east_asian_width as u8 | (u8::from(properties.emoji_presentation) << 3)
}

fn grapheme_value(codepoint: u32) -> u8 {
    let properties = grapheme_properties(codepoint);
    properties.cluster_break as u8
        | ((properties.indic_conjunct_break as u8) << 4)
        | (u8::from(properties.extended_pictographic) << 6)
        | (u8::from(properties.emoji_modifier) << 7)
}

fn assert_every_transition(table: &[u64], lookup: fn(u32) -> u8) {
    assert!(!table.is_empty());
    assert_eq!(unpack_start(table[0]), 0);
    assert_eq!(unpack_end(*table.last().unwrap()), 0x10ffff);
    for &packed in table {
        let start = unpack_start(packed);
        let end = unpack_end(packed);
        let expected = unpack_value(packed);
        assert!(start <= end, "U+{start:04X}..U+{end:04X}");
        assert_eq!(lookup(start), expected, "range start U+{start:04X}");
        assert_eq!(lookup(end), expected, "range end U+{end:04X}");
    }
    for transition in table.windows(2) {
        let left_end = unpack_end(transition[0]);
        let right_start = unpack_start(transition[1]);
        assert_eq!(left_end + 1, right_start, "gap at U+{right_start:04X}");
        assert_ne!(
            unpack_value(transition[0]),
            unpack_value(transition[1]),
            "adjacent equal ranges at U+{right_start:04X} were not normalized"
        );
    }
}

#[test]
fn packed_tables_cover_every_range_transition() {
    assert_every_transition(WIDTH_RANGES, width_value);
    assert_every_transition(GRAPHEME_RANGES, grapheme_value);
}

#[test]
fn uax11_width_properties_cover_text_cjk_and_emoji() {
    assert_eq!(
        width_properties('A' as u32).east_asian_width,
        EastAsianWidth::Narrow
    );
    assert_eq!(
        width_properties('¡' as u32).east_asian_width,
        EastAsianWidth::Ambiguous
    );
    assert_eq!(
        width_properties('中' as u32).east_asian_width,
        EastAsianWidth::Wide
    );
    assert_eq!(
        width_properties('！' as u32).east_asian_width,
        EastAsianWidth::Fullwidth
    );
    assert_eq!(
        width_properties('ｦ' as u32).east_asian_width,
        EastAsianWidth::Halfwidth
    );
    assert!(width_properties('😀' as u32).emoji_presentation);
    assert!(!width_properties('©' as u32).emoji_presentation);
}

#[test]
fn uax29_properties_cover_controls_emoji_indic_and_hangul() {
    let gcb = |c: char| grapheme_properties(c as u32).cluster_break;
    assert_eq!(gcb('\r'), GraphemeClusterBreak::Cr);
    assert_eq!(gcb('\n'), GraphemeClusterBreak::Lf);
    assert_eq!(gcb('\0'), GraphemeClusterBreak::Control);
    assert_eq!(gcb('\u{0308}'), GraphemeClusterBreak::Extend);
    assert_eq!(gcb('\u{1f1e6}'), GraphemeClusterBreak::RegionalIndicator);
    assert_eq!(gcb('\u{0600}'), GraphemeClusterBreak::Prepend);
    assert_eq!(gcb('\u{0903}'), GraphemeClusterBreak::SpacingMark);
    assert_eq!(gcb('\u{200d}'), GraphemeClusterBreak::Zwj);

    assert_eq!(gcb('\u{1100}'), GraphemeClusterBreak::L);
    assert_eq!(gcb('\u{1161}'), GraphemeClusterBreak::V);
    assert_eq!(gcb('\u{11a8}'), GraphemeClusterBreak::T);
    assert_eq!(gcb('\u{ac00}'), GraphemeClusterBreak::Lv);
    assert_eq!(gcb('\u{ac01}'), GraphemeClusterBreak::Lvt);

    let woman = grapheme_properties('👩' as u32);
    assert!(woman.extended_pictographic);
    let modifier = grapheme_properties('\u{1f3fd}' as u32);
    assert_eq!(modifier.cluster_break, GraphemeClusterBreak::Extend);
    assert!(modifier.emoji_modifier);

    assert_eq!(
        grapheme_properties('\u{0915}' as u32).indic_conjunct_break,
        IndicConjunctBreak::Consonant
    );
    assert_eq!(
        grapheme_properties('\u{094d}' as u32).indic_conjunct_break,
        IndicConjunctBreak::Linker
    );
    assert_eq!(
        grapheme_properties('\u{0308}' as u32).indic_conjunct_break,
        IndicConjunctBreak::Extend
    );
}

#[test]
fn generated_artifact_pins_inputs_and_whole_fixture_counts() {
    assert_eq!(UNICODE_VERSION, UNICODE_DATA_VERSION);
    assert_eq!(UNICODE_WIDTH_RUNTIME_VERSION, UNICODE_DATA_VERSION);
    assert_eq!(SOURCE_SHA256S.len(), 6);
    assert_eq!(GRAPHEME_BREAK_TEST_CASES, 766);
    assert_eq!(GRAPHEME_BREAK_TEST_CODEPOINTS, 1_990);
    assert_eq!(GRAPHEME_BREAK_TEST_BOUNDARIES, 2_756);
    assert_eq!(WIDTH_RANGE_COUNT, WIDTH_RANGES.len());
    assert_eq!(GRAPHEME_RANGE_COUNT, GRAPHEME_RANGES.len());
    assert_eq!(EMOJI_VARIATION_BASE_COUNT, 371);
    assert_eq!(EMOJI_VARIATION_BASE_COUNT, EMOJI_VARIATION_BASES.len());
    assert_eq!(EMOJI_VARIATION_PAYLOAD_BYTES, 1_484);
    const { assert!(EMOJI_VARIATION_PAYLOAD_BYTES < 4 * 1_024) };
    assert_eq!(MANIFEST_SHA256.len(), 64);
    assert!(MANIFEST_SHA256.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(MANIFEST_FNV1A64, fnv1a64(MANIFEST));
    assert_eq!(GENERATOR_FNV1A64, fnv1a64(GENERATOR));
    assert!(black_box(PACKED_PAYLOAD_BYTES) <= 64 * 1024);
    assert!(GENERATED_SOURCE.len() <= 350 * 1024);
}

#[test]
fn unicode_17_emoji_variation_bases_are_exact_and_sorted() {
    assert!(
        EMOJI_VARIATION_BASES
            .windows(2)
            .all(|pair| pair[0] < pair[1])
    );
    for &base in EMOJI_VARIATION_BASES {
        assert!(is_emoji_variation_base(base));
        let base = char::from_u32(base).expect("variation base is a scalar");
        assert_eq!(
            variation_selector_effect(base, '\u{fe0e}'),
            Some(VariationSelectorEffect::Narrow)
        );
        assert_eq!(
            variation_selector_effect(base, '\u{fe0f}'),
            Some(VariationSelectorEffect::Wide)
        );
    }
    for invalid in ['x', 'A', '\u{fe0e}', '\u{fe0f}'] {
        assert_eq!(variation_selector_effect(invalid, '\u{fe0e}'), None);
        assert_eq!(variation_selector_effect(invalid, '\u{fe0f}'), None);
    }
    assert_eq!(variation_selector_effect('❤', '\u{301}'), None);
}

#[test]
#[ignore = "manual S060 release-mode performance harness"]
fn ascii_char_width_release_sample() {
    assert!(
        !black_box(cfg!(debug_assertions)),
        "run this evidence harness with --release"
    );
    let rounds = std::env::var("S060_BENCH_ROUNDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(DEFAULT_ROUNDS);
    let lookups = rounds * ASCII_CORPUS.len();
    let mut checksum = 0_u64;
    let started = Instant::now();
    for _ in 0..rounds {
        for &byte in ASCII_CORPUS {
            checksum = checksum.wrapping_add(u64::from(black_box(char_width(black_box(
                char::from(byte),
            )))));
        }
    }
    let elapsed = started.elapsed();
    let ns_per_lookup = elapsed.as_nanos() as f64 / lookups as f64;
    eprintln!(
        "S060 ascii_char_width sample_ns_per_lookup={ns_per_lookup:.6} lookups={lookups} elapsed_ns={} checksum={checksum}",
        elapsed.as_nanos()
    );
    assert_eq!(checksum, lookups as u64);
}

#[test]
#[ignore = "manual S060 release-mode performance and allocation harness"]
fn generated_lookup_release_samples() {
    assert!(
        !black_box(cfg!(debug_assertions)),
        "run this evidence harness with --release"
    );
    const CORPUS: &[u32] = &[
        0x0000, 0x000a, 0x000d, 0x0020, 0x0041, 0x007e, 0x00a1, 0x0308, 0x0600, 0x0903, 0x0915,
        0x094d, 0x1100, 0x1161, 0x11a8, 0x200d, 0x231a, 0x2764, 0xac00, 0xac01, 0xff01, 0xff66,
        0x1f1e6, 0x1f1ff, 0x1f3fd, 0x1f469, 0x1f600, 0x1f9d1, 0x20000, 0xe0020, 0xe007f, 0x10ffff,
    ];
    let rounds = std::env::var("S060_LOOKUP_ROUNDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(500_000_usize);
    let lookups = rounds * CORPUS.len();
    let mut samples = [0.0_f64; 7];
    for (sample_index, sample) in samples.iter_mut().enumerate() {
        let mut checksum = 0_u64;
        ALLOCATIONS.store(0, Ordering::Relaxed);
        let started = Instant::now();
        for _ in 0..rounds {
            for &codepoint in CORPUS {
                let properties = black_box(grapheme_properties(black_box(codepoint)));
                checksum = checksum.wrapping_add(u64::from(properties.cluster_break as u8));
                checksum = checksum.wrapping_add(u64::from(properties.indic_conjunct_break as u8));
                checksum = checksum.wrapping_add(u64::from(properties.extended_pictographic));
                checksum = checksum.wrapping_add(u64::from(properties.emoji_modifier));
            }
        }
        let elapsed = started.elapsed();
        let allocations = ALLOCATIONS.load(Ordering::Relaxed);
        *sample = elapsed.as_nanos() as f64 / lookups as f64;
        eprintln!(
            "S060 generated_lookup sample={} ns_per_lookup={:.6} lookups={lookups} elapsed_ns={} allocations={allocations} checksum={checksum}",
            sample_index + 1,
            *sample,
            elapsed.as_nanos()
        );
        assert_eq!(
            allocations,
            0,
            "lookup allocated in sample {}",
            sample_index + 1
        );
        black_box(checksum);
    }
    samples.sort_by(f64::total_cmp);
    let median = samples[3];
    eprintln!("S060 generated_lookup median_ns_per_lookup={median:.6}");
    assert!(
        median <= 50.0,
        "generated lookup median {median:.6} ns exceeds 50 ns"
    );
}
