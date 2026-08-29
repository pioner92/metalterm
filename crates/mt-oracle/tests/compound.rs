//! **Pass 4 — compound behaviour. Session R6.**
mod engines;
use engines::{Trio, text_of};

#[test]
fn smoke_the_harness_drives_all_three() {
    let mut t = Trio::new(10, 4);
    t.feed(b"hello\r\nworld");
    let (mt, rio, wez) = t.text();
    assert_eq!(mt, rio, "mt vs rio");
    assert_eq!(mt, wez, "mt vs wez");
    t.resize(6, 4);
    let (mt, rio, wez) = t.text();
    println!("mt {mt:?}\nrio {rio:?}\nwez {wez:?}");
    let (hm, hr, hw) = t.history();
    println!("history mt {hm:?} rio {hr:?} wez {hw:?}");
    println!("cursors {:?}", t.cursors());
    println!("ink {:?}", text_of(&t.mt_rows()));
}

// ---------------------------------------------------------------- 1. resize + scrollback ---
//
// The two parts are known good separately: `oracle.rs`'s A3 compares scrollback content and its
// rewrap axis compares a resize. What neither asks is what the **order** does — whether a line
// already pushed into history is reflowed by a later resize the way a line still on screen is.
// So the test is a *commutation* test: the same twelve lines, laid down at one width and then
// narrowed, against the same twelve lines laid down at the narrow width from the start.

const LINES: usize = 12;

fn twelve_lines() -> Vec<u8> {
    // Deliberately longer than the narrow width, so the narrowing has to reflow rather than
    // merely re-index, and distinct per line so a lost or duplicated line is visible.
    (0..LINES)
        .flat_map(|i| {
            format!("{}{}\r\n", (b'A' + i as u8) as char, "0123456789".repeat(2)).into_bytes()
        })
        .collect()
}

/// The ink of history and viewport together: every non-blank character, history first. What a
/// resize is allowed to move and not allowed to destroy.
fn all_ink(t: &mut Trio) -> String {
    let (h, ..) = t.history();
    let mut out: String = h.concat();
    out.push_str(&text_of(&t.mt_rows()));
    out
}

fn ink_rio(t: &mut Trio) -> String {
    let (_, h, _) = t.history();
    let mut out: String = h.concat();
    out.push_str(&text_of(&t.rio_rows()));
    out
}

fn ink_wez(t: &mut Trio) -> String {
    let (_, _, h) = t.history();
    let mut out: String = h.concat();
    let rows = t.wez_rows();
    out.push_str(&text_of(&rows));
    out
}

#[test]
fn resize_after_scrollback_keeps_every_character_the_same_stream_keeps_without_it() {
    let bytes = twelve_lines();

    // Order A: write first, then narrow. History is already deep when the resize arrives.
    let mut a = Trio::new(24, 4);
    a.feed(&bytes);
    let (deep_h, ..) = a.history();
    assert!(
        deep_h.len() >= 8,
        "the stream must actually fill scrollback, got {}",
        deep_h.len()
    );
    a.resize(12, 4);

    // Order B: narrow first, then write. The same characters, never held at the wide width.
    let mut b = Trio::new(12, 4);
    b.feed(&bytes);

    // The surviving state, per engine and in its own terms — no engine is asked to agree with
    // another about *columns*, only with itself about characters.
    assert_eq!(
        all_ink(&mut a),
        all_ink(&mut b),
        "mt-core: narrowing after the fact lost or gained ink"
    );
    assert_eq!(ink_rio(&mut a), ink_rio(&mut b), "rio");
    assert_eq!(ink_wez(&mut a), ink_wez(&mut b), "wezterm");

    // And the three agree with each other on what that ink is, which is the differential half.
    assert_eq!(
        all_ink(&mut a),
        ink_rio(&mut a),
        "mt vs rio after the narrowing"
    );
    assert_eq!(
        all_ink(&mut a),
        ink_wez(&mut a),
        "mt vs wezterm after the narrowing"
    );

    // **The control, and it is the whole reason this is a compound test rather than two.**
    // Ink is invariant across the resize, so an ink comparison alone would pass with the
    // resize deleted — it would be measuring nothing. The *shape* is what the resize moves:
    // run order A without narrowing and its rows must differ from B's, or the operation
    // under test is inert and every assertion above is `0 vs 0`.
    let mut unresized = Trio::new(24, 4);
    unresized.feed(&bytes);
    let (uh, ..) = unresized.history();
    let (bh, ..) = b.history();
    assert_eq!(
        all_ink(&mut unresized),
        all_ink(&mut b),
        "ink really is invariant here"
    );
    assert_ne!(
        uh, bh,
        "the narrowing changed no row shape, so this test would pass with the resize removed"
    );
    // Measured, not predicted: each line is 21 columns, so 24 wide holds it on one row and 12
    // wide takes two — 9 history rows against 21, with four of the rows always on screen.
    assert_eq!(
        (uh.len(), bh.len()),
        (9, 21),
        "the row counts the two widths produce"
    );
}

