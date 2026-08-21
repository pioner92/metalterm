use super::*;

/// The shipped default terminal size — `mt_core::settings`'s `Field::FontSize` default,
/// **not** the 15.0 the golden tests happen to construct — on a Retina backing scale.
/// The setting's range is 10.0–20.0 in half-point steps.
const GRID_PT: f64 = 14.0;
const SCALE: f64 = 2.0;

/// Every subpixel bucket a layout can reach — the 3× multiplier, assumed rather than
/// measured in every discussion of atlas pressure so far.
const ALL_BUCKETS: [u8; 3] = [0, 1, 2];

struct Reading {
    occupancy: f32,
    /// Pictures the sheet held when the counter first moved — the capacity, exact
    /// rather than interpolated, because the counter is read after every key.
    entries_at_first_failure: Option<usize>,
}

fn grid_atlas() -> Atlas {
    Atlas::new(FontSet::new(GRID_PT, SCALE).expect("no usable monospace font"))
}

/// Asks for every `(char, style, bucket)` in the population and reads the counter after
/// each, so the count at the *first* miss is exact rather than interpolated.
fn feed(
    a: &mut Atlas,
    chars: impl IntoIterator<Item = char>,
    styles: &[Style],
    buckets: &[u8],
) -> Reading {
    let before = a.pack_failures();
    let mut at_first = None;
    for c in chars {
        for &style in styles {
            for &bucket in buckets {
                a.index_for(c, style, bucket);
                if at_first.is_none() && a.pack_failures() > before {
                    // Minus the blank at index 0, which is never packed.
                    at_first = Some(a.entries().len() - 1);
                }
            }
        }
        // The pending queue holds every coverage bitmap until a caller drains it; the
        // renderer drains it every frame and this measurement is not about that memory.
        a.take_uploads();
    }
    Reading {
        occupancy: a.occupancy(),
        entries_at_first_failure: at_first,
    }
}

fn ascii() -> impl Iterator<Item = char> {
    ' '..='~'
}

/// Latin-1, Latin Extended-A, Greek and Cyrillic: everything a European working day and
/// a `LANG`-aware program put on screen.
fn european() -> impl Iterator<Item = char> {
    ('\u{a0}'..='\u{17f}').chain('\u{370}'..='\u{4ff}')
}

/// Box drawing, blocks and geometric shapes — the TUI frame alphabet. Synthesised rather
/// than rasterised (`atlas.rs:494`), so one picture per character and no bucket variants.
fn tui_frames() -> impl Iterator<Item = char> {
    '\u{2500}'..='\u{259f}'
}

/// Every CJK Unified Ideograph. Not a session — a **ceiling**: 20 992 distinct hanzi is
/// more than any hour of reading can put on a screen, and a Chinese newspaper corpus
/// runs to about 3 000 distinct characters.
fn every_ideograph() -> impl Iterator<Item = char> {
    '\u{4e00}'..='\u{9fff}'
}

/// The 3× multiplier is a property of the **cell width**, and it decides everything
/// downstream: at an integral device-pixel cell only bucket 0 is ever asked for, so the
/// same session costs a third of the atlas at one setting and three times as much half a
/// point away.
///
/// `grid.rs:651` computes `cell_w = font.cell_width() * scale` and `:684` floors `pad_x`
/// to a whole pixel, so the reachability question is answerable inside this crate. Swept
/// over the setting's whole range rather than sampled, because the cheap sizes are not
/// where anyone would guess.
#[test]
fn how_many_subpixel_buckets_a_real_layout_reaches() {
    let mut cheap = Vec::new();
    let mut steps = 0;
    for i in 0..=20 {
        let pt = 10.0 + f64::from(i) * 0.5;
        let fonts = FontSet::new(pt, SCALE).expect("no usable monospace font");
        let cell_w = fonts.primary().cell_width() * SCALE;
        let buckets = Atlas::reachable_buckets(24.0, cell_w, 200);
        steps += 1;
        if buckets.len() == 1 {
            cheap.push(pt);
        }
        println!(
            "{pt:>5} pt @ {SCALE}x · cell_w {cell_w:>8.4} px · buckets reached {:?} ({}){}",
            buckets,
            buckets.len(),
            if pt == GRID_PT {
                "  <- shipped default"
            } else {
                ""
            }
        );
    }
    println!(
        "{} of {steps} settable sizes reach one bucket: {cheap:?}",
        cheap.len()
    );
    assert!(
        Atlas::reachable_buckets(
            24.0,
            FontSet::new(GRID_PT, SCALE).unwrap().primary().cell_width() * SCALE,
            200
        )
        .len()
            == 3,
        "the shipped default no longer reaches three buckets — every atlas-pressure figure \
         in this crate's measurements was taken against the three-bucket case"
    );
}

