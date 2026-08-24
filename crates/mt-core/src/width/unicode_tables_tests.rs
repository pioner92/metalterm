use super::char_width;
use std::hint::black_box;
use std::time::Instant;

const ASCII_CORPUS: &[u8; 64] = b"MetalTerm ASCII width benchmark: git log --oneline | head -20 01";
const DEFAULT_ROUNDS: usize = 1_000_000;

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

#[test]
#[ignore = "manual S060 release-mode performance harness"]
fn ascii_char_width_release_sample() {
    assert!(
        !cfg!(debug_assertions),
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
