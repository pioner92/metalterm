use super::*;

const PT: f64 = 14.0;
const SCALE: f64 = 2.0;

fn atlas() -> Atlas {
    Atlas::new(FontSet::new(PT, SCALE).expect("no usable monospace font"))
}

/// The emoji CoreText's cascade finds for `c`, or `None` on a machine without one.
fn colour_face(a: &mut Atlas, c: char) -> Option<FontId> {
    let resolved = a.fonts_mut().resolve(c, Style::Regular)?;
    a.fonts()
        .font(resolved.font)
        .is_colour()
        .then_some(resolved.font)
}

/// Part 1. The face is asked, not guessed from its family name — `is_colour` has to
/// answer `true` for the emoji face and `false` for the grid's own.
#[test]
fn coretext_names_the_emoji_face_as_a_colour_face() {
    let mut a = atlas();
    assert!(
        !a.fonts().primary().is_colour(),
        "the grid's metrics face must not be a colour face"
    );
    let Some(font) = colour_face(&mut a, '🔥') else {
        eprintln!("no colour emoji face on this machine; skipping");
        return;
    };
    assert!(a.fonts().font(font).is_colour());
}

/// **The acceptance property.** A session that draws no emoji allocates no colour
/// store, and its glyph memory is byte-identical to what it was before this path
/// existed: the same pictures, the same table, the same sheet.
#[test]
fn an_atlas_that_draws_no_colour_glyph_allocates_no_colour_store() {
    let mut a = atlas();
    // A Latin day plus box drawing and CJK — everything but emoji.
    a.warm_buckets(
        (' '..='~')
            .chain("─│┌┐└┘├┤┬┴┼█▀▄".chars())
            .chain("中文字".chars()),
        &[0, 1, 2],
    );
    assert!(
        !a.has_colour_page(),
        "a page was opened without a colour glyph"
    );
    assert_eq!(a.colour_page_bytes(), 0, "the colour store cost bytes");
    assert_eq!(a.colour_pictures(), 0);
    assert!(a.take_colour_uploads().is_empty());
    assert!(
        a.entries().iter().all(|e| size_of_val(e) == 32),
        "GlyphEntry grew; every glyph in the table pays for it"
    );
}

/// A reset does not conjure one either — the page stays `None` for a session that
/// never had one.
#[test]
fn a_reset_leaves_a_colourless_atlas_colourless() {
    let mut a = atlas();
    a.warm_buckets(" abc".chars(), &[0]);
    a.reset();
    assert!(!a.has_colour_page());
    assert_eq!(a.colour_page_bytes(), 0);
}

/// Parts 2 and 3. The first emoji opens the page, the picture lands in the colour
/// store rather than the coverage sheet, and the index carries [`COLOUR_BIT`].
#[test]
fn the_first_emoji_opens_the_colour_page_and_nothing_before_it_does() {
    let mut a = atlas();
    a.warm_buckets(" abc".chars(), &[0]);
    let coverage_before = a.rasterized();
    assert!(!a.has_colour_page());

    if colour_face(&mut a, '🔥').is_none() {
        eprintln!("no colour emoji face on this machine; skipping");
        return;
    }
    let index = a.index_for('🔥', Style::Regular, 0);
    assert_ne!(index, BLANK_INDEX, "the emoji resolved to nothing");
    assert_ne!(index & COLOUR_BIT, 0, "the index is not flagged as colour");
    assert!(
        a.has_colour_page(),
        "the emoji did not open the colour page"
    );
    assert_eq!(a.colour_pictures(), 1);
    assert_eq!(
        a.colour_page_bytes(),
        (COLOUR_PAGE_SIZE as usize).pow(2) * 4
    );

    // The coverage sheet got the table row and none of the pixels.
    let uploads = a.take_colour_uploads();
    assert_eq!(
        uploads.len(),
        1,
        "the picture did not reach the colour store"
    );
    assert_eq!(
        uploads[0].pixels.len() as u32,
        uploads[0].width * uploads[0].height * 4
    );
    assert!(
        a.entries()[(index & !COLOUR_BIT) as usize].size[0] > 0.0,
        "the colour entry has no quad"
    );
    assert_eq!(
        a.rasterized() - coverage_before,
        1,
        "one picture, and it is the emoji's"
    );
}

