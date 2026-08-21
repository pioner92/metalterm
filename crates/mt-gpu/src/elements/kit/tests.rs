/// `design_alpha` has one job: reproduce what the mock shows. Pinned against the
/// numbers measured off the palette spec's own reference — Metalterm's accent at
/// the spec's `.15` is `(48, 36, 29)` there, and `(109, 75, 46)` if the figure is
/// used as a blend factor instead.
#[test]
fn a_design_alpha_reproduces_the_mock_rather_than_the_number() {
    let theme = mt_core::THEMES
        .iter()
        .find(|t| t.key == "metalterm")
        .copied()
        .expect("the product's own palette");
    let alpha = super::design_alpha(theme.accent, theme.bg, 0.15);
    assert!(
        (0.025..0.045).contains(&alpha),
        "expected roughly a third of the design figure, got {alpha}"
    );

    // And the composite it produces lands on the mock, within a byte or two.
    let lin = |c: f64| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let srgb = |c: f64| {
        if c <= 0.003_130_8 {
            c * 12.92
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        }
    };
    for (shift, want) in [(24u32, 48.0), (16, 36.0), (8, 29.0)] {
        let src = f64::from((theme.accent >> shift) & 0xff) / 255.0;
        let dst = f64::from((theme.bg >> shift) & 0xff) / 255.0;
        let a = f64::from(alpha);
        let got = srgb(a * lin(src) + (1.0 - a) * lin(dst)) * 255.0;
        assert!(
            (got - want).abs() < 6.0,
            "channel {shift}: composited to {got:.0}, the mock shows {want}"
        );
    }
}

/// The conversion is a function of the colour, which is why it is computed rather
/// than tabulated: a constant tuned on one palette is wrong on the next.
#[test]
fn the_conversion_depends_on_the_colour_it_is_given() {
    let by_key = |key: &str| {
        mt_core::THEMES
            .iter()
            .find(|t| t.key == key)
            .copied()
            .expect("a palette")
    };
    let warm = by_key("metalterm");
    let cool = by_key("abyss");
    let a = super::design_alpha(warm.accent, warm.bg, 0.15);
    let b = super::design_alpha(cool.accent, cool.bg, 0.15);
    assert!(
        (a - b).abs() > 0.002,
        "two very different accents converted to the same alpha ({a} and {b})"
    );
}
use super::*;
use mt_atlas::{Atlas, FontSet};
use mt_core::default_theme;

const SCALE: f64 = 2.0;

/// A kit over a real atlas at the default 15 pt grid, backing scale 2.
fn fixture() -> (Atlas, UiFaces, DrawList) {
    let atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
    (atlas, UiFaces::default(), DrawList::default())
}

/// §4's legend, and decision D1: the pitch is derived from the cell, not a constant.
/// At the default 15 pt it must still come out at exactly the 26 pt the artwork was
/// drawn against — `round(15 × 1.62) = 24`, plus 2.
#[test]
fn the_row_pitch_is_derived_and_still_lands_on_26_at_the_design_size() {
    let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
    assert_eq!(m.row_pitch, 26.0 * SCALE);
    assert_eq!(m.pad, 18.0 * SCALE);
    assert_eq!(m.row_radius, 7.0 * SCALE);
    assert_eq!(m.chip_radius, 5.0 * SCALE);
}

/// A 22 pt grid has a 36 pt cell, so a hard-coded 26 would put the text outside its
/// own row. This is the case that forced D1.
#[test]
fn the_row_pitch_grows_with_the_font() {
    let big = Metrics::new(SCALE, 9.0 * SCALE, 36.0 * SCALE);
    assert!(
        big.row_pitch > 36.0 * SCALE,
        "a row must be taller than the cell it holds, got {}",
        big.row_pitch
    );
}

/// The Zoom setting scales interface text by multiplying the pt size `Kit`'s text
/// methods hand to the atlas — proved once here rather than only at each of the
/// ~100 call sites in `palette.rs`/`settings.rs`, since they all go through these
/// four methods.
#[test]
fn zoom_scales_text_width_and_line_height() {
    let (mut atlas, mut faces, mut list) = fixture();
    let theme = default_theme();
    let base = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
    let zoomed = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE).with_zoom(1.5);

    let (base_width, base_line) = {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, base);
        let width = kit.text_width("chrome", 11.5, WEIGHT_REGULAR);
        let (_, line) = kit.text_metrics(11.5, WEIGHT_REGULAR);
        (width, line)
    };
    let (zoomed_width, zoomed_line) = {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, zoomed);
        let width = kit.text_width("chrome", 11.5, WEIGHT_REGULAR);
        let (_, line) = kit.text_metrics(11.5, WEIGHT_REGULAR);
        (width, line)
    };

    assert!(
        (zoomed_width / base_width - 1.5).abs() < 0.02,
        "width should grow 1.5x, got {base_width} -> {zoomed_width}"
    );
    // Line height comes from whole-device-px font metrics (`face.cell_height()`),
    // so a 1.5x request lands within a rounded pixel of 1.5x rather than exactly —
    // 0.05 covers that rounding without hiding a real scaling bug.
    assert!(
        (zoomed_line / base_line - 1.5).abs() < 0.05,
        "line height should grow 1.5x, got {base_line} -> {zoomed_line}"
    );
}