// ---------------------------------------------------------------- 2. alt-screen + resize ---
//
// `?1049` saves the primary screen and hands the child a blank one; a resize while the alt
// screen is up is the case a full-screen program actually produces — you drag the window while
// `vim` is running. The compound question is what the *saved* screen is when it comes back:
// the geometry it was saved at, or the geometry in force when it is restored.

//
// **Measured answer, and it is not the one the axis was written expecting: the two operations
// commute.** All three engines put the returned primary in the same place whether the resize
// falls before `?1049h`, between it and `?1049l`, or after the return. That is a result, not a
// non-result — but it is exactly the shape METHOD §6 warns about, so the reading carries a knob:
// with the resize removed the answer changes, which is what says the resize is being read at
// all.
//
// **And it found a divergence that only the compound can see.** rio restores the primary two
// rows lower than mt-core and wezterm do — but *only* when a resize is somewhere in the stream.
// With `?1049h`/`?1049l` and no resize at all, all three agree cell for cell. So neither half of
// this axis can produce it: it takes the pair. 2–1 with us in the majority and the two agreeing
// engines from unrelated lineages, so it convicts nobody here; filed as a Pass-4 observation.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Order {
    /// Narrow while the primary is live, then visit the alt screen.
    Before,
    /// Narrow while the alt screen is up — the case a window drag over `vim` produces.
    Inside,
    /// Narrow after the primary has already come back.
    After,
    /// The knob: the same excursion with no resize at all.
    NoResize,
}

fn alt_excursion(order: Order) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut t = Trio::new(20, 6);
    t.feed(b"primary one\r\nprimary two\r\nprimary three\r\n");
    if order == Order::Before {
        t.resize(10, 6);
    }
    t.feed(b"\x1b[?1049h");
    t.feed(b"ALTERNATE SCREEN CONTENT\r\nsecond alt row\r\n");
    if order == Order::Inside {
        t.resize(10, 6);
    }
    t.feed(b"\x1b[?1049l");
    if order == Order::After {
        t.resize(10, 6);
    }
    t.text()
}

#[test]
fn the_alt_screen_and_a_resize_commute_and_rio_is_the_one_that_puts_it_elsewhere() {
    let (mt_before, rio_before, wez_before) = alt_excursion(Order::Before);
    let (mt_inside, rio_inside, wez_inside) = alt_excursion(Order::Inside);
    let (mt_after, rio_after, wez_after) = alt_excursion(Order::After);
    let (mt_none, rio_none, wez_none) = alt_excursion(Order::NoResize);

    // The state that must **not** survive, and the one that must. Neither part of this axis
    // can be asked alone: a resize test has one screen, an alt-screen test has one geometry.
    for (name, rows) in [
        ("mt/before", &mt_before),
        ("mt/inside", &mt_inside),
        ("mt/after", &mt_after),
        ("rio/inside", &rio_inside),
        ("wez/inside", &wez_inside),
    ] {
        assert!(
            !rows.concat().contains("ALTERNATE"),
            "{name}: the alt screen leaked into the primary: {rows:?}"
        );
        assert!(
            rows.concat().contains("primary"),
            "{name}: the primary did not come back: {rows:?}"
        );
    }

    // The compound reading itself: where the resize falls does not change the answer, in any
    // of the three engines.
    assert_eq!(
        mt_before, mt_inside,
        "mt-core: the resize did not commute across `?1049h`"
    );
    assert_eq!(
        mt_before, mt_after,
        "mt-core: the resize did not commute across `?1049l`"
    );
    assert_eq!(
        rio_before, rio_inside,
        "rio: the resize did not commute across `?1049h`"
    );
    assert_eq!(
        wez_before, wez_inside,
        "wezterm: the resize did not commute across `?1049h`"
    );

    // **The knob, and without it every assertion above is `0 vs 0`.** Delete the resize and the
    // returned primary is a different grid; that is what says these comparisons are reading the
    // resize rather than agreeing about a constant.
    assert_ne!(
        mt_before, mt_none,
        "the resize changed nothing at all, so the commutation above is vacuous"
    );
    assert_ne!(rio_before, rio_none, "rio: same");
    assert_ne!(wez_before, wez_none, "wezterm: same");

    // The differential half. mt-core and wezterm — unrelated lineages — agree on every order;
    // rio puts the returned primary two rows lower, with or without a resize, so the
    // divergence belongs to `?1049`'s restore and not to the compound at all.
    for (order, mine, wez) in [
        ("before", &mt_before, &wez_before),
        ("inside", &mt_inside, &wez_inside),
        ("after", &mt_after, &wez_after),
        ("none", &mt_none, &wez_none),
    ] {
        assert_eq!(
            mine, wez,
            "{order}: mt-core and wezterm must agree about the returned primary"
        );
    }
    for (order, mine, rio) in [
        ("before", &mt_before, &rio_before),
        ("inside", &mt_inside, &rio_inside),
        ("after", &mt_after, &rio_after),
    ] {
        assert_ne!(
            mine, rio,
            "{order}: rio now agrees with us, so the characterisation above is stale — re-read it"
        );
    }
    // **And this is the line that makes the divergence a *compound* one rather than `?1049`'s.**
    // With no resize anywhere in the stream, rio restores the primary exactly where we and
    // wezterm do. It is the pair that separates them, not either half.
    assert_eq!(
        &mt_none, &rio_none,
        "rio disagrees with us without a resize too, so the divergence is `?1049`'s alone and \
         this test is claiming more than it measures"
    );
    println!("inside mt  {mt_inside:?}\ninside rio {rio_inside:?}\nnone   mt  {mt_none:?}");
}

