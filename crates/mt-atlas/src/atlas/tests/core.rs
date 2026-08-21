use super::*;

fn atlas() -> Atlas {
    Atlas::new(FontSet::new(15.0, 2.0).expect("no usable monospace font"))
}

/// The third combining mark has to reach a **glyph**, not merely a cell.
///
/// `MAX_MARKS` and `MAX_CLUSTER_PARTS` are two constants in two crates that must move
/// together, and the failure when they do not is silent: the cell keeps a mark the
/// cluster key drops, so the buffer holds text the screen never shows. A test on the
/// cell alone would pass in exactly that state, which is why this one asks the atlas.
///
/// Distinctness is the property, not the index's value: three stacked accents must
/// rasterise to something other than the same base with two, or the third was thrown
/// away somewhere between the cell and the texture.
#[test]
fn a_third_combining_mark_reaches_the_atlas() {
    let mut atlas = atlas();
    let two = atlas.index_for_cluster('e', &['\u{0300}', '\u{0301}'], Style::Regular, 0);
    let three = atlas.index_for_cluster(
        'e',
        &['\u{0300}', '\u{0301}', '\u{0302}'],
        Style::Regular,
        0,
    );
    assert_ne!(two, BLANK_INDEX, "base plus two marks drew nothing");
    assert_ne!(three, BLANK_INDEX, "base plus three marks drew nothing");
    assert_ne!(
        two, three,
        "base+3 rasterised to the same picture as base+2 — the third mark never reached \
         the cluster key (MAX_CLUSTER_PARTS too small for MAX_MARKS + 1)"
    );
}

/// Box drawing must not reach the font cascade at all. The check is on the entry's
/// size: the font's `│` is 22.8 pt of ink in a 24 pt cell, so a picture that is
/// exactly the cell plus its border can only have come from the synthesiser.
#[test]
fn a_box_character_is_synthesised_at_the_cell_size() {
    let mut atlas = atlas();
    let index = atlas.index_for('│', Style::Regular, 0);
    assert_ne!(index, BLANK_INDEX, "`│` drew nothing");
    let entry = atlas.entries()[index as usize];
    let font = atlas.font();
    let cell = [
        (font.cell_width() * font.scale()).ceil() as f32 + 2.0,
        (font.cell_height() * font.scale()).ceil() as f32 + 2.0,
    ];
    assert_eq!(
        entry.size, cell,
        "`│` is {:?}, not the cell {cell:?} — it came from the font",
        entry.size
    );
}

/// The quad has to start at the cell's top edge, not at the ink's. Getting this
/// wrong shifts every box glyph by a few pixels and no coverage test would see it.
#[test]
fn a_synthesised_quad_starts_at_the_cell_top() {
    let mut atlas = atlas();
    let index = atlas.index_for('─', Style::Regular, 0);
    let entry = atlas.entries()[index as usize];
    let baseline_px = atlas.font().baseline() * atlas.font().scale();
    assert_eq!(
        entry.offset,
        [-1.0, -(baseline_px as f32) - 1.0],
        "the cell top is a baseline above the pen, less the one-pixel border"
    );
}

/// Subpixel variants would be waste: the picture is cell-sized and the pen is always
/// a whole pixel, so all three buckets have to be one entry.
#[test]
fn a_box_character_has_no_subpixel_variants() {
    let mut atlas = atlas();
    let first = atlas.index_for('┼', Style::Regular, 0);
    for bucket in 1..SUBPIXEL_BUCKETS {
        assert_eq!(atlas.index_for('┼', Style::Regular, bucket), first);
    }
    assert_eq!(
        atlas.index_for('┼', Style::Bold, 0),
        first,
        "weight cannot change a shape the font never supplied — programs ask for a \
         heavy rule with `┃`, not with SGR 1"
    );
}

#[test]
fn box_characters_are_rasterized_once_and_kept_apart() {
    let mut atlas = atlas();
    let before = atlas.rasterized();
    let vertical = atlas.index_for('│', Style::Regular, 0);
    let horizontal = atlas.index_for('─', Style::Regular, 0);
    assert_ne!(vertical, horizontal);
    assert_eq!(atlas.rasterized(), before + 2);
    assert_eq!(atlas.index_for('│', Style::Regular, 0), vertical);
    assert_eq!(
        atlas.rasterized(),
        before + 2,
        "the second ask re-rasterized"
    );
}

