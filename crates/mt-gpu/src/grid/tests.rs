#![cfg(test)]

/// Two constants in two crates that must move together: a cell keeps `MAX_MARKS`
/// combining marks, and the atlas keys a cluster of `MAX_CLUSTER_PARTS` = base plus
/// those marks. They cannot be one constant — `mt-atlas` rasterises glyphs and knows
/// nothing of the terminal model, and importing `mt-core` there would invert the
/// layering — so the pairing is asserted here, in the crate that passes one to the
/// other (`cell.marks` into `index_for_cluster`, above).
///
/// Left unpaired the failure is silent and one-directional: with the atlas smaller, a
/// mark is stored in the cell, survives reflow and history, is copied by a selection,
/// and is never drawn. The buffer would hold text the screen does not show.
#[test]
fn the_two_mark_caps_stay_paired() {
    assert_eq!(
        mt_atlas::atlas::MAX_CLUSTER_PARTS,
        mt_core::screen::MAX_MARKS + 1,
        "the atlas keys base + marks; raising one cap without the other either drops a \
         stored mark at the glyph or reserves a part nothing can fill"
    );
}

use super::*;
use mt_atlas::FontSet;
use mt_core::StaticGrid;

fn source(lines: &[&str], cols: u16, rows: u16, fg: u32) -> StaticGrid {
    let owned: Vec<String> = lines.iter().map(|s| (*s).to_string()).collect();
    StaticGrid::new(&owned, cols, rows, fg)
}

/// `boxdraw` stores the three shades pre-compensated for the correction this uniform
/// applies, so the two constants have to stay inverses. They live in different crates
/// — the atlas cannot see the uniform — and this is the only place that can see both.
/// Drift would leave `░` at the wrong density with nothing failing in either crate.
#[test]
fn shades_are_stored_for_the_shader_correction() {
    let inverse = (1.0 / mt_atlas::boxdraw::COVERAGE_GAMMA) as f32;
    assert!(
        (GAMMA_BOOST - inverse).abs() < f32::EPSILON,
        "GAMMA_BOOST {GAMMA_BOOST} is no longer the inverse of \
         boxdraw::COVERAGE_GAMMA {}",
        mt_atlas::boxdraw::COVERAGE_GAMMA
    );
}

fn atlas() -> Atlas {
    Atlas::new(FontSet::new(15.0, 2.0).expect("no usable monospace font"))
}

/// The refactor's whole contract: `session` at `Chrome::SESSION` is what `new` was.
#[test]
fn the_session_chrome_is_the_geometry_new_used_to_build() {
    let a = atlas();
    let old = GridLayout::new(&a, 1600.0, 1000.0);
    let new = GridLayout::session(&a, 1600.0, 1000.0, Chrome::SESSION, 1.0);
    assert_eq!((new.cols, new.rows), (old.cols, old.rows));
    assert_eq!(new.pad_x, old.pad_x);
    assert_eq!(new.pad_y, old.pad_y);
    assert_eq!(
        new.chrome,
        Chrome::SESSION,
        "the layout must carry its own mode"
    );
    assert_eq!(
        GridLayout::bare(&a, 400.0, 400.0).chrome,
        Chrome::PLAIN,
        "offscreen targets keep today's padding"
    );
}

#[test]
fn a_lower_split_gives_the_header_band_back_to_its_grid() {
    let a = atlas();
    let visible = GridLayout::session_with_header(&a, 1600.0, 1000.0, Chrome::SESSION, 1.0, true);
    let hidden = GridLayout::session_with_header(&a, 1600.0, 1000.0, Chrome::SESSION, 1.0, false);
    assert!(visible.chrome_top > 0.0);
    assert_eq!(hidden.chrome_top, 0.0);
    assert_eq!(hidden.chrome_bottom, visible.chrome_bottom);
    assert_eq!(hidden.cols, visible.cols, "only the vertical axis changes");
    assert!(
        hidden.rows > visible.rows,
        "the removed header must become usable terminal rows"
    );
}

#[test]
fn appkit_top_inset_is_a_floor_for_the_alternate_screen_header() {
    let a = atlas();
    let alt = Chrome {
        dock: false,
        alt: true,
    };
    let system_top_inset_pt = 68.0;
    let l = GridLayout::session_with_header_inset(
        &a,
        1600.0,
        1000.0,
        alt,
        1.0,
        true,
        system_top_inset_pt,
    );
    assert_eq!(
        l.chrome_top,
        system_top_inset_pt * l.scale,
        "the native tab strip must extend the fixed app header"
    );
    assert_eq!(
        l.row_y(0),
        l.chrome_top.round(),
        "alternate row zero must begin below the native tab strip"
    );

    for inset in [1.0, f64::NAN, f64::INFINITY, -20.0] {
        let own = GridLayout::session_with_header_inset(&a, 1600.0, 1000.0, alt, 1.0, true, inset);
        assert_eq!(
            own.chrome_top,
            CHROME_TOP_POINTS * own.ui_scale * own.scale,
            "inset {inset:?} must not shrink or poison the app-owned header"
        );
    }

    let hidden = GridLayout::session_with_header_inset(
        &a,
        1600.0,
        1000.0,
        alt,
        1.0,
        false,
        system_top_inset_pt,
    );
    assert_eq!(
        hidden.chrome_top, 0.0,
        "a lower split must not inherit the window's top inset"
    );
}

/// A full-screen program draws its own frame; every point we inset is a column it
/// cannot use.
#[test]
fn the_alternate_screen_gets_the_padding_back_as_columns() {
    for size in [9.0, 15.0, 32.0] {
        let a = Atlas::new(FontSet::new(size, 2.0).expect("no usable monospace font"));
        let normal = GridLayout::session(&a, 1600.0, 1000.0, Chrome::SESSION, 1.0);
        let alt = GridLayout::session(
            &a,
            1600.0,
            1000.0,
            Chrome {
                dock: false,
                alt: true,
            },
            1.0,
        );
        assert!(
            alt.cols > normal.cols,
            "T={size}: alt screen must be wider, got {} vs {}",
            alt.cols,
            normal.cols
        );
        assert!(
            alt.rows >= normal.rows,
            "T={size}: dropping the bottom pad must never cost a row"
        );
    }
}

