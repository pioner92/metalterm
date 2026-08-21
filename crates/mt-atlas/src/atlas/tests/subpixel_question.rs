use super::*;
use std::collections::BTreeSet;

/// Grid padding, device pixels at 2× (the design's padX = 34 pt).
const PAD_X: f64 = 68.0;

fn buckets_used(size: f64, scale: f64) -> (BTreeSet<u8>, f64) {
    let font = Font::new(size, scale).expect("no usable monospace font");
    let cell_w = font.cell_width() * scale;
    let buckets = (0..200u16)
        .map(|col| Atlas::split_pen(PAD_X + f64::from(col) * cell_w).1)
        .collect();
    (buckets, cell_w)
}

#[test]
fn an_integral_cell_width_only_ever_uses_bucket_zero() {
    let (buckets, cell_w) = buckets_used(15.0, 2.0);
    assert_eq!(
        cell_w,
        cell_w.round(),
        "15 pt should give a whole-pixel cell"
    );
    assert_eq!(
        buckets,
        BTreeSet::from([0]),
        "an integral cell width used more than one bucket"
    );
}

#[test]
fn a_fractional_cell_width_needs_every_bucket() {
    // 13 pt: 0.6 em × 13 × 2 = 15.6 device pixels.
    let (buckets, cell_w) = buckets_used(13.0, 2.0);
    assert_ne!(
        cell_w,
        cell_w.round(),
        "13 pt should give a fractional cell"
    );
    assert_eq!(
        buckets,
        BTreeSet::from([0, 1, 2]),
        "a fractional cell width did not exercise all three buckets"
    );
}

#[test]
fn variants_cost_nothing_at_sizes_that_do_not_need_them() {
    // Only the buckets a size actually uses get rasterized, so the 3× figure is a
    // worst case, not a fixed tax.
    let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
    let cell_w = atlas.font().cell_width() * 2.0;
    for col in 0..80u16 {
        let (_, bucket) = Atlas::split_pen(PAD_X + f64::from(col) * cell_w);
        atlas.index_for('M', Style::Regular, bucket);
    }
    assert_eq!(
        atlas.rasterized(),
        1,
        "80 columns of 'M' at an integral cell width rasterized more than one variant"
    );
}

#[test]
fn reachable_buckets_matches_what_the_columns_actually_use() {
    let integral = Font::new(15.0, 2.0).unwrap().cell_width() * 2.0;
    assert_eq!(Atlas::reachable_buckets(PAD_X, integral, 200), vec![0]);

    let fractional = Font::new(13.0, 2.0).unwrap().cell_width() * 2.0;
    assert_eq!(
        Atlas::reachable_buckets(PAD_X, fractional, 200),
        vec![0, 1, 2]
    );
}

/// Warming must respect the reachable set, or the app pays the 3× cost the previous
/// test says it avoids. This is the path the renderer actually takes.
#[test]
fn warming_the_way_the_renderer_does_rasterizes_only_reachable_variants() {
    let font = Font::new(15.0, 2.0).unwrap();
    let cell_w = font.cell_width() * 2.0;
    let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());

    let buckets = Atlas::reachable_buckets(PAD_X, cell_w, 200);
    atlas.warm_buckets('!'..='~', &buckets);
    let reachable = atlas.rasterized();

    let mut naive = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
    naive.warm('!'..='~');

    assert_eq!(
        naive.rasterized(),
        reachable * 3,
        "the all-buckets warm should cost exactly 3x at this size"
    );
    assert!(reachable > 0);
}

#[test]
fn snapping_instead_of_varying_would_misplace_glyphs_at_fractional_sizes() {
    // The alternative to variants is rounding each column to a whole pixel. Over a
    // line that accumulates into visibly uneven spacing, which is the thing the
    // design's ruler row is drawn to expose.
    let font = Font::new(13.0, 2.0).unwrap();
    let cell_w = font.cell_width() * 2.0;
    let mut worst: f64 = 0.0;
    for col in 0..80u16 {
        let exact = PAD_X + f64::from(col) * cell_w;
        worst = worst.max((exact.round() - exact).abs());
    }
    assert!(
        worst > 0.4,
        "expected snapping to misplace a column by ~half a pixel, got {worst}"
    );

    // With variants the residual error is bounded by half a bucket, 1/6 px.
    let mut worst_variant: f64 = 0.0;
    for col in 0..80u16 {
        let exact = PAD_X + f64::from(col) * cell_w;
        let (pen, bucket) = Atlas::split_pen(exact);
        worst_variant = worst_variant.max((pen + f64::from(bucket) / 3.0 - exact).abs());
    }
    assert!(
        worst_variant <= 1.0 / 6.0 + 1e-9,
        "variant placement error {worst_variant} exceeds a sixth of a pixel"
    );
}