/// A second size class draws its own bitmaps. Without `set` in the key the 10 pt UI
/// text would be handed the grid's pictures, which is the same bug the field was
/// added for.
#[test]
fn each_size_class_gets_its_own_box_bitmaps() {
    let mut atlas = atlas();
    let ui = atlas.add_face_set(FontSet::new(10.0, 2.0).expect("no usable monospace font"));
    let grid = atlas.index_for('│', Style::Regular, 0);
    let small = atlas.index_for_in(ui, '│', Style::Regular, 0);
    assert_ne!(grid, small);
    assert!(
        atlas.entries()[small as usize].size[1] < atlas.entries()[grid as usize].size[1],
        "the 10 pt cell is shorter than the 15 pt one"
    );
}

/// The design's UI text — pill labels at 10 pt, captions at 9.5 — is a
/// second size in the *same* texture. A second `Atlas` would mean a second 16 MB
/// allocation and a second fragment-texture binding, which one draw cannot have.
#[test]
fn a_second_face_set_rasterizes_the_same_character_at_its_own_size() {
    let mut atlas = atlas();
    let ui = atlas.add_face_set(FontSet::new(10.0, 2.0).unwrap());
    assert_ne!(ui, 0, "the grid keeps set 0");

    let grid_index = atlas.index_for('M', Style::Regular, 0);
    let ui_index = atlas.index_for_in(ui, 'M', Style::Regular, 0);

    assert_ne!(
        grid_index, ui_index,
        "one entry per (set, font, glyph, bucket) — without `set` in the key the \
         10 pt 'M' would hand back the 15 pt picture"
    );
    let entries = atlas.entries();
    assert!(
        entries[ui_index as usize].size[1] < entries[grid_index as usize].size[1],
        "the 10 pt 'M' must rasterize shorter than the 15 pt one: {:?} vs {:?}",
        entries[ui_index as usize].size,
        entries[grid_index as usize].size
    );
}

/// The size-class table belongs to the atlas, so two callers asking for the same
/// 10 pt label face get the **same** class.
///
/// This is the whole of the shared-atlas invariant for element text: one `Atlas` is
/// shared by every terminal at a font size, and a table kept per caller had each tab
/// opening its own `FontSet` and rasterizing its own copies of the same glyphs into
/// the one sheet. Repeated asks also had nowhere to stop, and the id is a `u8`.
#[test]
fn a_size_class_is_opened_once_however_many_callers_ask() {
    let mut atlas = atlas();
    let first = atlas.face_set_for(10.0, 0.3).expect("no usable face");
    let sets = atlas.face_sets.len();

    for _ in 0..300 {
        assert_eq!(atlas.face_set_for(10.0, 0.3).unwrap(), first);
    }
    assert_eq!(
        atlas.face_sets.len(),
        sets,
        "asking again opened another class; 300 asks would have overflowed the id"
    );

    assert_ne!(
        atlas.face_set_for(9.5, 0.3).unwrap(),
        first,
        "a different size has to be a different class"
    );
    assert_ne!(
        atlas.face_set_for(10.0, 0.0).unwrap(),
        first,
        "a different weight has to be a different class"
    );
}

/// A set id this atlas does not have must not panic mid-frame.
#[test]
fn an_unknown_size_class_falls_back_to_the_grid() {
    let atlas = atlas();
    assert_eq!(
        atlas.face_set(200).primary().size(),
        atlas.font().size(),
        "an out-of-range class did not fall back to the grid's own"
    );
}

/// Asking twice must not rasterize twice — the second set is memoized like the
/// first, or every element redraw would repack the atlas.
#[test]
fn a_second_face_set_memoizes_like_the_first() {
    let mut atlas = atlas();
    let ui = atlas.add_face_set(FontSet::new(10.0, 2.0).unwrap());

    let first = atlas.index_for_in(ui, 'M', Style::Regular, 0);
    let before = atlas.rasterized();
    let second = atlas.index_for_in(ui, 'M', Style::Regular, 0);

    assert_eq!(first, second);
    assert_eq!(
        before,
        atlas.rasterized(),
        "the second ask rasterized again"
    );
}

/// The size class is free: `font` + `glyph` + `bucket` is 5 bytes in a struct that
/// aligns to 2, so `set` lands in padding that was already being paid for.
#[test]
fn the_size_class_costs_no_bytes_in_the_key() {
    assert_eq!(size_of::<GlyphKey>(), 6);
    assert_eq!(align_of::<GlyphKey>(), 2);
}

#[test]
fn index_zero_is_a_zero_sized_blank() {
    let a = atlas();
    assert_eq!(a.entries()[BLANK_INDEX as usize].size, [0.0, 0.0]);
}