/// The alternate screen's canvas starts at the window's edge, and the cell remainder
/// falls beyond its last column.
///
/// Centring it would square the two sides, and did — but the remainder moves with
/// the window's width, so centring made a full-screen program's whole canvas walk
/// sideways for the length of every drag. A dead strip of at most one cell on the
/// right is the smaller fault, and a cell-snapped window frame leaves none of it.
#[test]
fn the_alternate_screens_canvas_starts_at_the_edge() {
    let a = atlas();
    let alt = GridLayout::session(
        &a,
        1601.0,
        1000.0,
        Chrome {
            dock: false,
            alt: true,
        },
        1.0,
    );
    assert_eq!(alt.pad_x, 0.0);
    let right = 1601.0 - f64::from(alt.cols) * alt.cell_w;
    assert!(right < alt.cell_w, "a whole column went unused: {right}");
}

/// The window's own padding is symmetric by design, and only stays symmetric if the
/// cell remainder is split. Anchoring column zero at the designed inset instead put
/// the whole remainder on the right, where it read as a window pushed left.
#[test]
fn the_window_padding_is_the_same_on_both_sides() {
    for size in [9.0, 15.0, 32.0] {
        let a = Atlas::new(FontSet::new(size, 2.0).expect("no usable monospace font"));
        for width in [1280.0, 1600.0, 1601.0, 2480.0, 3024.0] {
            let l = GridLayout::session(&a, width, 1000.0, Chrome::SESSION, 1.0);
            let right = width - l.pad_x - f64::from(l.cols) * l.cell_w;
            // The remainder falls on the right rather than being split, because a
            // split moves with the width and the text shudders through a drag — see
            // `dragging_the_window_never_moves_column_zero`. So the bound here is one
            // cell, and the cell-snapped window frame is what closes it in practice.
            assert!(
                right - l.pad_x <= l.cell_w + 2.0,
                "T={size} w={width}: left {} and right {right} differ by more than a \
                 cell",
                l.pad_x
            );
            assert!(
                l.pad_x >= PAD_X_POINTS * l.ui_scale * l.scale - 1.0,
                "T={size} w={width}: the inset fell below the designed 16 pt"
            );
            assert_eq!(
                l.pad_x,
                l.pad_x.floor(),
                "column zero must start on a pixel"
            );
        }
    }
}

/// A window dragged across a range of widths must not move the text it holds.
///
/// The invariant the symmetric split broke: the remainder it shared between the
/// sides is a function of the width, so every pixel of a drag walked column zero and
/// the whole grid shuddered — 32 moves over 60 px at 11.5 pt, snapping half a cell
/// back on each new column. Nothing about the horizontal origin may depend on the
/// width; only the column *count* may.
#[test]
fn dragging_the_window_never_moves_column_zero() {
    for size in [9.0, 11.5, 15.0, 32.0] {
        let a = Atlas::new(FontSet::new(size, 2.0).expect("no usable monospace font"));
        for ui in [1.0, 1.2] {
            let first = GridLayout::session(&a, 900.0, 1000.0, Chrome::SESSION, ui);
            for w in 900..1400 {
                let l = GridLayout::session(&a, f64::from(w), 1000.0, Chrome::SESSION, ui);
                assert_eq!(
                    l.pad_x, first.pad_x,
                    "T={size} U={ui} w={w}: column zero moved to {} from {}",
                    l.pad_x, first.pad_x
                );
            }
        }
    }
}

/// A full-screen program's canvas starts at the window's edge, and must be just as
/// still under a drag as the session's grid.
#[test]
fn the_alternate_screen_origin_is_also_fixed() {
    let a = Atlas::new(FontSet::new(11.5, 2.0).expect("no usable monospace font"));
    for w in 900..1200 {
        let alt = Chrome {
            dock: false,
            alt: true,
        };
        let l = GridLayout::session(&a, f64::from(w), 1000.0, alt, 1.0);
        assert_eq!(l.pad_x, 0.0, "w={w}: a canvas starts at the window's edge");
    }
}

/// A full-screen program's first row begins at the header's hairline and at no other
/// distance from it — for **every** height, not for the ones whose rows happen to
/// divide the window.
///
/// This is the inverse of the primary screen's anchor, and the dock is why: with the
/// card stood down there is no bottom seam to protect, and the remainder left above
/// row zero was a strip of window colour under the header that a resize could not
/// close (`setContentResizeIncrements` steps by whole cells, so the remainder is
/// invariant). Ghostty's `blankPadding` hands its whole vertical leftover to the
/// bottom for the same reason.
#[test]
fn the_alternate_screen_starts_its_canvas_at_the_header() {
    let a = atlas();
    for height in 990..1010 {
        let alt = GridLayout::session(
            &a,
            1600.0,
            f64::from(height),
            Chrome {
                dock: false,
                alt: true,
            },
            1.0,
        );
        assert_eq!(
            alt.row_y(0),
            alt.chrome_top.round(),
            "h={height}: row zero must begin at the header band, not below it"
        );
        let inset = PAD_BOTTOM_POINTS * alt.ui_scale * alt.scale;
        let below = f64::from(height) - (alt.pad_y + f64::from(alt.rows) * alt.cell_h);
        assert!(
            (inset..inset + alt.cell_h).contains(&below),
            "h={height}: {below} below the last row, outside the designed inset \
             {inset} plus at most a cell"
        );
    }
}

