use super::*;

const PT: f64 = 14.0;
const SCALE: f64 = 2.0;

/// A spread of what a real session actually shows: status ticks, reactions, the
/// handful a prompt theme paints. Tens of distinct emoji, which is the demand the
/// page is sized to.
/// **Single codepoints only, all emoji-presentation by default.** A text-presentation
/// character promoted by VS16 — `⚠️` is `U+26A0 U+FE0F` — is two `char`s and takes the
/// cluster path, so putting one here would count its base as a coverage picture and
/// make this sweep measure two things at once. `an_emoji_presentation_selector_…`
/// covers that spelling.
const EMOJI: &str = "🔥✅❌🎉🚀💡🐛📦🔒🌟👍👎🧠🎯🔧📝🟢🔴🟡🔵🟩🥇🍎🌈🦀\
                     😀😅😂🤔😎😴🙏👀💻📈📉🔍🧪🧵🪝🧩🎨📁";

fn grid_atlas() -> Atlas {
    Atlas::new(FontSet::new(PT, SCALE).expect("no usable monospace font"))
}

/// What one colour page holds, what it costs, and what each of the row's three levers
/// is worth in bytes.
#[test]
fn what_the_colour_store_costs_and_what_each_lever_saves() {
    let mut a = grid_atlas();
    if a.fonts_mut()
        .resolve('🔥', Style::Regular)
        .map(|r| r.font)
        .is_none_or(|f| !a.fonts().font(f).is_colour())
    {
        eprintln!("no colour emoji face on this machine; skipping");
        return;
    }

    // Every bucket asked for, exactly as the grid asks: the collapse is the store's.
    for c in EMOJI.chars() {
        for bucket in 0..SUBPIXEL_BUCKETS {
            a.index_for(c, Style::Regular, bucket);
        }
    }
    let uploads = a.take_colour_uploads();
    let distinct = uploads.len();
    assert!(distinct > 0, "no emoji rasterized");

    let px: usize = uploads
        .iter()
        .map(|u| (u.width as usize) * (u.height as usize))
        .sum();
    let (w_min, w_max) = (
        uploads.iter().map(|u| u.width).min().unwrap(),
        uploads.iter().map(|u| u.width).max().unwrap(),
    );
    let (h_min, h_max) = (
        uploads.iter().map(|u| u.height).min().unwrap(),
        uploads.iter().map(|u| u.height).max().unwrap(),
    );
    let mean_px = px / distinct;

    let page = a.colour_page_bytes();
    let page_px = (COLOUR_PAGE_SIZE as usize).pow(2);
    println!(
        "{PT} pt @ {SCALE}x · {distinct} distinct emoji · picture {w_min}..{w_max} × \
         {h_min}..{h_max} px · mean {mean_px} px = {} B each",
        mean_px * 4
    );
    println!(
        "  colour page {COLOUR_PAGE_SIZE}² RGBA = {} B ({:.2} MB) · {:.1}% packed · \
         {distinct} of ~{} pictures held",
        page,
        page as f64 / (1024.0 * 1024.0),
        (px as f64 / page_px as f64) * 100.0,
        page_px / mean_px,
    );

    // Lever 1 — lazy allocation. The whole page against a session that shows none.
    let quiet = grid_atlas();
    println!(
        "  lever 1 lazy allocation: a session with no emoji pays {} B; this one pays {page} B",
        quiet.colour_page_bytes()
    );
    assert_eq!(quiet.colour_page_bytes(), 0);

    // Lever 2 — one bucket, not three. Measured as the pictures avoided.
    println!(
        "  lever 2 one bucket: {} pictures stored for {} bucket-requests · \
         3 buckets would cost {} B of picture data against {} B",
        a.colour_pictures(),
        distinct * SUBPIXEL_BUCKETS as usize,
        px * 4 * SUBPIXEL_BUCKETS as usize,
        px * 4,
    );
    assert_eq!(a.colour_pictures() as usize, distinct);

    // Lever 3 — a page sized to emoji demand. The text sheet's dimensions in RGBA.
    let mirrored = (ATLAS_SIZE as usize).pow(2) * 4;
    println!(
        "  lever 3 page sized to demand: {COLOUR_PAGE_SIZE}² = {} B against \
         {ATLAS_SIZE}² RGBA = {} B ({:.0} MB), a {}× saving",
        page,
        mirrored,
        mirrored as f64 / (1024.0 * 1024.0),
        mirrored / page,
    );

    // The page has to hold a real session's demand with room over, or lever 3 has
    // been taken too far and emoji start drawing blank.
    assert_eq!(
        a.colour_pack_failures(),
        0,
        "{distinct} distinct emoji already fill a {COLOUR_PAGE_SIZE}² page"
    );
    assert!(
        px * 3 < page_px,
        "a real session's emoji already use a third of the page — size it up"
    );
}

/// The control the acceptance property rests on: the coverage atlas's numbers with a
/// colour page open beside it are the numbers it has without one.
#[test]
fn the_coverage_atlas_does_not_move_when_a_colour_page_opens() {
    let latin: Vec<char> = (' '..='~').collect();

    let mut without = grid_atlas();
    without.warm_buckets(latin.iter().copied(), &[0, 1, 2]);

    let mut with = grid_atlas();
    with.warm_buckets(latin.iter().copied(), &[0, 1, 2]);
    for c in EMOJI.chars() {
        with.index_for(c, Style::Regular, 0);
    }

    let coverage_pictures = |a: &Atlas| a.entries().len() - 1 - a.colour_pictures() as usize;
    println!(
        "coverage atlas · no emoji: {} pictures, {:.1}% packed · with {} emoji: {} \
         pictures, {:.1}% packed",
        coverage_pictures(&without),
        without.occupancy() * 100.0,
        with.colour_pictures(),
        coverage_pictures(&with),
        with.occupancy() * 100.0,
    );
    assert_eq!(
        coverage_pictures(&without),
        coverage_pictures(&with),
        "an emoji added a picture to the coverage sheet"
    );
    assert!(
        (without.occupancy() - with.occupancy()).abs() < f32::EPSILON,
        "the coverage sheet's packed area moved: {} vs {}",
        without.occupancy(),
        with.occupancy()
    );
    assert_eq!(without.colour_page_bytes(), 0);
    assert_eq!(
        with.colour_page_bytes(),
        (COLOUR_PAGE_SIZE as usize).pow(2) * 4
    );
}
