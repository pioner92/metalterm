use super::*;

/// Every printable ASCII except the space, which is legitimately blank.
fn ink_per_char(fonts: FontSet) -> Vec<(char, u32)> {
    let mut atlas = Atlas::new(fonts);
    let mut out = Vec::new();
    for c in '!'..='~' {
        let index = atlas.index_for(c, Style::Regular, 0);
        let ink: u32 = atlas
            .take_uploads()
            .iter()
            .flat_map(|u| u.coverage.iter())
            .map(|&v| u32::from(v))
            .sum();
        out.push((c, if index == BLANK_INDEX { 0 } else { ink }));
    }
    out
}

#[test]
fn an_uninstalled_family_still_draws_every_printable_character() {
    let fonts = FontSet::preferred(Some("NoSuchFontFamilyXYZ"), 14.0, 2.0)
        .expect("the fallback produced no font set at all — this is the blank grid");
    println!(
        "'NoSuchFontFamilyXYZ' resolved to {}",
        fonts.primary().family()
    );
    let blank: Vec<char> = ink_per_char(fonts)
        .into_iter()
        .filter(|&(_, ink)| ink == 0)
        .map(|(c, _)| c)
        .collect();
    assert!(
        blank.is_empty(),
        "an uninstalled `font.family` left {} of 94 printable characters with no ink: \
          {blank:?}",
        blank.len()
    );
}

/// A typed proportional family cannot become the metric authority, but the fallback
/// still has to draw every printable character.
#[test]
fn a_proportional_family_falls_back_and_still_draws_every_printable_character() {
    if Font::with_family("Helvetica", 14.0, 2.0).is_err() {
        eprintln!("Helvetica unavailable; skipping");
        return;
    }
    let fonts = FontSet::preferred(Some("Helvetica"), 14.0, 2.0).expect("Helvetica opened");
    assert_ne!(
        fonts.primary().family(),
        "Helvetica",
        "the proportional face became the grid metric authority"
    );
    let blank: Vec<char> = ink_per_char(fonts)
        .into_iter()
        .filter(|&(_, ink)| ink == 0)
        .map(|(c, _)| c)
        .collect();
    assert!(
        blank.is_empty(),
        "a rejected proportional `font.family` left {} of 94 printable characters with no ink: \
          {blank:?}",
        blank.len()
    );
}