/// The primary screen keeps its own anchor, and the alternate screen's is the only
/// thing this change was allowed to move.
#[test]
fn the_primary_screen_still_anchors_its_lattice_to_the_dock() {
    let a = atlas();
    for height in 990..1010 {
        let l = GridLayout::session(&a, 1600.0, f64::from(height), Chrome::SESSION, 1.0);
        let feed_bottom = (f64::from(height) - l.chrome_bottom).round();
        let last_row_bottom = l.pad_y + f64::from(l.rows) * l.cell_h;
        assert!(
            (last_row_bottom - feed_bottom).abs() < 1.0,
            "h={height}: the last row must still meet the dock: {last_row_bottom} vs \
             {feed_bottom}"
        );
    }
}

/// The bottom inset is reserved exactly when the dock is not drawn — and **where** it
/// then lands is the anchor's business, not this reservation's.
///
/// With the dock there is no reservation at all: the band already carries
/// `CARD_TOP_PAD_POINTS` above its own input row, so a second gap outside it pushes
/// the feed off the card twice. Without the band the reservation comes back, and the
/// two dockless shapes spend it at opposite ends because they anchor at opposite
/// ends: the alternate screen starts at the header, so its inset is the gap between
/// the last row and the window's frame — the one this is for. The primary screen
/// still anchors to the status bar below it, so there the same reservation surfaces
/// above row zero instead. That is today's behaviour for that shape, kept
/// deliberately: nothing about a shell without an edit-line report asks for the
/// feed to leave the bottom.
#[test]
fn the_bottom_inset_is_the_docks_business_and_not_the_screens() {
    let a = atlas();
    let inset = PAD_BOTTOM_POINTS * effective_ui_scale(1.0) * a.font().scale();
    let layout = |chrome| GridLayout::session(&a, 1600.0, 1000.0, chrome, 1.0);

    // Docked: every bit of slack is the division remainder, and it is above row zero.
    let docked = layout(Chrome::SESSION);
    let above = docked.pad_y - docked.chrome_top.round();
    assert!(
        above < docked.cell_h,
        "the docked feed reserves a gap of its own above row zero: {above}"
    );

    // Dockless primary: still anchored to the status bar, so the reservation is what
    // widens the gap above row zero past a bare remainder.
    let bare = layout(Chrome {
        dock: false,
        alt: false,
    });
    let above = bare.pad_y - bare.chrome_top.round();
    assert!(
        (inset..inset + bare.cell_h).contains(&above),
        "dockless primary: {above} above row zero, outside the inset {inset} plus a cell"
    );

    // The alternate screen: the reservation is where it was asked for.
    let alt = layout(Chrome {
        dock: false,
        alt: true,
    });
    let below = alt.viewport[1] - (alt.pad_y + f64::from(alt.rows) * alt.cell_h);
    assert!(
        (inset..inset + alt.cell_h).contains(&below),
        "alt: {below} below the last row, outside the inset {inset} plus a cell"
    );
}

/// The chrome bands are surfaces, not padding, and are out of scope. Compared against
/// a dockless layout, because `Chrome::SESSION` folds the dock's 48 pt into
/// `chrome_bottom` and that band is the dock axis, not this one.
#[test]
fn the_alternate_screen_keeps_titlebar_clear_but_reclaims_the_status_bar() {
    let a = atlas();
    let dockless = GridLayout::session(
        &a,
        1600.0,
        1000.0,
        Chrome {
            dock: false,
            alt: false,
        },
        1.0,
    );
    let alt = GridLayout::session(
        &a,
        1600.0,
        1000.0,
        Chrome {
            dock: false,
            alt: true,
        },
        1.0,
    );
    assert_eq!(
        alt.chrome_top, dockless.chrome_top,
        "the titlebar band is not padding"
    );
    assert_eq!(alt.chrome_bottom, 0.0, "the TUI owns the full bottom edge");
    assert!(
        dockless.chrome_bottom > 0.0,
        "the primary screen retains its status bar"
    );
}

#[test]
fn a_short_buffer_anchors_to_the_card_not_the_titlebar() {
    let layout = GridLayout::new(&atlas(), 1180.0, 756.0);
    let used_rows = 3;
    let shift = layout.feed_anchor_shift(used_rows, true);
    let expected = f32::from(layout.rows - used_rows) * layout.cell_h as f32;
    assert_eq!(
        shift, expected,
        "unused rows below the buffer must become the offset"
    );
    assert!(
        shift > 0.0,
        "a 3-line buffer in a full window has rows to spare"
    );
}

#[test]
fn a_full_buffer_anchors_to_nothing() {
    let layout = GridLayout::new(&atlas(), 1180.0, 756.0);
    assert_eq!(layout.feed_anchor_shift(layout.rows, true), 0.0);
}

#[test]
fn a_buffer_taller_than_the_viewport_never_anchors_negative() {
    let layout = GridLayout::new(&atlas(), 1180.0, 756.0);
    // saturating_sub: more used rows than exist must clamp to zero, not wrap.
    assert_eq!(layout.feed_anchor_shift(layout.rows + 50, true), 0.0);
}

#[test]
fn anchoring_disabled_never_moves_the_feed() {
    let layout = GridLayout::new(&atlas(), 1180.0, 756.0);
    assert_eq!(layout.feed_anchor_shift(1, false), 0.0);
}

#[test]
fn the_status_bar_sits_below_the_input_card_with_no_overlap() {
    let layout = GridLayout::new(&atlas(), 1180.0, 756.0);
    let (card_top, card_height) = layout.card_band();
    let (bar_top, _bar_height) = layout.status_bar_band();
    assert!(
        (card_top + card_height - bar_top).abs() < 1.0,
        "the card's bottom edge ({}) should meet the status bar's top ({})",
        card_top + card_height,
        bar_top
    );
}

