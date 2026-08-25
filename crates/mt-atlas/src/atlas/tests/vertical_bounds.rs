use super::*;

const REQUESTED: [&str; 5] = ["JetBrains Mono", "SF Mono", "Menlo", "Fira Code", "Iosevka"];

/// Exercises real CoreText coverage, not just font tables. The transparent outer rows
/// prove that the CoreGraphics bitmap captured the whole shape; a non-zero edge would
/// mean an ascender, descender, CJK glyph or combining mark was cut at rasterization.
#[test]
fn requested_font_matrix_keeps_text_ink_away_from_raster_edges() {
    let mut exercised = 0;
    for family in REQUESTED {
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
                    let mut atlas = Atlas::new(fonts);

                    for style in [
                        Style::Regular,
                        Style::Bold,
                        Style::Italic,
                        Style::BoldItalic,
                    ] {
                        check_character(&mut atlas, 'H', style, family, size, scale, line_height);
                        check_character(&mut atlas, 'g', style, family, size, scale, line_height);
                    }
                    check_character(
                        &mut atlas,
                        '水',
                        Style::Regular,
                        family,
                        size,
                        scale,
                        line_height,
                    );

                    let marks = ['\u{0301}', '\u{0323}', '\0'];
                    let index = atlas.index_for_cluster('e', &marks, Style::Regular, 0);
                    assert_ne!(index, BLANK_INDEX, "combining cluster drew blank");
                    let upload = atlas
                        .take_uploads()
                        .pop()
                        .expect("combining cluster produced no coverage upload");
                    assert_transparent_guard(
                        &upload,
                        family,
                        size,
                        scale,
                        line_height,
                        "e + acute + dot below",
                    );
                    exercised += 1;
                }
            }
        }
    }

    assert!(exercised > 0, "none of the requested fonts is installed");
}

fn check_character(
    atlas: &mut Atlas,
    c: char,
    style: Style,
    family: &str,
    size: i32,
    scale: f64,
    line_height: f64,
) {
    let index = atlas.index_for(c, style, 0);
    assert_ne!(index, BLANK_INDEX, "{family} {c:?} {style:?} drew blank");
    assert_eq!(index & COLOUR_BIT, 0, "{c:?} unexpectedly used colour");
    let entry = atlas.entries()[index as usize];
    let upload = atlas
        .take_uploads()
        .pop()
        .unwrap_or_else(|| panic!("{family} {c:?} {style:?} produced no coverage upload"));
    assert_transparent_guard(
        &upload,
        family,
        size,
        scale,
        line_height,
        &format!("{c:?} {style:?}"),
    );

    let (first, last) = ink_row_bounds(&upload).expect("coverage upload is transparent");
    let primary = atlas.font();
    let baseline = primary.baseline() * scale;
    let cell_height = primary.cell_height() * scale;
    let top = baseline + f64::from(entry.offset[1]) + first as f64;
    let bottom = baseline + f64::from(entry.offset[1]) + (last + 1) as f64;
    assert!(
        top >= -0.01 && bottom <= cell_height + 0.01,
        "{family} {size}pt @{scale}x {line_height:.2}× {c:?} {style:?} ink \
         {top:.2}..{bottom:.2}px escapes a {cell_height:.2}px row \
         (baseline {baseline:.2}px)"
    );
}

fn assert_transparent_guard(
    upload: &Upload,
    family: &str,
    size: i32,
    scale: f64,
    line_height: f64,
    label: &str,
) {
    let width = upload.width as usize;
    let height = upload.height as usize;
    assert!(
        width >= 3 && height >= 3,
        "{label} has no padded raster box"
    );
    let top = &upload.coverage[..width];
    let bottom = &upload.coverage[(height - 1) * width..height * width];
    let top_clear = top.iter().all(|&alpha| alpha == 0);
    let bottom_clear = bottom.iter().all(|&alpha| alpha == 0);
    let sides_clear = (0..height).all(|row| {
        upload.coverage[row * width] == 0 && upload.coverage[row * width + width - 1] == 0
    });
    assert!(
        top_clear && bottom_clear && sides_clear,
        "{family} {size}pt @{scale}x {line_height:.2}× {label} touches its raster edge and may be clipped \
         (top_clear={top_clear}, bottom_clear={bottom_clear}, sides_clear={sides_clear})"
    );
}

fn ink_row_bounds(upload: &Upload) -> Option<(usize, usize)> {
    let width = upload.width as usize;
    let height = upload.height as usize;
    let has_ink = |row: usize| {
        upload.coverage[row * width..(row + 1) * width]
            .iter()
            .any(|&alpha| alpha != 0)
    };
    let first = (0..height).find(|&row| has_ink(row))?;
    let last = (first..height).rfind(|&row| has_ink(row))?;
    Some((first, last))
}