/// §3.1, field by field. This is the geometry every state word in the product
/// inherits, so it is pinned rather than eyeballed.
#[test]
fn a_pill_is_the_geometry_the_spec_states() {
    let (mut atlas, mut faces, mut list) = fixture();
    let theme = default_theme();
    let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
    let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);

    let width = kit.pill("queued", 40.0, 100.0, Role::Dim, 10.0, Align::Leading);

    let label_w = 6.0 * 6.0 * SCALE; // monospace: 6 chars at 10 pt, 6.0 pt advance
    assert_eq!(width, label_w + 18.0 * SCALE, "width = textWidth + 18");

    assert_eq!(list.shapes.len(), 1, "a pill is one shape");
    let p = list.shapes[0];
    let height = (10.0 + 7.0) * SCALE;
    assert_eq!(p.size, [width as f32, height as f32]);
    assert_eq!(p.radius, (height / 2.0) as f32, "radius = height / 2");
    assert_eq!(
        p.origin,
        [40.0_f32, (100.0 - height / 2.0) as f32],
        "y is the pill's centre, not its top"
    );
    assert_eq!(p.fill, Role::Dim.at(&theme, 0.13));
    assert_eq!(p.stroke_col, Role::Dim.at(&theme, 0.30));
    assert_eq!(p.stroke_w, (0.75 * SCALE) as f32);
    assert_eq!(p.grad_to, 0, "a pill is flat");
    assert_eq!(list.glyphs.len(), 6, "one instance per inked glyph");
}

/// `.trailing` lays the pill out to the *left* of `x`, so a caller can right-align a
/// run without measuring it twice.
#[test]
fn a_trailing_pill_ends_at_the_x_it_was_given() {
    let (mut atlas, mut faces, mut list) = fixture();
    let theme = default_theme();
    let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
    let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);

    let width = kit.pill("ok", 300.0, 50.0, Role::Ok, 10.0, Align::Trailing);
    assert_eq!(list.shapes[0].origin[0], (300.0 - width) as f32);
}

/// §3.4. Keys are always chips — never inverted text, never a bare glyph.
#[test]
fn a_keycap_is_the_geometry_the_spec_states() {
    let (mut atlas, mut faces, mut list) = fixture();
    let theme = default_theme();
    let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
    let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);

    let advance = kit.kbd("esc", 20.0, 60.0);

    let label_w = 3.0 * 9.5 * 0.6 * SCALE; // 9.5 pt, 0.6 em advance
    let width = label_w + 14.0 * SCALE;
    assert!(
        (advance - (width + 7.0 * SCALE)).abs() < 1e-6,
        "advance = width + 7"
    );

    let c = list.shapes[0];
    assert_eq!(c.size[1], (17.0 * SCALE) as f32, "keycap height is 17");
    assert_eq!(c.radius, (5.0 * SCALE) as f32, "chip radius is 5");
    assert_eq!(c.fill, Role::Fg.at(&theme, 0.07));
    assert_eq!(c.stroke_col, Role::Fg.at(&theme, 0.18));
}

/// An inline object sits at whatever row the buffer put it on, so a caption is
/// placed from the element's own bottom edge — not from the viewport's.
///
/// This was latent until an element was drawn at a non-zero `y`: every card so far
/// started at the origin, and the caption landed correctly by coincidence.
#[test]
fn a_caption_follows_its_element_down_the_buffer() {
    let (mut atlas, mut faces, mut list) = fixture();
    let theme = default_theme();
    let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
    let offset = 300.0;
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        kit.caption(
            "x",
            Rect {
                x: 40.0,
                y: offset,
                w: 600.0,
                h: 200.0,
            },
        );
    }
    let glyph = list.glyphs[0];
    assert_eq!(
        glyph.origin[1],
        (offset + 200.0 - 16.0 * SCALE) as f32,
        "the caption ignored the element's origin"
    );
    assert_eq!(
        glyph.origin[0],
        (40.0 + m.pad) as f32,
        "the caption ignored the element's left edge"
    );
}