/// The dock is sized *for* its glyphs, so the grid's font size setting has to carry
/// the whole band with it. Only the cell height scaled before, which left 24 pt of
/// fixed padding around a 19 pt line at the smallest setting — a dock that is mostly
/// air, and proportionally taller than the design's at every size but one.
#[test]
fn the_card_band_is_one_grid_row_plus_ui_padding() {
    let design = card_band_points(DESIGN_CELL_H_POINTS);
    assert_eq!(design, 44.0, "the base dock is 20 + 12 + 12");
    let half = card_band_points(DESIGN_CELL_H_POINTS / 2.0);
    assert_eq!(
        half, 34.0,
        "only T's row changes; U's 24 pt padding does not"
    );
}

/// The dock's height at every type size the settings offer. The row is the selected
/// face's line box, not a size ratio, while the card keeps its authored 24 pt of vertical
/// padding. Pinned here because a padding change that got the arithmetic right at one
/// size and wrong at the rest would otherwise pass.
#[test]
fn the_dock_keeps_its_padding_around_each_font_line_box() {
    for t in [11.5, 12.0, 13.0, 14.0, 15.0, 17.0] {
        let atlas = Atlas::new(FontSet::new(t, 2.0).expect("no usable monospace font"));
        let row = atlas.font().cell_height();
        assert_eq!(card_band_points(row) - row, 24.0, "the dock at T {t}");
    }
}

#[test]
fn the_card_band_uses_the_blueprints_symmetric_padding() {
    let layout = GridLayout::new(&atlas(), 1180.0, 756.0);
    let cell_h_points = layout.cell_h / layout.scale;
    let expected = cell_h_points + CARD_TOP_PAD_POINTS + CARD_BOTTOM_PAD_POINTS;
    assert_eq!(card_band_points(cell_h_points), expected);
}

#[test]
fn ui_scale_moves_chrome_without_resizing_the_terminal_grid() {
    let atlas = Atlas::new(FontSet::new(11.5, 2.0).expect("no usable monospace font"));
    let base = GridLayout::session(&atlas, 1600.0, 1000.0, Chrome::SESSION, 1.0);
    let large = GridLayout::session(&atlas, 1600.0, 1000.0, Chrome::SESSION, 1.3);
    let close = |actual: f64, expected: f64| {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    };

    assert_eq!(
        base.cell_w, large.cell_w,
        "U must not change the column width"
    );
    assert_eq!(
        base.cell_h, large.cell_h,
        "U must not change the row height"
    );
    assert_eq!(base.cell_w, 11.5 * 0.60 * 2.0);
    assert_eq!(
        base.cell_h,
        atlas.font().cell_height() * atlas.font().scale()
    );
    close(base.ui_scale, 1.2);
    close(large.ui_scale, 1.3 * 1.2);
    // From the constant, not a copy of it: the band's height is a design decision that
    // has moved once already, and a test that restates the number turns the next move
    // into a failure that says nothing about what broke.
    close(base.chrome_top, CHROME_TOP_POINTS * 1.2 * 2.0);
    close(large.chrome_top, CHROME_TOP_POINTS * 1.3 * 1.2 * 2.0);
    // `pad_x` is the designed inset and nothing else — no share of the cell
    // remainder, which is what kept it still through a drag.
    let inset = |l: &GridLayout, pt: f64| {
        let designed = (pt * l.ui_scale * l.scale).floor();
        assert_eq!(
            l.pad_x, designed,
            "pad_x {} is not the designed inset {designed}",
            l.pad_x
        );
    };
    inset(&base, 16.0);
    inset(&large, 16.0);
    assert!(large.pad_x > base.pad_x, "U must move the window inset");
    assert_eq!(base.status_bar_band().1, (28.0 * 1.2 * 2.0_f64).round());
    assert_eq!(
        large.status_bar_band().1,
        (28.0 * 1.3 * 1.2 * 2.0_f64).round()
    );
}

/// §5: an inline object occupies whole grid rows, and the row has to say so. The
/// tag rides in `RowInfo.packed` bits 16..31, which no writer and no shader read has
/// ever used — so `RowInfo` stays 16 bytes and `Uniforms` stays 144.
use mt_core::row_flags as row_flags_core;
use mt_core::row_object;

/// End to end: an object anchored in a real `Term` reaches `RowInfo.packed`,
/// on exactly the rows it reserved and no others.
#[test]
fn an_object_placed_in_a_term_reaches_the_row_buffer() {
    use mt_core::{InlineObject, Term};

    let mut term = Term::new(20, 6);
    // Reserve three rows the way a caller would, then anchor the object on them.
    let anchor = term.cursor_line();
    term.advance(b"\r\n\r\n\r\n", 0);
    term.place_object(anchor, InlineObject { kind: 3, rows: 3 });

    let atlas = atlas();
    let layout = GridLayout::bare(&atlas, 400.0, 400.0);
    let mut rows = Vec::new();
    layout.write_row_infos_from(&term, &mut rows);

    let tagged: Vec<bool> = rows
        .iter()
        .take(5)
        .map(|r| (r.packed >> row_flags::OBJECT_SHIFT) as u16)
        .map(row_object::is_object)
        .collect();
    assert_eq!(
        tagged,
        vec![true, true, true, false, false],
        "exactly the three reserved rows carry the tag"
    );

    let tag = (rows[1].packed >> row_flags::OBJECT_SHIFT) as u16;
    assert_eq!(
        row_object::sub_line(tag),
        1,
        "the second row is the object's line 1"
    );
    assert_eq!(term.objects().get(row_object::index(tag)).unwrap().kind, 3);
}

#[test]
fn the_object_tag_rides_in_the_free_bits_of_packed() {
    let tagged = row_object::pack(1234, 5);
    let semantic = RowSemantic {
        block: 9,
        flags: row_flags_core::OUTPUT,
        prompt_col: 0,
        object: tagged,
    };
    let packed = pack_row(&semantic);

    assert_eq!(
        packed & 0xff,
        u32::from(row_flags_core::OUTPUT),
        "flags survive"
    );
    assert_eq!(
        (packed >> row_flags::FOLD_ALPHA_SHIFT) & 0xff,
        0xff,
        "fold alpha survives"
    );
    assert_eq!(
        (packed >> row_flags::OBJECT_SHIFT) & 0xffff,
        u32::from(tagged)
    );
}