#[test]
fn a_glyph_is_rasterized_once_and_then_cached() {
    let mut a = atlas();
    let first = a.index_for('M', Style::Regular, 0);
    assert_ne!(first, BLANK_INDEX);
    assert_eq!(a.rasterized(), 1);
    assert_eq!(
        a.index_for('M', Style::Regular, 0),
        first,
        "second lookup must hit the cache"
    );
    assert_eq!(a.rasterized(), 1, "second lookup rasterized again");
}

#[test]
fn each_subpixel_bucket_gets_its_own_entry() {
    let mut a = atlas();
    let indices: Vec<u32> = (0..SUBPIXEL_BUCKETS)
        .map(|b| a.index_for('M', Style::Regular, b))
        .collect();
    let unique: std::collections::HashSet<_> = indices.iter().collect();
    assert_eq!(
        unique.len(),
        SUBPIXEL_BUCKETS as usize,
        "buckets share an entry"
    );
}

#[test]
fn buckets_wrap_rather_than_panicking() {
    let mut a = atlas();
    assert_eq!(
        a.index_for('M', Style::Regular, 0),
        a.index_for('M', Style::Regular, SUBPIXEL_BUCKETS)
    );
}

/// A full atlas used to be permanent: the miss was cached as a blank, so every
/// character first seen after exhaustion drew nothing for the rest of the session
/// and nothing ever recovered.
#[test]
fn a_full_atlas_recovers_after_a_reset() {
    // Small enough that a handful of glyphs fills it.
    let mut a = Atlas::with_size(FontSet::new(15.0, 2.0).unwrap(), 64);

    let mut filled = false;
    for c in '!'..='~' {
        a.index_for(c, Style::Regular, 0);
        if a.is_full() {
            filled = true;
            break;
        }
    }
    assert!(filled, "a 64² atlas should not hold all of ASCII");

    // The defining symptom: a *new* character now draws blank, permanently.
    assert_eq!(a.index_for('W', Style::Regular, 0), BLANK_INDEX);

    let before = a.generation();
    a.reset();
    assert_eq!(a.generation(), before + 1, "the reset must be observable");
    assert!(!a.is_full());

    assert_ne!(
        a.index_for('W', Style::Regular, 0),
        BLANK_INDEX,
        "the glyph is still blank after a reset — the miss was cached through it"
    );
}

#[test]
fn a_reset_voids_every_index_it_had_handed_out() {
    let mut a = atlas();
    let m = a.index_for('M', Style::Regular, 0);
    let w = a.index_for('W', Style::Regular, 0);
    assert_ne!(m, w);

    a.reset();
    assert_eq!(a.entries().len(), 1, "only the blank entry should survive");

    // Renumbered from scratch, so a stale index would now name a different picture.
    assert_eq!(a.index_for('W', Style::Regular, 0), m);
}

#[test]
fn a_reset_re_queues_the_uploads_for_what_is_asked_for_again() {
    let mut a = atlas();
    a.index_for('M', Style::Regular, 0);
    a.take_uploads();
    assert!(!a.has_uploads());

    a.reset();
    a.index_for('M', Style::Regular, 0);
    assert!(
        a.has_uploads(),
        "after a reset the texture is stale, so the glyph must be re-uploaded"
    );
}

#[test]
fn a_space_resolves_to_blank() {
    let mut a = atlas();
    assert_eq!(a.index_for(' ', Style::Regular, 0), BLANK_INDEX);
}

/// A character the primary family lacks used to resolve to a blank. With the
/// cascade in place it must reach a font that has it — that is the whole feature.
#[test]
fn a_character_outside_the_primary_family_still_gets_a_picture() {
    let mut a = atlas();
    let cjk = a.index_for('中', Style::Regular, 0);
    assert_ne!(cjk, BLANK_INDEX, "CJK fell through to a blank");

    let entry = a.entries()[cjk as usize];
    assert!(
        entry.size[0] > 0.0 && entry.size[1] > 0.0,
        "the fallback glyph packed an empty box"
    );
}

/// Glyph ids are per-font. The same id in two fonts must not collide in the table.
#[test]
fn two_fonts_sharing_a_glyph_id_get_separate_entries() {
    let mut a = atlas();
    let m = a.index_for('M', Style::Regular, 0);
    let cjk = a.index_for('中', Style::Regular, 0);
    assert_ne!(m, cjk);

    // Same id, different font: distinct keys, so distinct entries.
    let latin_font = a.fonts_mut().resolve('M', Style::Regular).unwrap();
    let cjk_font = a.fonts_mut().resolve('中', Style::Regular).unwrap();
    assert_ne!(latin_font.font, cjk_font.font);
    assert_eq!(a.index_for_glyph(latin_font.font, latin_font.glyph, 0), m);
    assert_eq!(a.index_for_glyph(cjk_font.font, cjk_font.glyph, 0), cjk);
}