// -------------------------------------------------------------------- 3. tabs + wrap ---
//
// Two operations neither part can pose alone. Tab stops are set once and used later, so the
// state that survives between them is the stop table itself; autowrap decides what `HT` does
// when there is no stop left to the right. The compound is: **set custom stops, narrow the
// screen under them, then tab.** A stop that is now past the right edge is the case, and the
// engines have to say the same thing about it or someone is guessing.

/// Where the cursor lands after each `HT`, in all three engines.
type CursorTriplet = ((u16, u16), (u16, u16), (u16, u16));

fn tab_walk(t: &mut Trio, count: usize) -> Vec<CursorTriplet> {
    (0..count)
        .map(|_| {
            t.feed(b"\t");
            t.cursors()
        })
        .collect()
}

#[test]
fn tab_stops_set_before_a_narrowing_are_still_the_stops_after_it() {
    // `\e[3g` clears every stop; `\eH` sets one where the cursor is. Stops at 5, 11 and 17 —
    // the last two land outside the narrowed screen, which is the whole question.
    let setup = b"\x1b[3g\x1b[6G\x1bH\x1b[12G\x1bH\x1b[18G\x1bH\x1b[?7h\x1b[1G";

    let mut wide = Trio::new(20, 4);
    wide.feed(setup);
    let wide_walk = tab_walk(&mut wide, 4);

    let mut narrowed = Trio::new(20, 4);
    narrowed.feed(setup);
    narrowed.resize(10, 4);
    narrowed.feed(b"\x1b[1G");
    let narrow_walk = tab_walk(&mut narrowed, 4);

    println!("wide   {wide_walk:?}");
    println!("narrow {narrow_walk:?}");

    // The differential reading, per step and per engine.
    for (i, (m, r, w)) in wide_walk.iter().enumerate() {
        assert_eq!(m, r, "20 wide, HT #{i}: mt-core vs rio");
        assert_eq!(m, w, "20 wide, HT #{i}: mt-core vs wezterm");
    }
    for (i, (m, r, w)) in narrow_walk.iter().enumerate() {
        assert_eq!(m, r, "10 wide after the narrowing, HT #{i}: mt-core vs rio");
        assert_eq!(
            m, w,
            "10 wide after the narrowing, HT #{i}: mt-core vs wezterm"
        );
    }

    // `HT` never wraps, whatever DECAWM says — the state that must survive the pair is the
    // *row*. This is the assertion the two halves cannot make separately: a tab test at one
    // width never reaches a stop that has gone off the edge.
    for (i, (m, ..)) in narrow_walk.iter().enumerate() {
        assert_eq!(m.1, 0, "HT #{i} moved the cursor off row 0 — `HT` wrapped");
        assert!(
            m.0 < 10,
            "HT #{i} left the cursor at column {} of a 10-column screen",
            m.0
        );
    }

    // **The knob: the stops have to be the custom ones, not the every-eighth default.** Run the
    // identical walk with the stop table left alone and the columns must differ, or this test is
    // measuring `HT`'s default and would pass with `\e[3g` and both `\eH`s deleted.
    let mut default_stops = Trio::new(20, 4);
    default_stops.feed(b"\x1b[?7h\x1b[1G");
    let default_walk = tab_walk(&mut default_stops, 4);
    println!("default {default_walk:?}");
    assert_ne!(
        wide_walk.iter().map(|x| x.0).collect::<Vec<_>>(),
        default_walk.iter().map(|x| x.0).collect::<Vec<_>>(),
        "the custom stops changed nothing, so this test is reading the default table"
    );
}