/// A row with no object must leave the field zero, so `IS_OBJECT` is a single bit
/// test in the shader rather than a range check.
#[test]
fn an_ordinary_row_carries_no_object_tag() {
    let packed = pack_row(&RowSemantic::default());
    assert_eq!(packed >> row_flags::OBJECT_SHIFT, 0);
}

#[test]
fn a_prompt_row_carries_its_exact_column_in_the_shared_upper_field() {
    let packed = pack_row(&RowSemantic {
        block: 7,
        flags: row_flags_core::PROMPT | row_flags_core::COMPLETE,
        prompt_col: 37,
        object: 0,
    });

    assert_eq!(packed >> row_flags::OBJECT_SHIFT, 37);
}

#[test]
fn the_tag_round_trips_its_index_and_sub_line() {
    for (index, sub) in [(0_u16, 0_u8), (1, 1), (2047, 15), (1000, 7)] {
        let tagged = row_object::pack(index, sub);
        assert!(row_object::is_object(tagged));
        assert_eq!(row_object::index(tagged), index);
        assert_eq!(row_object::sub_line(tagged), sub);
    }
    assert!(!row_object::is_object(0));
}

/// SGR 5 lives in the model's spare byte and has to arrive in the flag word the
/// shader reads — and bit 15 was not free until `fill_row` stopped copying
/// `DEFAULT_FG` into it. The plain cell is the half of this that matters: it carries
/// `DEFAULT_FG` in the model, so before the mask it arrived looking like a blink.
#[test]
fn sgr_5_reaches_the_flag_word_and_the_theme_bit_does_not() {
    use mt_core::Term;

    let mut term = Term::new(20, 6);
    term.advance(b"ab\x1b[5mcd\x1b[25mef", 0);
    assert_ne!(
        mt_core::GridSource::cell(&term, 0, 0)
            .expect("no cell")
            .flags
            & mt_core::screen::flags::DEFAULT_FG,
        0,
        "the fixture's plain cell does not carry the bit this guards against"
    );

    let mut atlas = atlas();
    let layout = GridLayout::bare(&atlas, 400.0, 400.0);
    let mut cells = Vec::new();
    build_instances(&mut atlas, &layout, &term, &mut cells);

    let blinking = |col: usize| cells[col].flags & flags::BLINK != 0;
    assert!(!blinking(0), "a plain cell arrived marked as blinking");
    assert!(blinking(2) && blinking(3), "SGR 5 never reached the shader");
    assert!(!blinking(4), "SGR 25 left the run blinking");

    let mut rows = FlagRows::default();
    rows.update_all(&cells, layout.cols, layout.render_rows());
    assert!(rows.any_blink(), "the row carrying the run was not counted");

    // And the cell goes away: the row is rebuilt without it, and the count with it —
    // this is what stops a blink that scrolled off from waking the window forever.
    let mut term = Term::new(20, 6);
    term.advance(b"abcdef", 0);
    build_instances(&mut atlas, &layout, &term, &mut cells);
    rows.update(&cells, layout.cols, 0);
    assert!(!rows.any_blink(), "the count outlived the blinking cell");
}

/// What the two halves of a rebuilt row cost, against a 16.7 ms frame: the instance
/// build that mirrors SGR 5 into the flag word, and the scan that counts the rows
/// carrying it. Min-of-N — the mean measures the machine's other work.
#[test]
#[ignore = "diagnostic; prints timings"]
fn probe_row_rebuild_cost() {
    use mt_core::Term;

    let mut term = Term::new(200, 50);
    for row in 0..50 {
        term.advance(format!("row {row} ").repeat(20).as_bytes(), 0);
        term.advance(b"\r\n", 0);
    }
    let mut atlas = atlas();
    let layout = GridLayout::bare(&atlas, 1400.0, 1000.0);
    let mut cells = Vec::new();
    let mut rows = FlagRows::default();

    let mut best_build = f64::MAX;
    let mut best_scan = f64::MAX;
    for _ in 0..50 {
        let at = std::time::Instant::now();
        build_instances(&mut atlas, &layout, &term, &mut cells);
        best_build = best_build.min(at.elapsed().as_secs_f64());
        let at = std::time::Instant::now();
        rows.update_all(&cells, layout.cols, layout.render_rows());
        best_scan = best_scan.min(at.elapsed().as_secs_f64());
    }
    let n = f64::from(layout.render_rows());
    println!(
        "{}x{} grid: build {:.1} µs ({:.0} ns/row), flag scan {:.1} µs ({:.0} ns/row)",
        layout.cols,
        layout.render_rows(),
        best_build * 1e6,
        best_build / n * 1e9,
        best_scan * 1e6,
        best_scan / n * 1e9,
    );
}

#[test]
fn layout_is_what_the_shader_expects() {
    // 4 u32 + 2 u16 = 20, not the 24 the first draft of the spec claimed. The
    // shader's struct must match byte for byte or every field after `glyph` is
    // read from the wrong offset.
    assert_eq!(size_of::<CellInstance>(), 20);
    assert_eq!(align_of::<CellInstance>(), 4);
    // 16 before the fold variants; `dx` and `wipe` take it to 24. Still per *row*,
    // so a 60-row window pays 480 bytes rather than the 20-per-cell the instance
    // buffer would.
    assert_eq!(size_of::<RowInfo>(), 24);
    assert_eq!(align_of::<RowInfo>(), 4);
    assert_eq!(size_of::<mt_atlas::GlyphEntry>(), 32);
}