/// A cluster is one picture, cached like any other, and distinct from its base.
#[test]
fn a_combining_mark_produces_its_own_entry() {
    let mut a = atlas();
    let plain = a.index_for('e', Style::Regular, 0);
    let accented = a.index_for_cluster('e', &['\u{0301}', '\0'], Style::Regular, 0);
    assert_ne!(accented, BLANK_INDEX);
    assert_ne!(accented, plain, "the accent was dropped");
    assert_eq!(
        a.index_for_cluster('e', &['\u{0301}', '\0'], Style::Regular, 0),
        accented,
        "second lookup must hit the cluster cache"
    );
}

#[test]
fn a_cluster_with_no_marks_is_the_plain_glyph() {
    let mut a = atlas();
    let plain = a.index_for('e', Style::Regular, 0);
    assert_eq!(
        a.index_for_cluster('e', &['\0', '\0'], Style::Regular, 0),
        plain
    );
}

/// Bold and regular are different fonts, so they must not share a cache entry.
#[test]
fn bold_and_regular_get_separate_pictures_when_the_family_has_both() {
    let mut a = atlas();
    let regular = a.index_for('M', Style::Regular, 0);
    let bold = a.index_for('M', Style::Bold, 0);
    let same_font = a.fonts_mut().resolve('M', Style::Regular).unwrap().font
        == a.fonts_mut().resolve('M', Style::Bold).unwrap().font;
    if same_font {
        eprintln!("family has no separate bold cut; skipping");
        return;
    }
    assert_ne!(regular, bold, "bold reused the regular picture");
}

#[test]
fn uploads_are_produced_once_and_drained() {
    let mut a = atlas();
    a.index_for('M', Style::Regular, 0);
    a.index_for('W', Style::Regular, 0);
    let uploads = a.take_uploads();
    assert_eq!(uploads.len(), 2);
    for u in &uploads {
        assert_eq!(u.coverage.len(), (u.width * u.height) as usize);
        assert!(u.x + u.width <= ATLAS_SIZE && u.y + u.height <= ATLAS_SIZE);
    }
    assert!(a.take_uploads().is_empty(), "uploads were not drained");
}

#[test]
fn uv_rectangles_stay_inside_the_atlas() {
    let mut a = atlas();
    a.warm(('!'..='~').collect::<Vec<_>>());
    for (i, e) in a.entries().iter().enumerate().skip(1) {
        assert!(
            e.uv[0] >= 0.0 && e.uv[1] >= 0.0,
            "entry {i} has negative uv"
        );
        assert!(
            e.uv[0] + e.uv_size[0] <= 1.0 && e.uv[1] + e.uv_size[1] <= 1.0,
            "entry {i} uv runs past the atlas edge"
        );
    }
}

#[test]
fn warming_printable_ascii_stays_well_inside_the_atlas() {
    let mut a = atlas();
    a.warm((' '..='~').collect::<Vec<_>>());
    assert_eq!(
        a.pack_failures(),
        0,
        "ASCII should never fill a 4096² atlas"
    );
    assert!(
        a.occupancy() < 0.05,
        "ASCII at three buckets used {:.1}% of the atlas",
        a.occupancy() * 100.0
    );
}

#[test]
fn split_pen_agrees_with_the_shader_arithmetic() {
    // Whole pixels land on bucket 0 with no shift.
    assert_eq!(Atlas::split_pen(10.0), (10.0, 0));
    // A third and two thirds map to their buckets.
    assert_eq!(Atlas::split_pen(10.0 + 1.0 / 3.0), (10.0, 1));
    assert_eq!(Atlas::split_pen(10.0 + 2.0 / 3.0), (10.0, 2));
    // Just under the next pixel rounds up to it, bucket 0 — never bucket 3.
    assert_eq!(Atlas::split_pen(10.9), (11.0, 0));
}

#[test]
fn split_pen_never_yields_an_out_of_range_bucket() {
    let mut x = 0.0f64;
    while x < 200.0 {
        let (pen, bucket) = Atlas::split_pen(x);
        assert!(bucket < SUBPIXEL_BUCKETS, "bucket {bucket} at x={x}");
        assert_eq!(pen, pen.floor(), "pen {pen} is not a whole pixel");
        assert!(
            (pen + f64::from(bucket) / 3.0 - x).abs() <= 1.0 / 6.0 + 1e-9,
            "quantization error too large at x={x}"
        );
        x += 0.017;
    }
}