// ------------------------------------------------------------------- 4. OSC + reset ---
//
// **Scope, stated before the numbers: this axis is two-witness, not three.** rio's title and
// hyperlink both leave the engine through its `EventListener`, and the harness holds a
// `VoidListener` — the same `VoidListener` `oracle.rs` and `semantics.rs` hold — so rio cannot
// be read on OSC state at all. It is `Absent`, not agreement. mt-core and wezterm are unrelated
// lineages, so a two-way disagreement here still means something; a two-way *agreement* is
// weaker than the three-way ones above and is written down as such.
//
// The compound: OSC installs state that lives outside the grid, `RIS` and `DECSTR` are the two
// resets, and which of them is supposed to take that state down is exactly what neither an OSC
// test nor a reset test can settle alone.

fn osc_state(stream: &[u8]) -> (String, String, Vec<String>, Vec<String>) {
    let mut t = Trio::new(20, 4);
    t.feed(stream);
    let (mt_rows, _, wez_rows) = t.text();
    (
        t.mt.state.title.clone(),
        t.wez.get_title().to_string(),
        mt_rows,
        wez_rows,
    )
}

#[test]
fn neither_reset_takes_the_title_down_and_only_one_takes_the_screen() {
    const TITLE: &str = "metalterm oracle";
    const SET: &[u8] = b"\x1b]0;metalterm oracle\x07visible text";

    let (mt_set, wez_set, ..) = osc_state(SET);
    assert_eq!(
        mt_set, TITLE,
        "the title never arrived, so nothing below is read"
    );
    assert_eq!(wez_set, TITLE, "wezterm's title never arrived");

    // `RIS`, a full reset, and `DECSTR`, a soft one — the two resets, on the same OSC state.
    let (mt_ris, wez_ris, ris_rows, wez_ris_rows) =
        osc_state(b"\x1b]0;metalterm oracle\x07visible text\x1bc");
    let (mt_str, wez_str, str_rows, wez_str_rows) =
        osc_state(b"\x1b]0;metalterm oracle\x07visible text\x1b[!p");
    // The other order: reset first, OSC after. The title must stand in both.
    let (mt_then, wez_then, ..) = osc_state(b"\x1bcvisible text\x1b]0;metalterm oracle\x07");

    println!("RIS    mt {mt_ris:?} wez {wez_ris:?} rows {ris_rows:?}");
    println!("DECSTR mt {mt_str:?} wez {wez_str:?} rows {str_rows:?}");

    // **The measured answer, and it is not the one the sequence names suggest: neither reset
    // touches the title, in either engine.** Two unrelated lineages agreeing, and the reading
    // is only worth that much because the knob below shows the resets are being executed.
    assert_eq!(
        mt_ris, wez_ris,
        "`RIS`: mt-core and wezterm must agree about the title"
    );
    assert_eq!(
        mt_str, wez_str,
        "`DECSTR`: mt-core and wezterm must agree about the title"
    );
    assert_eq!(
        mt_ris, TITLE,
        "`RIS` took the title down in mt-core and wezterm keeps it"
    );
    assert_eq!(mt_str, TITLE, "`DECSTR` took the title down");
    assert_eq!(
        (mt_then.as_str(), wez_then.as_str()),
        (TITLE, TITLE),
        "a title set after `RIS`"
    );

    // **The knob, and this axis needed a second piece of state to get one.** The title alone
    // reads the same under both resets, which is indistinguishable from a reset that never ran
    // — METHOD §6's `0 vs 0` exactly. The screen separates them: `RIS` clears it, `DECSTR` does
    // not, in both engines. So both sequences reach the engine, and the title's survival is a
    // reading rather than an absence.
    assert!(
        !ris_rows.concat().contains("visible text"),
        "`RIS` did not clear the screen: {ris_rows:?}"
    );
    assert!(
        str_rows.concat().contains("visible text"),
        "`DECSTR` cleared the screen: {str_rows:?}"
    );
    assert!(
        !wez_ris_rows.concat().contains("visible text"),
        "wezterm: `RIS` did not clear the screen"
    );
    assert!(
        wez_str_rows.concat().contains("visible text"),
        "wezterm: `DECSTR` cleared the screen"
    );
    assert_ne!(
        ris_rows, str_rows,
        "the two resets are the same reading on every axis measured"
    );
}