/// Rust's `[f32; 2]` aligns to 4; MSL's `float2` aligns to 8. The offsets in
/// `Uniforms` currently coincide only because every pair happens to land on an
/// 8-byte boundary. Inserting a single scalar in the wrong place would shift the
/// vectors in the shader but not in Rust, and the symptom would be garbled motion
/// rather than a compile error. So the offsets are pinned.
#[test]
fn uniform_offsets_match_metal_alignment_rules() {
    use std::mem::offset_of;
    // Must be a multiple of 8: MSL rounds the struct up to its float2 alignment,
    // and a shorter Rust struct would leave the shader reading past the binding.
    // The resolved gutter states, pulse state and entrance origin bring the upload to 208 bytes,
    // still below the fixed budget without moving any pre-existing field.
    assert_eq!(size_of::<Uniforms>(), 208);
    assert!(
        size_of::<Uniforms>() <= 256,
        "the per-frame upload outgrew its budget"
    );
    assert_eq!(align_of::<Uniforms>(), 8);
    assert_eq!(size_of::<Uniforms>() % 8, 0);

    // Every float2 must sit on a multiple of 8.
    for (name, off) in [
        ("viewport", offset_of!(Uniforms, viewport)),
        ("commit_from", offset_of!(Uniforms, commit_from)),
    ] {
        assert_eq!(off % 8, 0, "{name} at offset {off} is not float2-aligned");
    }

    // And the scalars must be exactly where the shader's struct puts them.
    assert_eq!(offset_of!(Uniforms, pad_x), 8);
    assert_eq!(offset_of!(Uniforms, cols), 28);
    assert_eq!(offset_of!(Uniforms, time_ms), 32);
    assert_eq!(offset_of!(Uniforms, flags_mask), 40);
    // The Motion rows sit between the semantic block and the decoration rules, in the
    // same order as `cell.metal`'s struct.
    assert_eq!(offset_of!(Uniforms, new_line_variant), 88);
    assert_eq!(offset_of!(Uniforms, keypress_variant), 92);
    assert_eq!(offset_of!(Uniforms, duration_scale), 96);
    assert_eq!(offset_of!(Uniforms, newest_birth_ms), 100);
    // The decoration rules were appended, so they sit past everything above.
    assert_eq!(offset_of!(Uniforms, underline_y), 104);
    assert_eq!(offset_of!(Uniforms, strike_y), 108);
    assert_eq!(offset_of!(Uniforms, rule_thickness), 112);
    assert_eq!(offset_of!(Uniforms, new_line_slide_direction), 116);
    // §3's commit fields were appended, so nothing above them moved.
    assert_eq!(offset_of!(Uniforms, commit_from), 120);
    assert_eq!(offset_of!(Uniforms, commit_variant), 128);
    assert_eq!(offset_of!(Uniforms, cell_count), 132);
    assert_eq!(offset_of!(Uniforms, commit_ms), 136);
    assert_eq!(offset_of!(Uniforms, new_rows_from), 140);
    assert_eq!(offset_of!(Uniforms, new_rows_ms), 144);
    assert_eq!(offset_of!(Uniforms, commit_block), 148);
    // §4's Keypress pair, appended after the reflow settle for the same reason.
    assert_eq!(offset_of!(Uniforms, reflow_p), 152);
    assert_eq!(offset_of!(Uniforms, typed_row), 156);
    assert_eq!(offset_of!(Uniforms, typed_col_from), 160);
    assert_eq!(offset_of!(Uniforms, typed_col_to), 164);
    assert_eq!(offset_of!(Uniforms, typed_ms), 168);
    // SGR 5's ink, appended into the tail padding.
    assert_eq!(offset_of!(Uniforms, blink_alpha), 172);
    // SGR 58's gate, appended after the bleed for the same reason everything above it
    // was appended: nothing the shader already reads moves.
    assert_eq!(offset_of!(Uniforms, ul_colours), 180);
    assert_eq!(offset_of!(Uniforms, gutter_running), 184);
    assert_eq!(offset_of!(Uniforms, gutter_success), 188);
    assert_eq!(offset_of!(Uniforms, gutter_error), 192);
    assert_eq!(offset_of!(Uniforms, command_status_pulse), 196);
    assert_eq!(offset_of!(Uniforms, command_status_pulse_started_ms), 200);
    assert_eq!(
        offset_of!(Uniforms, command_status_entrance_started_ms),
        204
    );
    assert_eq!(
        COMMAND_STATUS_TEXT_PREV_COL + 1,
        COMMAND_STATUS_PULSE_PREV_COL
    );
    assert_eq!(COMMAND_STATUS_PULSE_PREV_COL + 1, NO_PREV_COL);
    assert!(
        size_of::<Uniforms>() <= 256,
        "§4's budget for the per-frame upload"
    );
}

#[test]
fn a_blank_instance_points_at_the_blank_glyph() {
    assert_eq!(CellInstance::blank().glyph, BLANK_INDEX);
    assert_eq!(CellInstance::blank().bg & 0xFF, 0, "no background quad");
}

#[test]
fn grid_dimensions_account_for_padding() {
    let a = atlas();
    let l = GridLayout::new(&a, 2480.0, 1544.0);
    assert!(l.cols > 0 && l.rows > 0);

    // Every column must fit inside the usable width.
    let right_edge = l.column_x(l.cols - 1) + l.cell_w;
    let limit = 2480.0 - PAD_RIGHT_POINTS * l.ui_scale * l.scale;
    assert!(
        right_edge <= limit + 1e-6,
        "last column ends at {right_edge}, past {limit}"
    );
    // And one more column would not.
    assert!(l.column_x(l.cols) + l.cell_w > limit);
}