/// The picture is **colour**, which is the bug: today's silhouette is the same
/// emoji's luminance. Chroma spread, not exact pixels, so an Apple Color Emoji
/// version bump does not redden it.
#[test]
fn the_emoji_picture_carries_chroma_rather_than_luminance() {
    let mut a = atlas();
    if colour_face(&mut a, '🔥').is_none() {
        eprintln!("no colour emoji face on this machine; skipping");
        return;
    }
    a.index_for('🔥', Style::Regular, 0);
    let uploads = a.take_colour_uploads();
    let picture = &uploads[0].pixels;

    let mut opaque = 0u32;
    let mut chromatic = 0u32;
    for px in picture.chunks_exact(4) {
        if px[3] < 200 {
            continue;
        }
        opaque += 1;
        let (hi, lo) = (px[0].max(px[1]).max(px[2]), px[0].min(px[1]).min(px[2]));
        if hi - lo > 32 {
            chromatic += 1;
        }
    }
    assert!(opaque > 0, "the emoji rasterized to nothing opaque");
    assert!(
        chromatic * 4 > opaque,
        "only {chromatic} of {opaque} opaque pixels carry chroma — this is the \
         DeviceGray silhouette the row was filed for"
    );
    assert!(
        picture
            .chunks_exact(4)
            .all(|px| px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]),
        "not premultiplied: a channel exceeds its own alpha"
    );
}

/// Ghostty treats emoji as cell-sized pictures: the fallback's larger em square must
/// not make the picture cross a terminal-row boundary. Check the actual opaque pixels,
/// not merely the padded quad, across every requested family that is installed.
#[test]
fn emoji_ink_fits_the_primary_row_across_requested_fonts_sizes_and_scales() {
    let requested = ["JetBrains Mono", "SF Mono", "Menlo", "Fira Code", "Iosevka"];
    let mut exercised = 0;

    for family in requested {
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
                    let mut a = Atlas::new(fonts);
                    if colour_face(&mut a, '🔥').is_none() {
                        eprintln!("no colour emoji face on this machine; skipping matrix");
                        return;
                    }
                    let index = a.index_for('🔥', Style::Regular, 0);
                    let entry = a.entries()[(index & !COLOUR_BIT) as usize];
                    let uploads = a.take_colour_uploads();
                    let upload = uploads.last().expect("emoji produced no colour upload");
                    let (first, last) = opaque_row_bounds(
                        &upload.pixels,
                        upload.width as usize,
                        upload.height as usize,
                        3,
                        4,
                    )
                    .expect("emoji upload is transparent");
                    let primary = a.font();
                    let baseline = primary.baseline() * scale;
                    let cell_height = primary.cell_height() * scale;
                    let top = baseline + f64::from(entry.offset[1]) + first as f64;
                    let bottom = baseline + f64::from(entry.offset[1]) + (last + 1) as f64;
                    assert!(
                        top >= -0.01 && bottom <= cell_height + 0.01,
                        "{family} {size}pt @{scale}x {line_height:.2}×: emoji ink \
                         {top:.2}..{bottom:.2}px escapes a {cell_height:.2}px row \
                         (baseline {baseline:.2}px)"
                    );
                    exercised += 1;
                }
            }
        }
    }

    assert!(exercised > 0, "none of the requested fonts is installed");
}

fn opaque_row_bounds(
    pixels: &[u8],
    width: usize,
    height: usize,
    alpha: usize,
    stride: usize,
) -> Option<(usize, usize)> {
    let row_has_ink = |row: usize| {
        pixels[row * width * stride..(row + 1) * width * stride]
            .chunks_exact(stride)
            .any(|pixel| pixel[alpha] != 0)
    };
    let first = (0..height).find(|&row| row_has_ink(row))?;
    let last = (first..height).rfind(|&row| row_has_ink(row))?;
    Some((first, last))
}

/// Lever 2, as a count. Three buckets asked for, one picture stored — the coverage
/// atlas would have stored three.
#[test]
fn three_subpixel_buckets_of_one_emoji_cost_one_colour_picture() {
    let mut a = atlas();
    if colour_face(&mut a, '🔥').is_none() {
        eprintln!("no colour emoji face on this machine; skipping");
        return;
    }
    let indices: Vec<u32> = (0..SUBPIXEL_BUCKETS)
        .map(|b| a.index_for('🔥', Style::Regular, b))
        .collect();
    assert_eq!(a.colour_pictures(), 1, "one bucket, not {SUBPIXEL_BUCKETS}");
    assert!(
        indices.windows(2).all(|w| w[0] == w[1]),
        "the three buckets took three table rows: {indices:?}"
    );

    // The control: the same three buckets of a letter still cost three pictures, so
    // the collapse is the colour path's and not a change to the coverage atlas.
    let letter: Vec<u32> = (0..SUBPIXEL_BUCKETS)
        .map(|b| a.index_for('m', Style::Regular, b))
        .collect();
    assert_eq!(
        letter
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        SUBPIXEL_BUCKETS as usize,
        "the coverage atlas lost its subpixel buckets: {letter:?}"
    );
}