// -------------------------------------------------------- 5. reflow + wide unicode ---

/// Every cell of a grid that carries a wide character's *lead*, with the cell to its right.
/// A pair is intact when the lead is followed by its own continuation and split when it is not.
fn wide_pairs(rows: &[Vec<String>]) -> Vec<(usize, usize, String, String)> {
    let mut out = Vec::new();
    for (r, row) in rows.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            if cell.chars().next().is_some_and(|ch| "日本語".contains(ch)) {
                out.push((
                    r,
                    c,
                    cell.clone(),
                    row.get(c + 1).cloned().unwrap_or_default(),
                ));
            }
        }
    }
    out
}

#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_reflow_over_a_wide_pair() {
    for start in [1u16, 8, 17, 18, 19] {
        for narrow in [6u16, 9, 12] {
            let mut t = Trio::new(20, 4);
            t.feed(format!("\x1b[?7h\x1b[1;{start}Hab日cd").as_bytes());
            t.resize(narrow, 4);
            let (mt, rio, wez) = t.text();
            println!("start {start} -> {narrow}\n  mt  {mt:?}\n  rio {rio:?}\n  wez {wez:?}");
        }
    }
}

/// **Pass 4's one conviction of `mt-core`, and only the compound can reach it.**
///
/// Print `ab日cd` starting at column 18 of a 20-column screen: `日` does not fit in the one
/// column left, so all three engines leave that column blank and wrap the pair to the next row.
/// **Then narrow the screen.** rio and wezterm drop the blank as they reflow; mt-core carries it
/// into the reflowed row, so a line that reads `ab日 cd` everywhere else reads `ab 日 cd` here.
/// Measured at three target widths (`probe_reflow_over_a_wide_pair`):
///
/// ```text
/// before R7-02g:
/// 20 → 12   mt "     ab 日 cd"   rio "     ab日 cd "   wez "     ab日 cd "
/// 20 →  9   mt "b 日 cd   "      rio "b日 cd    "      wez "b日 cd    "
/// 20 →  6   mt "b 日 cd"         rio "b日 cd "         wez "b日 cd "
/// ```
///
/// **Inverted by `R7-02g` in the same change as the fix** (`REMEDIATION` §1.4), exactly as
/// the assertion's own message instructed: it now asserts three-engine agreement instead of
/// the one-column gap, and reddens if the spacer is ever carried again. Its companion —
/// `a_genuine_space_at_the_margin_is_kept_by_all_three` below — is what stops that agreement
/// being reachable by the wrong mechanism: a structural rule that drops any continued row's
/// trailing blank passes *this* test and fails that one. Without the pair, nothing in the
/// tree distinguishes the fix from the heuristic `R3j` measured wrong.
///
/// Two independent lineages against one, so this is a defect of ours under the consensus rule,
/// not a divergence. **It asserts the measured, wrong state on purpose** — the idiom
/// `semantics.rs` uses for every Pass-2 defect (`REMEDIATION` §0, fact 2): the suite stays green
/// while the defect stands and this test reddens the day it is fixed, which is when the row that
/// owns the fix inverts it. Neither half of the axis can produce it: at a fixed width the spacer
/// is correct, and a reflow with no wide character has no spacer to carry.
///
/// **Not asserted here, deliberately: which row the reflowed line lands on.** The three engines
/// anchor the viewport differently after a resize — rio scrolls it to the top, and mt-core and
/// wezterm part company at 6 columns — which is a second axis and is measured by
/// `the_alt_screen_and_a_resize_commute_and_rio_is_the_one_that_puts_it_elsewhere` above. This
/// test reads the row's *text*, wherever the row is.
#[test]
fn a_wide_pair_that_wrapped_leaves_mt_core_a_spacer_the_reflow_should_have_dropped() {
    for narrow in [6u16, 9, 12] {
        let mut t = Trio::new(20, 4);
        t.feed(b"\x1b[?7h\x1b[1;18Hab\xe6\x97\xa5cd");
        t.resize(narrow, 4);
        let (mt, rio, wez) = t.text();
        let line = |rows: &[String]| {
            rows.iter()
                .find(|r| r.contains('日'))
                .cloned()
                .unwrap_or_default()
                .trim_end()
                .to_string()
        };
        let (m, r, w) = (line(&mt), line(&rio), line(&wez));
        assert_eq!(
            r, w,
            "{narrow} wide: the two witnesses must agree before either convicts us"
        );
        assert!(
            r.contains("b日"),
            "{narrow} wide: the witnesses stopped dropping the spacer: {r:?}"
        );
        assert_eq!(
            m, r,
            "{narrow} wide: three-engine agreement — mt-core carried the spacer through the \
             reflow until `R7-02g` marked it at the write (`ext_flags::WIDE_SPACER`)"
        );
    }
}