/// The four sizes that bound the answer: the setting's floor (cheapest — smallest glyphs
/// *and* on the one-bucket side of the cliff), the shipped default, the half-point
/// neighbour that drops to one bucket, and the largest three-bucket size, which is the
/// worst case the setting can be put into.
const SIZES: [f64; 4] = [10.0, GRID_PT, 15.0, 19.5];

const ALL_STYLES: [Style; 4] = [
    Style::Regular,
    Style::Bold,
    Style::Italic,
    Style::BoldItalic,
];

/// The buckets a layout at this size on a Retina backing actually asks for
/// (`grid.rs:651`, `:684`), rather than the three the key has room for.
fn reachable_at(pt: f64) -> Vec<u8> {
    let fonts = FontSet::new(pt, SCALE).expect("no usable monospace font");
    Atlas::reachable_buckets(24.0, fonts.primary().cell_width() * SCALE, 200)
}

/// The positive control **and** the capacity number.
///
/// It must be taken at the production 4096²: shelf waste does not scale, so the 64² fill
/// in `a_full_atlas_recovers_after_a_reset` proves the counter moves and licenses no
/// capacity figure. The population is every rasterisable plane-0 character in four
/// styles and three buckets — an order of magnitude past any session — so "not full"
/// here would be an instrument failure, not a finding.
///
/// Swept on 2026-08-17, R8 4096², release: **29 905** pictures at the 14 pt default,
/// 38 830 at 11.5 pt, 34 053 at 13 pt, 26 620 at 15 pt, 19 503 at 18 pt — each at 77–79%
/// packed area, so the shelf packer wastes 21–23% and capacity scales with bitmap area as
/// expected. Only the default is kept here: the others cost 10 s of gate time to re-derive
/// a number that moves only when the packer does.
#[test]
fn how_many_pictures_the_sheet_holds() {
    let mut a = grid_atlas();
    let population = ('\u{0}'..='\u{d7ff}').chain('\u{f900}'..='\u{ffff}');
    let r = feed(&mut a, population, &ALL_STYLES, &ALL_BUCKETS);
    let held = r
        .entries_at_first_failure
        .expect("the flood did not fill a 4096² atlas — the instrument is blind (METHOD §6)");
    println!(
        "{GRID_PT} pt @ {SCALE}x · sheet holds {held:>6} pictures · {:.1}% packed area at \
         the fill · shelf waste {:.1}%",
        r.occupancy * 100.0,
        100.0 - r.occupancy * 100.0
    );
    assert!(
        held > 24_000,
        "the sheet went from 29 905 pictures to {held} — the packer lost a fifth of its \
         capacity"
    );
}