/// Who owns the strip the columns could not divide: the program on the alternate
/// screen, whose insets are stood down and for whom the strip is unpainted canvas,
/// and the window everywhere else, where the same strip is inside a designed inset.
#[test]
fn only_the_alternate_screen_hands_its_leftover_strip_to_the_program() {
    let a = atlas();
    let alt = Chrome {
        dock: false,
        alt: true,
    };
    // A width the columns cannot divide. One that they can would make every
    // assertion below true of a layout with nothing to give away.
    let width = (2480..2560)
        .map(f64::from)
        .find(|&w| {
            let l = GridLayout::session(&a, w, 1544.0, alt, 1.0);
            w - f64::from(l.cols) * l.cell_w >= 2.0
        })
        .expect("no width in range leaves a sub-cell strip");

    let l = GridLayout::session(&a, width, 1544.0, alt, 1.0);
    assert_eq!(l.pad_x, 0.0, "the alternate screen keeps no left inset");
    assert!(
        l.bleed_right() > 0.0 && l.bleed_right() < l.cell_w,
        "the leftover is under one cell by construction, got {}",
        l.bleed_right()
    );
    assert!(
        (l.column_x(l.cols - 1) + l.cell_w + l.bleed_right() - width).abs() < 1e-6,
        "the last column plus its bleed must reach the surface's edge exactly"
    );

    for chrome in [Chrome::SESSION, Chrome::PLAIN] {
        let l = GridLayout::session(&a, width, 1544.0, chrome, 1.0);
        assert_eq!(
            l.bleed_right(),
            0.0,
            "{chrome:?} gave away an inset the window draws"
        );
    }

    // Why there is no vertical twin yet: the lattice starts at the header, so the
    // remainder is below the last row rather than above row zero — at the window's
    // own bottom edge, in the window's own colour, which is what Ghostty ships by
    // default. Closing it needs the clip band as well as a uniform; see
    // `bleed_right`. A height whose rows divide it exactly would assert nothing, so
    // search for one that does not.
    let height = (1544..1600)
        .map(f64::from)
        .find(|&h| {
            let l = GridLayout::session(&a, width, h, alt, 1.0);
            h - l.row_y(l.rows) >= 2.0
        })
        .expect("no height in range leaves a sub-row strip");
    let l = GridLayout::session(&a, width, height, alt, 1.0);
    assert_eq!(
        l.row_y(0),
        l.chrome_top.round(),
        "row zero must begin on the header's hairline"
    );
    assert!(
        height - l.row_y(l.rows) < l.cell_h + PAD_BOTTOM_POINTS * l.ui_scale * l.scale,
        "the vertical remainder is under one row on top of the designed inset"
    );
}

#[test]
fn the_grid_uses_only_visible_chrome_and_compact_edge_insets() {
    // Regression: with FullSizeContentView the content view covers the titlebar, so
    // a grid starting at pad_y alone draws its first row under the traffic lights.
    let a = atlas();
    let l = GridLayout::new(&a, 2480.0, 1544.0);
    let chrome = (CHROME_TOP_POINTS * l.ui_scale * l.scale).round();
    assert_eq!(l.chrome_top, TITLEBAR_POINTS * l.ui_scale * l.scale);
    let designed = PAD_X_POINTS * l.ui_scale * l.scale;
    assert!(
        l.pad_x >= designed.floor() && l.pad_x < designed + l.cell_w,
        "the left inset is the designed {designed} plus half the cell remainder, \
         got {}",
        l.pad_x
    );
    assert!(l.pad_y >= chrome);
    assert!(l.pad_y - chrome < l.cell_h + PAD_BOTTOM_POINTS * l.ui_scale * l.scale);
    assert!(
        l.row_y(0) >= chrome,
        "row 0 top {} is inside the chrome band ending at {chrome}",
        l.row_y(0)
    );
    assert_eq!(
        l.feed_clip_band().0,
        l.row_y(0),
        "scroll clipping must begin at the first grid row, not at the titlebar"
    );

    // The bottom band is the pinned input card's reservation, taken off the grid so
    // the committed row and the card are never the same place.
    let band = l.cell_h + CARD_PAD_POINTS * l.ui_scale * l.scale;
    assert_eq!(
        l.chrome_bottom,
        CHROME_BOTTOM_POINTS * l.ui_scale * l.scale + band
    );
    let bottom = l.row_y(l.rows - 1) + l.cell_h;
    let limit = 1544.0 - l.chrome_bottom;
    assert_eq!(l.feed_clip_band().1, l.row_y(l.rows));
    assert_eq!(l.feed_clip_band().1, limit.round());
    assert!(l.feed_clip_band().1 <= limit);
    assert!(
        bottom <= limit,
        "last row ends at {bottom}, past the bottom inset at {limit}"
    );
}

#[test]
fn the_feed_lattice_stays_bottom_aligned_across_sizes_and_scales() {
    for font_size in [9.0, 11.5, 16.0, 24.0] {
        for scale in [1.0, 2.0] {
            let atlas = Atlas::new(FontSet::new(font_size, scale).unwrap());
            for height in [480.0, 756.0, 901.0, 1544.0] {
                let layout = GridLayout::new(&atlas, 1600.0, height);
                let (top, bottom) = layout.feed_clip_band();
                let dock_top = (height - layout.chrome_bottom).round();
                assert_eq!(
                    bottom, dock_top,
                    "font {font_size} scale {scale} height {height} left a bottom gap"
                );
                assert_eq!(top, layout.row_y(0));
                assert!(top >= layout.chrome_top.round());
                assert!(bottom > top);
            }
        }
    }
}

/// §3's flight only reads as motion if the card is somewhere no grid row is. The
/// reservation is what guarantees that, so it is pinned rather than assumed.
#[test]
fn the_input_card_sits_below_every_grid_row() {
    let a = atlas();
    let l = GridLayout::new(&a, 2480.0, 1544.0);
    let (top, height) = l.card_band();
    let last_row_bottom = l.row_y(l.rows - 1) + l.cell_h;
    assert!(
        top >= last_row_bottom - 1.0,
        "the card at {top} overlaps the last row ending at {last_row_bottom}"
    );
    assert!(
        top + height <= 1544.0 + 1.0,
        "the card hangs off the window"
    );
    // Its text sits inside its own band, not on the edge of it.
    assert!(l.card_row_y() > top && l.card_row_y() + l.cell_h <= top + height + 1.0);

    // And the band scales with the font: a 32 pt grid needs a taller card than a 9 pt
    // one, or the input would not fit inside the reservation made for it.
    let small = GridLayout::new(&Atlas::new(FontSet::new(9.0, 2.0).unwrap()), 2480.0, 1544.0);
    let large = GridLayout::new(
        &Atlas::new(FontSet::new(32.0, 2.0).unwrap()),
        2480.0,
        1544.0,
    );
    assert!(
        large.card_band().1 > small.card_band().1,
        "the card did not grow with the font"
    );
}