/// **The other half of `R6-02`, and the reason the fix is a mark and not a rule.**
///
/// The same shape as the test above with **one printed space** in front of the pair: `ab `
/// then `日cd` from column 18 of a 20-column screen. `Screen`'s state after the two writes is
/// byte-for-byte identical — same `put_ext`, same pen, same `wrap_col`, same `now_ms` — so
/// no function of the reflow's input can tell this row from the one above. The *answers*
/// differ: here all three engines **keep** the space, measured 3-0 at 6, 9 and 12
/// (`INBOX-R3j.md` §3), and rio's and wezterm's mechanisms both explain why — rio drops only
/// cells typed `Wide::LeadingSpacer` (`grid/resize.rs:457`) and wezterm never writes a spacer
/// at all.
///
/// So this is the **positive control** for `ext_flags::WIDE_SPACER`, in METHOD §6's sense: it
/// is the reading that shows the new measure can say *no* as well as *yes*. A heuristic that
/// drops a continued row's trailing blank whenever the next row opens wide would close the
/// three widths above and open three fresh divergences here, on ordinary mixed Latin/CJK text
/// whose inter-word space lands on the margin — a shape output reaches constantly.
///
/// Landed by `R7-02g`; `R3j` ran it as a temporary probe, measured it, and deleted it,
/// because adding a test was outside that session's file list.
#[test]
fn a_genuine_space_at_the_margin_is_kept_by_all_three() {
    for narrow in [6u16, 9, 12] {
        let mut t = Trio::new(20, 4);
        // `ab` at columns 18-19, a **printed** space at column 20, then the pair wraps.
        t.feed(b"\x1b[?7h\x1b[1;18Hab \xe6\x97\xa5cd");
        t.resize(narrow, 4);
        let (mt, rio, wez) = t.text();
        let line = |rows: &[String]| {
            rows.iter()
                .find(|r| r.contains('日'))
                .cloned()
                .unwrap_or_default()
                .trim_end()
                .to_string()
        };
        let (m, r, w) = (line(&mt), line(&rio), line(&wez));
        assert_eq!(
            r, w,
            "{narrow} wide: the two witnesses must agree before either convicts us"
        );
        assert!(
            r.contains("b 日"),
            "{narrow} wide: the witnesses stopped keeping a genuine space — the control this \
             test exists to be is gone, and `WIDE_SPACER` would no longer be distinguishable \
             from a structural rule: {r:?}"
        );
        assert_eq!(
            m, r,
            "{narrow} wide: mt-core dropped a space a program printed. The spacer fix must key \
             on `ext_flags::WIDE_SPACER`, which only `print_char`'s deferred-wrap write sets — \
             any rule that reads the blank itself fails here while passing \
             `a_wide_pair_that_wrapped_leaves_mt_core_a_spacer_the_reflow_should_have_dropped`"
        );
    }
}

