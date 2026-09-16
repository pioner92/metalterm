use super::*;

fn feed_layout(input: &[u8], layout: usize) -> Term {
    let mut term = Term::new(32, 2);
    match layout {
        0 => term.advance(input, 0),
        1 => {
            for byte in input {
                term.advance(std::slice::from_ref(byte), 0);
            }
        }
        _ => {
            let split = layout - 1;
            term.advance(&input[..split], 0);
            term.advance(&input[split..], 0);
        }
    }
    term
}

fn row_text(term: &Term) -> String {
    (0..term.cols())
        .map(|col| term.cell(col, 0).map_or(' ', |cell| cell.ch))
        .collect::<String>()
        .trim_end()
        .to_owned()
}

#[test]
fn charset_state_is_compact_and_has_pinned_defaults() {
    use std::mem::size_of;

    assert!(size_of::<CharsetState>() <= 4);
    assert_eq!(size_of::<CharsetState>(), 2);
    assert_eq!(size_of::<crate::screen::Cell>(), 12);
    assert_eq!(size_of::<crate::SourceCell>(), 40);
    assert_eq!(size_of::<Screen>(), 576);
    // Progress/reset generations and the authoritative command-completion scalar add 48
    // bytes to the per-session terminal model without adding heap ownership.
    assert_eq!(size_of::<TermState>(), 2848);
    assert_eq!(size_of::<Term>(), 4280);

    let state = CharsetState::default();
    for slot in [
        CharsetSlot::G0,
        CharsetSlot::G1,
        CharsetSlot::G2,
        CharsetSlot::G3,
    ] {
        assert_eq!(state.designation(slot), Charset::Utf8);
    }
    assert_eq!(state.gl(), CharsetSlot::G0);
    assert_eq!(state.gr(), CharsetSlot::G2);
    assert_eq!(state.single_shift(), None);
}

#[test]
fn packed_fields_are_independent() {
    let mut state = CharsetState::default();
    state.designate(CharsetSlot::G0, Charset::Ascii);
    state.designate(CharsetSlot::G1, Charset::British);
    state.designate(CharsetSlot::G2, Charset::DecSpecial);
    state.designate(CharsetSlot::G3, Charset::Ascii);
    state.set_gl(CharsetSlot::G3);
    state.set_gr(CharsetSlot::G1);
    state.set_single_shift(Some(CharsetSlot::G2));

    assert_eq!(state.designation(CharsetSlot::G0), Charset::Ascii);
    assert_eq!(state.designation(CharsetSlot::G1), Charset::British);
    assert_eq!(state.designation(CharsetSlot::G2), Charset::DecSpecial);
    assert_eq!(state.designation(CharsetSlot::G3), Charset::Ascii);
    assert_eq!(state.gl(), CharsetSlot::G3);
    assert_eq!(state.gr(), CharsetSlot::G1);
    assert_eq!(state.single_shift(), Some(CharsetSlot::G2));

    state.set_single_shift(None);
    assert_eq!(state.single_shift(), None);
}

#[test]
fn every_pinned_designation_reaches_the_named_slot_for_every_feed_layout() {
    let cases: &[(&[u8], CharsetSlot, Charset)] = &[
        (b"\x1b(B", CharsetSlot::G0, Charset::Ascii),
        (b"\x1b(A", CharsetSlot::G0, Charset::British),
        (b"\x1b(0", CharsetSlot::G0, Charset::DecSpecial),
        (b"\x1b)B", CharsetSlot::G1, Charset::Ascii),
        (b"\x1b)A", CharsetSlot::G1, Charset::British),
        (b"\x1b)0", CharsetSlot::G1, Charset::DecSpecial),
        (b"\x1b*B", CharsetSlot::G2, Charset::Ascii),
        (b"\x1b*A", CharsetSlot::G2, Charset::British),
        (b"\x1b*0", CharsetSlot::G2, Charset::DecSpecial),
        (b"\x1b+B", CharsetSlot::G3, Charset::Ascii),
        (b"\x1b+A", CharsetSlot::G3, Charset::British),
        (b"\x1b+0", CharsetSlot::G3, Charset::DecSpecial),
    ];

    for &(input, slot, expected) in cases {
        for layout in 0..=input.len() {
            let term = feed_layout(input, layout);
            assert_eq!(
                term.state.charset.designation(slot),
                expected,
                "input={input:?} layout={layout}"
            );
        }
    }
}

#[test]
fn unsupported_and_malformed_designators_leave_prior_state_and_recover() {
    let cases: &[(&[u8], CharsetSlot, Charset)] = &[
        (b"\x1b(A\x1b(C#", CharsetSlot::G0, Charset::British),
        (
            b"\x1b)0\x1b)1\x0eq\x0f",
            CharsetSlot::G1,
            Charset::DecSpecial,
        ),
        (b"\x1b*A\x1b*2\x1bN#", CharsetSlot::G2, Charset::British),
        (b"\x1b+0\x1b+?\x1bOq", CharsetSlot::G3, Charset::DecSpecial),
        (b"\x1b(0\x1b,Bq", CharsetSlot::G0, Charset::DecSpecial),
        (
            b"\x1b)0\x1b-A\x0eq\x0f",
            CharsetSlot::G1,
            Charset::DecSpecial,
        ),
        (b"\x1b(A\x1b((B#", CharsetSlot::G0, Charset::British),
        (b"\x1b(0\x1bBq", CharsetSlot::G0, Charset::DecSpecial),
        (b"\x1b(A\x1b(\x18#", CharsetSlot::G0, Charset::British),
        (b"\x1b(0\x1b(\x1b(Bq", CharsetSlot::G0, Charset::Ascii),
        (b"\x1b(0\x1b(qq", CharsetSlot::G0, Charset::DecSpecial),
    ];

    for &(input, slot, expected) in cases {
        for layout in 0..=input.len() {
            let term = feed_layout(input, layout);
            assert_eq!(
                term.state.charset.designation(slot),
                expected,
                "input={input:?} layout={layout}"
            );
        }
    }
}

#[test]
fn seven_bit_shifts_are_deferred_and_raw_c1_bytes_remain_replacements() {
    let mut term = Term::new(16, 2);
    term.advance(b"\x1b*0\x1b+0\x1bNq\x1bOq\x8eq\x8fq", 0);

    assert_eq!(row_text(&term), "qq�q�q");
    assert!(!term.state.shifted_out);
    assert_eq!(term.state.charset.gl(), CharsetSlot::G0);
    assert_eq!(term.state.charset.gr(), CharsetSlot::G2);
    assert_eq!(term.state.charset.single_shift(), None);
    assert_eq!(
        term.state.charset.designation(CharsetSlot::G2),
        Charset::DecSpecial
    );
    assert_eq!(
        term.state.charset.designation(CharsetSlot::G3),
        Charset::DecSpecial
    );
}

#[test]
fn legacy_g0_g1_dec_graphics_corpus_is_feed_boundary_invariant() {
    let cases: &[(&[u8], &str)] = &[(b"\x1b(0q\x1b(Bq", "─q"), (b"\x1b)0\x0eq\x0fq", "─q")];

    for &(input, expected) in cases {
        for layout in 0..=input.len() {
            let term = feed_layout(input, layout);
            assert_eq!(row_text(&term), expected, "input={input:?} layout={layout}");
        }
    }
}