#[test]
fn a_tiny_drawable_still_yields_a_usable_grid() {
    let a = atlas();
    let l = GridLayout::new(&a, 10.0, 10.0);
    assert!(l.cols >= 1 && l.rows >= 1, "grid collapsed to zero");
}

#[test]
fn row_tops_are_pixel_snapped_and_evenly_spaced() {
    let mut exercised = 0;
    for family in ["JetBrains Mono", "SF Mono", "Menlo", "Fira Code", "Iosevka"] {
        for size in 12..=16 {
            for scale in [1.0, 2.0] {
                for line_height in [1.0, 1.2, 1.4] {
                    let Ok(fonts) = FontSet::with_family_and_line_height(
                        family,
                        f64::from(size),
                        scale,
                        line_height,
                    ) else {
                        continue;
                    };
                    let a = Atlas::new(fonts);
                    let l = GridLayout::new(&a, 2480.0, 1544.0);
                    assert_eq!(
                        l.cell_h,
                        l.cell_h.round(),
                        "{family} {size}pt @{scale}x {line_height:.2}× row height is fractional"
                    );
                    for row in 0..l.rows {
                        let y = l.row_y(row);
                        assert_eq!(
                            y,
                            y.round(),
                            "{family} {size}pt @{scale}x {line_height:.2}× row {row} top {y} is not pixel-snapped"
                        );
                    }
                    let first = l.row_y(0);
                    let last = l.row_y(l.rows - 1);
                    let ideal = f64::from(l.rows - 1) * l.cell_h;
                    assert_eq!(
                        last - first,
                        ideal,
                        "{family} {size}pt @{scale}x {line_height:.2}× accumulated vertical drift"
                    );
                    exercised += 1;
                }
            }
        }
    }
    assert!(exercised > 0, "none of the requested fonts is installed");
}

#[test]
fn columns_advance_by_a_fractional_cell_width() {
    let a = atlas();
    let l = GridLayout::new(&a, 2480.0, 1544.0);
    let step = l.column_x(1) - l.column_x(0);
    assert!((step - l.cell_w).abs() < 1e-9);
    // Over a long line the fractional advance must not be rounded away.
    let far = l.column_x(100) - l.column_x(0);
    assert!(
        (far - 100.0 * l.cell_w).abs() < 1e-6,
        "column advance drifted"
    );
}

#[test]
fn building_instances_fills_exactly_one_per_cell() {
    let mut a = atlas();
    let l = GridLayout::new(&a, 1200.0, 600.0);
    let mut out = Vec::new();
    let src = source(&["hello"], l.cols, l.rows, rgba8(0xef, 0xec, 0xe7, 0xff));
    build_instances(&mut a, &l, &src, &mut out);
    assert_eq!(out.len(), l.cell_count());
}

#[test]
fn text_lands_in_the_right_cells_and_spaces_stay_blank() {
    let mut a = atlas();
    let l = GridLayout::new(&a, 1200.0, 600.0);
    let mut out = Vec::new();
    let fg = rgba8(0xef, 0xec, 0xe7, 0xff);
    let src = source(&["a b"], l.cols, l.rows, fg);
    build_instances(&mut a, &l, &src, &mut out);

    assert_ne!(out[0].glyph, BLANK_INDEX, "'a' should have a glyph");
    assert_eq!(out[1].glyph, BLANK_INDEX, "space should be blank");
    assert_ne!(out[2].glyph, BLANK_INDEX, "'b' should have a glyph");
    assert_eq!(out[3].glyph, BLANK_INDEX, "past the end of the line");
    assert_eq!(out[0].fg, fg);
}

#[test]
fn overlong_lines_and_extra_rows_are_clipped_not_wrapped() {
    let mut a = atlas();
    let l = GridLayout::new(&a, 400.0, 200.0);
    let long = "M".repeat(usize::from(l.cols) + 50);
    let extra = vec![long.as_str(); usize::from(l.rows) + 10];
    let mut out = Vec::new();
    // The source is deliberately told it is larger than the layout, so the builder
    // has to clip rather than trust it.
    let src = source(&extra, l.cols + 50, l.rows + 10, rgba8(255, 255, 255, 255));
    build_instances(&mut a, &l, &src, &mut out);
    assert_eq!(out.len(), l.cell_count(), "wrote outside the grid");
}

#[test]
fn every_column_picks_a_valid_subpixel_bucket() {
    let a = atlas();
    let l = GridLayout::new(&a, 2480.0, 1544.0);
    for col in 0..l.cols {
        let (pen, bucket) = Atlas::split_pen(l.column_x(col));
        assert!(bucket < 3, "column {col} chose bucket {bucket}");
        assert_eq!(pen, pen.floor());
    }
}

#[test]
fn row_infos_match_the_layout() {
    let a = atlas();
    let l = GridLayout::new(&a, 1200.0, 600.0);
    let rows = l.row_infos();
    assert_eq!(
        rows.len(),
        usize::from(l.rows) + 1,
        "one row past the bottom, for the partial row a sub-line scroll slides in"
    );
    assert_eq!(rows.len(), usize::from(l.render_rows()));
    for (i, r) in rows.iter().enumerate() {
        assert_eq!(f64::from(r.y), l.row_y(i as u16));
        assert_eq!(r.y, r.prev_y, "prev_y should start equal to y");
    }
}