/// The invariant the same corpus carries, and it holds: **a wide pair is never split by a
/// reflow.** Whatever width it lands at, the lead is followed by its own continuation and the
/// character is still there exactly once.
#[test]
fn no_narrowing_splits_a_wide_pair_in_any_of_the_three_engines() {
    let (mut widths, mut seen, mut straddles) = (0, 0, 0);
    for start in [1u16, 8, 17, 18, 19] {
        for narrow in 4u16..=20 {
            let mut t = Trio::new(20, 4);
            t.feed(format!("\x1b[?7h\x1b[1;{start}Hab日cd").as_bytes());
            t.resize(narrow, 4);
            let wez_rows = t.wez_rows();
            for (name, rows) in [
                ("mt", t.mt_rows()),
                ("rio", t.rio_rows()),
                ("wez", wez_rows),
            ] {
                let pairs = wide_pairs(&rows);
                // **At most once, not exactly once, and the difference is measured rather than
                // assumed.** At 4 columns rio has already scrolled the pair out of the viewport
                // — `[["c","d"," "," "], …]` — which is a viewport question, not a split. The
                // `seen` tally below is what keeps "absent" from passing as "intact".
                assert!(
                    pairs.len() <= 1,
                    "{name}: start {start} -> {narrow}: the wide character appears {} times: \
                     {rows:?}",
                    pairs.len()
                );
                let Some((r, c, lead, next)) = pairs.first() else {
                    continue;
                };
                // **`R2x-05`, reproduced by this sweep and excluded by name, not by weakening
                // the invariant.** wezterm places a wide character in the last column itself
                // where mt-core and rio blank it and wrap the pair — so on wezterm alone a lead
                // with no continuation is that known one-sided divergence and not a split. The
                // exclusion is asserted rather than assumed: it must be wezterm, it must be the
                // last column, and the other two must have wrapped.
                if name == "wez" && *c + 1 == usize::from(narrow) {
                    assert_eq!(
                        next, "",
                        "wez: a last-column lead must have no cell to its right"
                    );
                    straddles += 1;
                    continue;
                }
                seen += 1;
                assert_eq!(
                    lead, "日",
                    "{name}: start {start} -> {narrow}: lead at ({r},{c})"
                );
                assert_eq!(
                    next, " ",
                    "{name}: start {start} -> {narrow}: the pair at ({r},{c}) lost its \
                     continuation to the reflow: {rows:?}"
                );
                assert!(
                    *c + 1 < usize::from(narrow),
                    "{name}: start {start} -> {narrow}: the lead sits at the last column with \
                     no room for its continuation"
                );
            }
            widths += 1;
        }
    }
    // The knob: the sweep really walked every width, so a `0 vs 0` here would be visible.
    assert_eq!(
        widths,
        5 * 17,
        "the sweep did not cover the widths it claims"
    );
    // **The knob.** `continue` on an absent pair is exactly how a sweep passes while reading
    // nothing, so the count of cases that actually carried one is asserted, not printed and
    // forgotten. Measured: 236 of 255.
    println!(
        "wide-pair integrity: 5 starting columns × 17 target widths × 3 engines = {}, \
         {seen} carried a visible intact pair, {straddles} were wezterm's known last-column \
         straddle (R2x-05)",
        5 * 17 * 3
    );
    assert!(
        seen > 200,
        "the sweep saw only {seen} live pairs of a possible {}",
        5 * 17 * 3
    );
    assert!(
        straddles > 0,
        "R2x-05 no longer reproduces here, so the exclusion above is dead"
    );
}

// -------------------------------------------------------------- 6. mouse + alt-screen ---
//
// The grid witnesses nothing here: mouse tracking is state the child sets and the *encoder*
// reads. So the reading is the bytes an event produces, on both engines, after the alt-screen
// round trip — `semantics.rs`'s L family idiom, driven through the compound instead of a mode
// string. The question neither half can ask: **`?1049` saves and restores the screen; does it
// save and restore the mouse modes with it?** Measured answer: no, in both engines, on all
// three orders, byte for byte.
//
// **The trap this axis walked into, written down because it produced a divergence that was not
// there.** wezterm writes its replies on another thread. Read straight after `mouse_event`, the
// buffer was empty on four probes of five and full on the fifth — and the fifth was the
// alt-screen case, so the first reading of this test said *"wezterm drops mouse modes set inside
// the alt screen and mt-core keeps them"*. It says nothing of the kind. `Replies::since` waits
// the same bounded 300 ms `semantics.rs`'s `wez_mouse_after` waits, and all three orders then
// agree. A witness answering "nothing" because nobody waited for it is METHOD §6's reader stuck
// at "no", and it is indistinguishable from an engine that declined.

use mt_core::mouse::{Button, MouseEvent as MtMouse, MouseModifiers, encode as mt_encode};
use wezterm_term::input::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

fn mouse_after(stream: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let (mut t, replies) = Trio::with_replies(20, 6);
    t.feed(stream);
    let mut mine = Vec::new();
    mt_encode(
        t.mt.state.mouse,
        MtMouse::Press,
        Button::Left,
        3,
        4,
        MouseModifiers::default(),
        &mut mine,
    );
    // Let anything the stream itself produced land before the mark is taken.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let mark = replies.mark();
    t.wez
        .mouse_event(MouseEvent {
            kind: MouseEventKind::Press,
            x: 3,
            y: 4,
            button: MouseButton::Left,
            modifiers: KeyModifiers::NONE,
            x_pixel_offset: 0,
            y_pixel_offset: 0,
        })
        .expect("wezterm mouse event");
    (mine, replies.since(mark))
}