/// §8: "a completion row, a table row and a picker row must be pixel-identical in
/// shape". One implementation is how that is guaranteed rather than reviewed.
#[test]
fn every_caller_of_row_gets_identical_geometry() {
    let (mut atlas, mut faces, mut list) = fixture();
    let theme = default_theme();
    let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
    let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);

    kit.row(100.0, m.row_pitch, 600.0, false);
    kit.row(100.0, m.row_pitch, 600.0, false);
    assert_eq!(list.shapes[0], list.shapes[1]);

    // Active differs only in colour and stroke — never in shape.
    let mut list2 = DrawList::default();
    let mut kit2 = Kit::new(&mut atlas, &mut faces, &mut list2, &theme, m);
    kit2.row(100.0, m.row_pitch, 600.0, true);
    let (passive, active) = (list.shapes[0], list2.shapes[0]);
    assert_eq!(passive.origin, active.origin);
    assert_eq!(passive.size, active.size);
    assert_eq!(passive.radius, active.radius);
    assert_eq!(passive.fill, Role::Fg.at(&theme, 0.06));
    assert_eq!(active.fill, Role::Accent.at(&theme, 0.12));
    assert_eq!(active.stroke_col, Role::Accent.at(&theme, 0.30));
    assert_eq!(passive.stroke_w, 0.0, "a passive row has no stroke");
}

/// §3.3: rows and bars are inset to `P - 8` and run to `width - P + 8`.
#[test]
fn a_row_is_inset_to_the_element_gutter() {
    let (mut atlas, mut faces, mut list) = fixture();
    let theme = default_theme();
    let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
    let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);

    let element_width = 600.0;
    kit.row(100.0, m.row_pitch, element_width, false);
    let r = list.shapes[0];
    assert_eq!(r.origin[0], (18.0 - 8.0) as f32 * SCALE as f32);
    assert_eq!(
        r.size[0],
        (element_width - 2.0 * m.pad + 16.0 * SCALE) as f32
    );
    assert_eq!(r.radius, m.row_radius as f32);
}

/// §3.2. The fill is a vertex attribute — the bar advances by changing one float,
/// never by re-rasterising text.
#[test]
fn a_track_clamps_its_fill_and_never_disappears() {
    let (mut atlas, mut faces, mut list) = fixture();
    let theme = default_theme();
    let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
    let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);

    let h = 8.0 * SCALE;
    kit.track(20.0, 40.0, 400.0, h, 0.0, Role::Accent, TrackStyle::Plain);
    let (groove, fill) = (list.shapes[0], list.shapes[1]);
    assert_eq!(groove.fill, Role::Fg.at(&theme, 0.08));
    assert_eq!(groove.radius, (h / 2.0) as f32);
    assert_eq!(
        fill.size[0], h as f32,
        "at 0 the fill is still one cap wide, so the bar never vanishes"
    );

    list.clear();
    let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
    kit.track(20.0, 40.0, 400.0, h, 1.5, Role::Accent, TrackStyle::Plain);
    assert_eq!(list.shapes[1].size[0], 400.0, "progress clamps at 1");
}

/// The kit must not allocate on a rebuild: an element redrawing every frame that
/// grew its buffers would contradict the whole architecture.
#[test]
fn clearing_a_draw_list_keeps_its_capacity() {
    let (mut atlas, mut faces, mut list) = fixture();
    let theme = default_theme();
    let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        kit.pill("running", 10.0, 20.0, Role::Accent, 10.0, Align::Leading);
    }
    let (shapes, glyphs) = (list.shapes.capacity(), list.glyphs.capacity());
    assert!(shapes > 0 && glyphs > 0);

    list.clear();
    assert!(list.shapes.is_empty() && list.glyphs.is_empty());
    assert_eq!(list.shapes.capacity(), shapes, "clear must keep capacity");
    assert_eq!(list.glyphs.capacity(), glyphs);
}

/// §3.5. The caption starts at 9.5 and shrinks in 0.5 steps until it fits.
/// "Auto-shrink is required — captions must never clip."
#[test]
fn a_caption_that_fits_stays_at_full_size() {
    let (mut atlas, mut faces, mut list) = fixture();
    let theme = default_theme();
    let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
    let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);

    let size = kit.caption(
        "short",
        Rect {
            x: 0.0,
            y: 0.0,
            w: 600.0,
            h: 200.0,
        },
    );
    assert_eq!(size, 9.5);
}