/// The live path for a real stream. `mt-core` hands the atlas `🔥` carrying VS16 as
/// a mark, so the cluster path has to reach the colour store too — a fix that only
/// routed `index_for` would pass its own unit test and never fire in the app.
#[test]
fn an_emoji_carrying_a_variation_selector_reaches_the_colour_store() {
    let mut a = atlas();
    if colour_face(&mut a, '🔥').is_none() {
        eprintln!("no colour emoji face on this machine; skipping");
        return;
    }
    let marks = ['\u{FE0F}', '\0', '\0'];
    let index = a.index_for_cluster('🔥', &marks, Style::Regular, 0);
    assert_ne!(index, BLANK_INDEX);
    assert_ne!(
        index & COLOUR_BIT,
        0,
        "VS16 sent the emoji down the coverage path — this is what the app draws"
    );
    assert!(a.has_colour_page());

    // And a ZWJ sequence's base, which arrives the same shape.
    let zwj = ['\u{200D}', '\0', '\0'];
    let joined = a.index_for_cluster('👨', &zwj, Style::Regular, 0);
    assert_ne!(joined & COLOUR_BIT, 0, "a ZWJ base lost its colour");
}

/// A monochrome cluster is untouched by any of it: an accented letter still packs
/// into the coverage sheet and opens no colour page.
#[test]
fn a_monochrome_cluster_still_takes_the_coverage_path() {
    let mut a = atlas();
    let marks = ['\u{0301}', '\0', '\0'];
    let index = a.index_for_cluster('e', &marks, Style::Regular, 1);
    assert_ne!(index, BLANK_INDEX);
    assert_eq!(index & COLOUR_BIT, 0, "a Latin cluster was flagged colour");
    assert!(!a.has_colour_page());
}

/// Part 5. The named face and the cascade agree, which is what makes naming it a
/// determinism guarantee rather than a change of pixels — the cascade already found
/// Apple Color Emoji, which is why `R9k-01`'s screenshot has Apple's silhouette.
#[test]
fn the_named_emoji_face_is_the_one_the_cascade_was_already_finding() {
    let mut a = atlas();
    let Some(cascaded) = colour_face(&mut a, '🔥') else {
        eprintln!("no colour emoji face on this machine; skipping");
        return;
    };
    let named = a
        .fonts_mut()
        .resolve_in_emoji_face('🔥')
        .expect("the named face has no fire emoji");
    assert_eq!(
        a.fonts().font(cascaded).family(),
        a.fonts().font(named.font).family(),
        "the named face and the cascade disagree; naming it changes pixels, not just \
         determinism"
    );
}

/// Below the emoji-presentation floor nothing moves. `→ ™ ⚠` keep whatever face the
/// cascade gave them today, so no existing golden can move because of part 5.
#[test]
fn a_text_presentation_character_is_left_to_the_cascade() {
    let mut a = atlas();
    for c in ['→', '™', '⚠', '✓', '▶'] {
        let index = a.index_for(c, Style::Regular, 0);
        assert_eq!(
            index & COLOUR_BIT,
            0,
            "{c:?} was promoted to colour; it is text by default"
        );
    }
    assert!(
        !a.has_colour_page(),
        "text-presentation characters opened a colour page"
    );
}

/// A variation selector is an explicit request for the colour spelling, and `⚠️` is
/// how a real stream spells it. Without the promotion this stays the text family's
/// monochrome glyph — correct for a bare `⚠`, wrong here.
#[test]
fn an_emoji_presentation_selector_promotes_a_text_character_to_colour() {
    let mut a = atlas();
    if colour_face(&mut a, '🔥').is_none() {
        eprintln!("no colour emoji face on this machine; skipping");
        return;
    }
    let marks = ['\u{FE0F}', '\0', '\0'];
    for c in ['⚠', '❤', '⭐'] {
        let plain = a.index_for(c, Style::Regular, 0);
        assert_eq!(plain & COLOUR_BIT, 0, "bare {c:?} must stay text");
        let promoted = a.index_for_cluster(c, &marks, Style::Regular, 0);
        assert_ne!(
            promoted & COLOUR_BIT,
            0,
            "{c:?} + VS16 did not reach the colour store"
        );
    }
}

/// A full colour page is not fatal, exactly as a full coverage sheet is not: the
/// emoji draws blank and the counter says so.
#[test]
fn a_full_colour_page_reports_itself_instead_of_panicking() {
    let mut a = atlas().with_colour_size(16);
    if colour_face(&mut a, '🔥').is_none() {
        eprintln!("no colour emoji face on this machine; skipping");
        return;
    }
    // 16² cannot hold a single ~40 px emoji.
    let index = a.index_for('🔥', Style::Regular, 0);
    assert_eq!(index, BLANK_INDEX);
    assert_eq!(a.colour_pack_failures(), 1);
    assert_eq!(a.colour_pictures(), 0);
}