#[test]
fn the_alt_screen_does_not_save_and_restore_mouse_tracking() {
    const SGR: &[u8] = b"\x1b[?1000h\x1b[?1006h";

    // Set in the primary, then the whole excursion. If `?1049` saved modes, the mode set
    // *inside* would be gone on return and the outer one back in force.
    let (mine_kept, wez_kept) = mouse_after(&[SGR, b"\x1b[?1049h\x1b[?1049l"].concat());
    // Set *inside* the alt screen only, and read after leaving.
    let (mine_inner, wez_inner) = mouse_after(&[b"\x1b[?1049h", SGR, b"\x1b[?1049l"].concat());
    // Set in the primary and turned **off** inside — the case that separates "restored" from
    // "never saved" and is the one a saving engine would answer differently.
    let (mine_off, wez_off) =
        mouse_after(&[SGR, b"\x1b[?1049h\x1b[?1000l\x1b[?1006l\x1b[?1049l"].concat());

    println!("kept  mt {mine_kept:?} wez {wez_kept:?}");
    println!("inner mt {mine_inner:?} wez {wez_inner:?}");
    println!("off   mt {mine_off:?} wez {wez_off:?}");

    // **The control first, because every assertion below is about bytes being present or
    // absent and an encoder stuck at "nothing" would pass all of them.** Both encoders must
    // speak at all, and must vary with the column.
    let (spoke, wez_spoke) = mouse_after(SGR);
    assert!(
        !spoke.is_empty(),
        "our encoder produced nothing with tracking on"
    );
    assert!(
        !wez_spoke.is_empty(),
        "wezterm's encoder produced nothing — the writer is not wired"
    );
    let (silent, wez_silent) = mouse_after(b"");
    assert!(
        silent.is_empty(),
        "we sent a report the child never asked for"
    );
    assert!(
        wez_silent.is_empty(),
        "wezterm sent a report the child never asked for"
    );

    // The compound reading. Tracking set before the excursion survives it; tracking set inside
    // it survives the return; and tracking turned off inside stays off. All three say the same
    // thing — **`?1049` does not save mouse state** — and both engines agree on every one.
    assert_eq!(
        mine_kept, spoke,
        "mt-core: the excursion dropped tracking set before it"
    );
    assert_eq!(wez_kept, wez_spoke, "wezterm: same");
    assert_eq!(
        mine_inner, spoke,
        "mt-core: tracking set inside the alt screen did not survive"
    );
    assert_eq!(wez_inner, wez_spoke, "wezterm: same");
    assert!(
        mine_off.is_empty(),
        "mt-core: tracking turned off inside came back on"
    );
    assert!(wez_off.is_empty(), "wezterm: same");
    assert_eq!(
        mine_kept, wez_kept,
        "the two encoders disagree byte for byte after the excursion"
    );

    // **The arm this test did not have until an injection proved it, and the injection is the
    // reason it is here.** Planting *"`RIS` no longer clears mouse tracking"* in `mt-core`
    // reddened **nothing** in either new binary: the axis above walks `?1049` only, and the
    // invariant sweeps read no mouse state at all. A green guard that a planted defect walks
    // straight past is METHOD §6 with the polarity reversed, so the missing arm is added rather
    // than the result reported. `RIS` is a full reset and takes tracking down; `DECSTR` is soft
    // and — measured, both engines — does not.
    let (mine_ris, wez_ris) = mouse_after(&[SGR, b"\x1bc"].concat());
    let (mine_str, wez_str) = mouse_after(&[SGR, b"\x1b[!p"].concat());
    println!("RIS mt {mine_ris:?} wez {wez_ris:?} | DECSTR mt {mine_str:?} wez {wez_str:?}");
    assert!(mine_ris.is_empty(), "mt-core: `RIS` left mouse tracking on");
    assert!(wez_ris.is_empty(), "wezterm: `RIS` left mouse tracking on");
    // **A divergence, measured here for the first time: `DECSTR` takes mouse tracking down in
    // `mt-core` and leaves it standing in wezterm.** DEC's soft reset is defined over a named
    // list — DECOM, DECAWM, DECTCEM, DECSTBM, the cursor and the pen — and the mouse modes are
    // not on it, so wezterm's reading is the literal one and ours clears more than it was asked
    // to. **One witness, not two**: rio's mouse state has no reader in this repository either
    // (its modes never leave the engine through `VoidListener`), so this is 1–1 and convicts
    // nobody on the consensus rule. Filed as a Pass-4 observation for an R7 row to settle;
    // asserted as the measured state so the day it changes, this reddens.
    assert!(
        mine_str.is_empty(),
        "mt-core stopped clearing mouse tracking on `DECSTR` — if that \
         is the fix, invert this to `assert_eq!(mine_str, spoke)`"
    );
    assert_eq!(
        wez_str, wez_spoke,
        "wezterm started clearing mouse tracking on `DECSTR`"
    );
    assert_eq!(
        mine_ris, mine_str,
        "mt-core's two resets now differ on this axis"
    );
}
