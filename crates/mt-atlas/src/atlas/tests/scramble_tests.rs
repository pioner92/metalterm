use super::*;

fn atlas() -> Atlas {
    Atlas::new(FontSet::new(15.0, 2.0).expect("no usable monospace font"))
}

/// The handoff says 36 in three places. It is 39, and using 36 would make three
/// glyphs unreachable through `hash % count`.
#[test]
fn the_alphabet_length_is_derived_not_assumed() {
    assert_eq!(SCRAMBLE_ALPHABET.chars().count(), 39);
    assert_ne!(SCRAMBLE_ALPHABET.chars().count(), 36);
    // Spot-check the tail the handoff's count would have hidden.
    let chars: Vec<char> = SCRAMBLE_ALPHABET.chars().collect();
    assert_eq!(&chars[36..], &['F', 'X', 'Z']);
}

#[test]
fn the_strip_is_contiguous_and_uniformly_spaced() {
    let mut a = atlas();
    let strip = a.build_scramble_strip(18.0, 48.0);
    assert_eq!(strip.count, 39);
    assert!(
        strip.stride > strip.cell_uv[0],
        "stride must leave a gutter"
    );

    // The whole strip must stay inside the atlas.
    let right = strip.origin[0] + strip.stride * strip.count as f32;
    assert!(right <= 1.0, "strip runs past the atlas edge at {right}");
    assert!(strip.origin[1] + strip.cell_uv[1] <= 1.0);
}

#[test]
fn the_strip_uploads_as_a_single_region() {
    let mut a = atlas();
    a.build_scramble_strip(18.0, 48.0);
    let uploads = a.take_uploads();
    assert_eq!(uploads.len(), 1, "the strip should be one blit, not 39");
    let u = &uploads[0];
    assert_eq!(u.coverage.len(), (u.width * u.height) as usize);
    assert_eq!(u.width, (18 + STRIP_GUTTER) * 39);
}

#[test]
fn every_strip_cell_has_ink() {
    // A blank cell in the strip means a glyph failed to rasterize or landed outside
    // its box, and the morph would flicker to nothing for that index.
    let mut a = atlas();
    a.build_scramble_strip(18.0, 48.0);
    let uploads = a.take_uploads();
    let u = &uploads[0];
    let (cw, stride) = (18u32, 18 + STRIP_GUTTER);
    for i in 0..39u32 {
        let ink: u32 = (0..u.height)
            .flat_map(|y| (0..cw).map(move |x| (x, y)))
            .map(|(x, y)| u32::from(u.coverage[(y * u.width + i * stride + x) as usize]))
            .sum();
        assert!(ink > 0, "strip cell {i} is blank");
    }
}

#[test]
fn the_gutter_between_strip_cells_is_clear() {
    // Wide glyphs like '%' fill their whole advance, so the cells themselves may be
    // ink to the edge. What must be clear is the gutter, which is what linear
    // sampling reaches past a cell boundary.
    let mut a = atlas();
    a.build_scramble_strip(18.0, 48.0);
    let uploads = a.take_uploads();
    let u = &uploads[0];
    let (cw, stride) = (18u32, 18 + STRIP_GUTTER);
    for i in 0..39u32 {
        for g in 0..STRIP_GUTTER {
            let x = i * stride + cw + g;
            let ink: u32 = (0..u.height)
                .map(|y| u32::from(u.coverage[(y * u.width + x) as usize]))
                .sum();
            assert_eq!(ink, 0, "gutter column {g} after cell {i} has ink");
        }
    }
}

#[test]
fn the_quad_places_the_strip_where_a_real_glyph_would_sit() {
    let mut a = atlas();
    let baseline = (a.font().baseline() * a.font().scale()).round() as f32;
    let strip = a.build_scramble_strip(18.0, 48.0);
    assert_eq!(strip.quad_offset, [0.0, -baseline]);
    assert_eq!(strip.quad_size, [18.0, 48.0]);
}