/// A caption that lands **mid-range**. The floor case below can pass even with the
/// step arithmetic broken, so the working case is asserted separately: this one has
/// to come back strictly between the floor and the start size *and* actually fit.
#[test]
fn a_caption_too_wide_shrinks_to_a_size_that_fits() {
    let (mut atlas, mut faces, mut list) = fixture();
    let theme = default_theme();
    let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
    let text = "matched cells get a quad";

    // 24 chars at 9.5 pt is 136.8 pt = 273.6 px; 192 px of room wants ~6.7 pt,
    // which steps down to 6.5 — so give it more room and aim near 8.
    let element_width = 300.0;
    let size = {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        kit.caption(
            text,
            Rect {
                x: 0.0,
                y: 0.0,
                w: element_width,
                h: 200.0,
            },
        )
    };

    assert!(
        size > 6.5 && size < 9.5,
        "this caption should land mid-range, got {size}"
    );
    assert_eq!((size * 2.0).fract(), 0.0, "sizes step by 0.5, got {size}");

    let available = element_width - 2.0 * m.pad;
    let set = faces.get_or_open(&mut atlas, size, WEIGHT_REGULAR);
    let drawn = atlas.face_set(set).primary().text_width(text) * SCALE;
    assert!(drawn <= available, "still clipping: {drawn} in {available}");
    // And the next step up must *not* fit, or the shrink went further than needed.
    let bigger = faces.get_or_open(&mut atlas, size + 0.5, WEIGHT_REGULAR);
    let wider = atlas.face_set(bigger).primary().text_width(text) * SCALE;
    assert!(wider > available, "it shrank one step too far");
}

/// Past the floor a caption cannot shrink further — 6.5 is the smallest legible
/// step §3.5 allows, and clipping is preferable to unreadable.
#[test]
fn a_caption_stops_shrinking_at_the_floor() {
    let (mut atlas, mut faces, mut list) = fixture();
    let theme = default_theme();
    let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
    let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);

    let size = kit.caption(
        "matched cells get a quad — the string is never re-rasterised, ever",
        Rect {
            x: 0.0,
            y: 0.0,
            w: 340.0,
            h: 200.0,
        },
    );
    assert_eq!(size, 6.5);
}

#[test]
fn a_caption_sits_on_the_baseline_the_spec_gives_it() {
    let (mut atlas, mut faces, mut list) = fixture();
    let theme = default_theme();
    let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
    let element_height = 200.0;
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        kit.caption(
            "x",
            Rect {
                x: 0.0,
                y: 0.0,
                w: 600.0,
                h: element_height,
            },
        );
    }
    assert_eq!(list.shapes.len(), 0, "a caption is text, not geometry");
    assert_eq!(
        list.glyphs[0].origin[1],
        (element_height - 16.0 * SCALE) as f32
    );
    assert_eq!(list.glyphs[0].color, Role::Dim.at(&theme, 0.5));
}

/// §8: "Match highlights merge consecutive cells into one run; a two-character
/// match shows one rect, not two." This is the criterion, as a test.
#[test]
fn consecutive_matches_merge_into_one_rect() {
    let (mut atlas, mut faces, mut list) = fixture();
    let theme = default_theme();
    let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
    let cell_w = 18.0;
    let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);

    // "re[nd]e[r]er": cells 2,3 are consecutive, cell 5 is separate.
    kit.match_runs(
        &[2, 3, 5],
        0.0,
        cell_w,
        40.0,
        48.0,
        Role::Accent,
        MatchMode::Fill,
        false,
    );

    assert_eq!(list.shapes.len(), 2, "two runs, not three chips");
    assert_eq!(list.shapes[0].origin[0], (2.0 * cell_w) as f32);
    assert_eq!(
        list.shapes[0].size[0],
        (2.0 * cell_w) as f32,
        "a two-cell run spans exactly two advances, with no padding"
    );
    assert_eq!(list.shapes[1].origin[0], (5.0 * cell_w) as f32);
    assert_eq!(list.shapes[1].size[0], cell_w as f32);
}

/// §3.6's geometry, so separated matches keep identical optical spacing.
#[test]
fn a_match_run_insets_by_a_hairline_and_rounds_slightly() {
    let (mut atlas, mut faces, mut list) = fixture();
    let theme = default_theme();
    let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
    let h = 48.0;
    let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);

    kit.match_runs(
        &[0],
        0.0,
        18.0,
        40.0,
        h,
        Role::Accent,
        MatchMode::Fill,
        false,
    );
    let r = list.shapes[0];
    let inset = (h * 0.07_f64).max(0.5);

    assert_eq!(r.origin[1], (40.0 + inset) as f32);
    assert_eq!(r.size[1], (h - 2.0 * inset) as f32);
    assert_eq!(r.radius, (h * 0.15_f64).min(2.5) as f32);
    assert_eq!(r.fill, Role::Accent.at(&theme, 0.095));
}