/// The one number the paging decision turns on: **how many distinct ideographs a session
/// can put on screen before the sheet is full**, on top of a full Latin working day.
///
/// Compare it against what a session can plausibly show. A Chinese newspaper corpus runs
/// to ~3 000 distinct characters; the Jōyō kanji are 2 136; 20 992 is the whole block and
/// nothing displays it.
#[test]
fn how_many_distinct_ideographs_fit_on_top_of_a_latin_day() {
    for &pt in &SIZES {
        let buckets = reachable_at(pt);
        let mut a = Atlas::new(FontSet::new(pt, SCALE).expect("no usable monospace font"));
        feed(&mut a, ascii(), &ALL_STYLES, &buckets);
        feed(&mut a, european(), &ALL_STYLES, &buckets);
        feed(&mut a, tui_frames(), &[Style::Regular], &[0]);
        let latin = a.entries().len() - 1;

        let mut hanzi = 0usize;
        for c in every_ideograph() {
            for &bucket in &buckets {
                a.index_for(c, Style::Regular, bucket);
            }
            a.take_uploads();
            if a.is_full() {
                break;
            }
            hanzi += 1;
        }
        let held = a.entries().len() - 1;
        println!(
            "{pt:>5} pt · {} bucket(s) · Latin day {latin:>5} pictures · then {hanzi:>6} \
             distinct ideographs before the first blank · {held:>6} pictures · {:.1}% packed",
            buckets.len(),
            a.occupancy() * 100.0,
        );
        // A newspaper corpus is ~3 000 distinct characters and the Jōyō kanji are 2 136,
        // so a size that cannot hold 2 000 on top of a Latin day would be blanking
        // characters in ordinary reading rather than under a flood.
        assert!(
            hanzi >= 2_000,
            "at {pt} pt only {hanzi} distinct ideographs fit on top of a Latin working day; \
             the tightest size measured 2 199 at 19.5 pt on 2026-08-17, so this is a real \
             loss of capacity rather than a floor set too high"
        );
    }
}

/// What the recovery path has to re-rasterise, which is the number that decides whether
/// the existing whole-atlas repack (`mt-gpu/src/renderer.rs:5086-5099`) is adequate or
/// thrashes: a reset voids everything, and the next frames repack **what is on screen**,
/// not what the session has ever shown.
/// A repack thrashes if one screen's own working set does not fit, so the screen is
/// sized from the largest display this app runs on — a 5 K 27" at 5120 × 2880 device
/// pixels, full screen — and **every cell is a different ideograph**, which no page of
/// real text is: a 7 000-character page of Chinese carries perhaps 2 000 distinct.
#[test]
fn what_one_screenful_costs_after_a_reset() {
    for &pt in &SIZES {
        let buckets = reachable_at(pt);
        let fonts = FontSet::new(pt, SCALE).expect("no usable monospace font");
        let (cell_w, cell_h) = (
            fonts.primary().cell_width() * SCALE,
            fonts.primary().cell_height() * SCALE,
        );
        let cols = (5120.0 / cell_w).floor() as usize;
        let rows = (2880.0 / cell_h).floor() as usize;
        // An ideograph is double-width, so a full screen of them is half the columns.
        let cells = cols / 2 * rows;

        // 100% is the impossible bound; a page of running Chinese text is nearer 30%
        // distinct, and that is the working set a repack actually has to hold.
        for pct in [100usize, 30] {
            let distinct = cells * pct / 100;
            let mut a = Atlas::new(FontSet::new(pt, SCALE).expect("no usable monospace font"));
            a.warm_buckets(' '..='~', &buckets);
            feed(
                &mut a,
                every_ideograph().take(distinct),
                &[Style::Regular],
                &buckets,
            );
            println!(
                "{pt:>5} pt · 5K full screen {cols:>3}×{rows:<2} · {pct:>3}% distinct = \
                 {distinct:>5} ideographs + warmed ASCII = {:>6} pictures · {:>5.1}% packed \
                 · misses {}",
                a.entries().len() - 1,
                a.occupancy() * 100.0,
                a.pack_failures(),
            );
            if pct == 30 {
                assert_eq!(
                    a.pack_failures(),
                    0,
                    "at {pt} pt a realistic screenful alone fills the sheet — a repack \
                     cannot recover it and the atlas would thrash"
                );
            }
        }
    }
}