#[test]
fn a_strong_match_is_the_same_shape_at_a_heavier_alpha() {
    let (mut atlas, mut faces, mut list) = fixture();
    let theme = default_theme();
    let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        kit.match_runs(
            &[0],
            0.0,
            18.0,
            40.0,
            48.0,
            Role::Accent,
            MatchMode::Fill,
            false,
        );
        kit.match_runs(
            &[0],
            0.0,
            18.0,
            40.0,
            48.0,
            Role::Accent,
            MatchMode::Fill,
            true,
        );
    }
    let (plain, strong) = (list.shapes[0], list.shapes[1]);
    assert_eq!(plain.origin, strong.origin);
    assert_eq!(plain.size, strong.size);
    assert_eq!(plain.radius, strong.radius);
    assert_eq!(strong.fill, Role::Accent.at(&theme, 0.095 * 2.3));
}

/// Underline mode draws no fill at all — it is the accessibility variant, not a
/// lighter version of the same wash.
#[test]
fn underline_mode_draws_a_bar_and_no_fill() {
    let (mut atlas, mut faces, mut list) = fixture();
    let theme = default_theme();
    let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
    let h = 48.0;
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        kit.match_runs(
            &[0],
            0.0,
            18.0,
            40.0,
            h,
            Role::Accent,
            MatchMode::Underline,
            false,
        );
    }
    assert_eq!(list.shapes.len(), 1, "the bar only");
    let bar = list.shapes[0];
    let t = (h * 0.075_f64).max(1.0);
    assert_eq!(bar.size[1], t as f32);
    assert_eq!(bar.radius, (t / 2.0) as f32);
    assert_eq!(bar.fill, Role::Accent.at(&theme, 0.34));
}

/// Tick mode is the fill *and* the bar — two shapes for one run.
#[test]
fn tick_mode_is_the_fill_plus_the_bar() {
    let (mut atlas, mut faces, mut list) = fixture();
    let theme = default_theme();
    let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        kit.match_runs(
            &[0],
            0.0,
            18.0,
            40.0,
            48.0,
            Role::Accent,
            MatchMode::Tick,
            false,
        );
    }
    assert_eq!(list.shapes.len(), 2);
}

/// Opening the same UI face twice must reuse it — a `FontSet` is ~23 ms.
#[test]
fn a_ui_face_is_opened_once_per_size_and_weight() {
    let (mut atlas, mut faces, _list) = fixture();
    let a = faces.get_or_open(&mut atlas, 10.0, WEIGHT_SEMIBOLD);
    let b = faces.get_or_open(&mut atlas, 10.0, WEIGHT_SEMIBOLD);
    let c = faces.get_or_open(&mut atlas, 9.5, WEIGHT_SEMIBOLD);
    assert_eq!(a, b, "same size and weight is the same face set");
    assert_ne!(a, c, "a different size is a different face set");
}

/// §2: every element draws from seven roles and **no element may introduce a
/// colour**. `bg` is deliberately not among them — it is what the grid is cleared
/// to, not something an element paints with.
#[test]
fn the_seven_roles_are_the_theme_and_nothing_else() {
    let t = &default_theme();
    for (role, want) in [
        (Role::Fg, t.fg),
        (Role::Dim, t.dim),
        (Role::Accent, t.accent),
        (Role::Ok, t.ok),
        (Role::Warn, t.warn),
        (Role::Err, t.err),
        (Role::Link, t.link),
    ] {
        assert_eq!(
            role.color(t),
            want,
            "{role:?} must be the theme's own colour"
        );
    }
}

/// A palette diff has to change all 32 elements at once (§8), which only holds if
/// alpha is applied at the call site and never baked into a role.
#[test]
fn an_alpha_keeps_the_role_colour_and_replaces_only_the_alpha() {
    let t = &default_theme();
    let full = Role::Accent.color(t);
    let washed = Role::Accent.at(t, 0.13);

    assert_eq!(washed >> 8, full >> 8, "the rgb must survive untouched");
    // 0.13 * 255 = 33.15
    assert_eq!(washed & 0xff, 33, "alpha is rounded, not truncated");
}

#[test]
fn alpha_saturates_at_both_ends() {
    let t = &default_theme();
    assert_eq!(Role::Fg.at(t, 0.0) & 0xff, 0);
    assert_eq!(Role::Fg.at(t, 1.0) & 0xff, 255);
    assert_eq!(
        Role::Fg.at(t, 2.0) & 0xff,
        255,
        "an over-range alpha must clamp"
    );
}
