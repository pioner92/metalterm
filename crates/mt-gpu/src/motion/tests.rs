use super::*;

#[test]
fn time_ms_starts_at_zero_and_advances() {
    let mut c = Clock::new(100.0);
    assert_eq!(c.time_ms(), 0);
    c.tick(100.5);
    assert_eq!(c.time_ms(), 500);
    c.tick(102.0);
    assert_eq!(c.time_ms(), 2000);
}

#[test]
fn time_ms_wraps_instead_of_freezing_after_49_days() {
    let mut c = Clock::new(0.0);
    let wrap_seconds = (f64::from(u32::MAX) + 1.0) / 1000.0;
    c.tick(wrap_seconds + 1.0);
    assert_eq!(c.time_ms(), 1000);
}

#[test]
fn scramble_time_stays_small_forever() {
    let mut c = Clock::new(0.0);
    // Two days of uptime.
    c.tick(172_800.0);
    let t = c.scramble_time();
    assert!(
        (0.0..1024.0).contains(&t),
        "scramble time {t} escaped the reduction window"
    );
    // And it must still have sub-40ms resolution, which a raw f32 of 172800 would
    // not: f32 ULP at 172800 is ~0.015625 s.
    assert!(
        t.to_bits() != (t + 0.001).to_bits(),
        "lost millisecond resolution"
    );
}

#[test]
fn phases_stay_in_range_across_long_uptime() {
    let mut c = Clock::new(0.0);
    for t in [0.0, 1.0, 3600.0, 86_400.0, 172_800.0] {
        c.tick(t);
        let r = c.breath_phase();
        assert!((0.0..1.0).contains(&r), "breath phase {r} at t={t}");
    }
}

#[test]
fn the_cursor_eases_towards_its_target_and_settles_exactly() {
    let mut c = Cursor::new();
    c.move_to(10, 5);
    // ~40 ms to settle at 26/s; step 60 Hz frames.
    for i in 0..30 {
        c.update(f64::from(i) / 60.0, 1.0 / 60.0, false);
    }
    assert_eq!(c.position(), [10.0, 5.0], "cursor did not settle exactly");
}

#[test]
fn the_cursor_is_still_moving_one_frame_in() {
    let mut c = Cursor::new();
    c.move_to(10, 0);
    c.update(0.0, 1.0 / 60.0, false);
    let x = c.position()[0];
    assert!(x > 0.0 && x < 10.0, "expected mid-flight, got {x}");
}

/// §5: `Snap` is 0 ms — the caret is at the new column on the very next frame, and it
/// is the reference every other variant is judged against.
#[test]
fn snap_arrives_on_the_next_frame() {
    let mut c = Cursor::new();
    c.set_variant(CursorMotion::Snap, 1.0);
    c.move_to(10, 5);
    c.update(0.0, 1.0 / 60.0, false);
    assert_eq!(c.position(), [10.0, 5.0]);
}

/// The design says "Caret still animates" — stated under the Keypress row's
/// `Off` chip, so it holds for *every* Keypress variant. "The caret catching up to
/// the glyph is not decoration, it is the input latency made visible."
///
/// The caret cannot see the Keypress chip at all (this module names it nowhere), so
/// what is actually at risk is the **one-column** move a keystroke makes: `Spring`
/// already suppresses moves below three columns, and the same rule applied to `Ease`
/// would silently delete §4. That is what this pins.
#[test]
fn a_single_column_keystroke_move_still_animates() {
    for variant in [
        CursorMotion::Ease,
        CursorMotion::Smear,
        CursorMotion::Squash,
        CursorMotion::Phosphor,
        CursorMotion::Arc,
    ] {
        let mut c = Cursor::new();
        c.set_variant(variant, 1.0);
        c.move_to(1, 0);
        c.update(0.0, 1.0 / 60.0, false);
        let x = c.position()[0];
        assert!(
            x > 0.0 && x < 1.0,
            "{variant:?} teleported a one-column move to {x}; §4's caret catch-up is gone"
        );
    }

    // §5's `Snap` is the one honest exception: "a caret that does not move is Snap,
    // and that is the honest name for it."
    let mut snap = Cursor::new();
    snap.set_variant(CursorMotion::Snap, 1.0);
    snap.move_to(1, 0);
    snap.update(0.0, 1.0 / 60.0, false);
    assert_eq!(snap.position()[0], 1.0);
}

/// §4 and §10: "Travel never exceeds ~180 ms, even wrapping across 200 columns."
///
/// A fixed-rate chase cannot satisfy that — its settle time grows with the log of the
/// distance — so the rate is sized from the distance at retarget. Short hops must keep
/// the design's own 26/s, which the neighbouring tests pin.
#[test]
fn a_long_wrap_still_lands_inside_the_travel_cap() {
    for distance in [40u16, 200, 500] {
        let mut c = Cursor::new();
        c.set_variant(CursorMotion::Ease, 1.0);
        c.move_to(distance, 0);
        let dt = 1.0 / 120.0;
        let mut now = 0.0;
        while now < CURSOR_TRAVEL_CAP {
            now += dt;
            c.update(now, dt, false);
        }
        let remaining = f64::from(distance) - c.position()[0];
        assert!(
            remaining <= CURSOR_ARRIVED * 1.5,
            "a {distance}-column jump was still {remaining} cells short after 180 ms"
        );
    }
}

/// §4.5's law is `1 + |v| / 900` on **points** per second. Integrating in cells and
/// keeping the 900 makes the stretch 5.4x too strong, which pins every ordinary
/// keystroke move at the clamp — the caret is then permanently stretched rather than
/// stretching with speed.
#[test]
fn squash_follows_the_design_law_rather_than_pinning_at_the_clamp() {
    let mut c = Cursor::new();
    c.set_variant(CursorMotion::Squash, 1.0);
    c.move_to(1, 0);
    let dt = 1.0 / 60.0;
    let mut peak = 1.0_f64;
    let mut now = 0.0;
    for _ in 0..12 {
        now += dt;
        c.update(now, dt, false);
        peak = peak.max(c.squash(true).0);
    }
    assert!(
        peak > 1.0,
        "a one-column move did not stretch the caret at all"
    );
    assert!(
        peak < SQUASH_MAX_THIN,
        "an ordinary keystroke pinned the caret at its {SQUASH_MAX_THIN} clamp ({peak})"
    );
}

/// §9: at Duration 0 every row is `off`, so even an easing variant must land at once.
#[test]
fn duration_zero_snaps_every_variant() {
    for variant in [
        CursorMotion::Ease,
        CursorMotion::Spring,
        CursorMotion::Smear,
        CursorMotion::Squash,
        CursorMotion::Phosphor,
        CursorMotion::Arc,
    ] {
        let mut c = Cursor::new();
        c.set_variant(variant, 0.0);
        c.move_to(10, 5);
        c.update(0.0, 1.0 / 60.0, false);
        assert_eq!(
            c.position(),
            [10.0, 5.0],
            "{variant:?} did not honour Duration 0"
        );
    }
}

/// Drives a caret along a straight line at a fixed **cells per second**, on a real
/// clock. The trailing variants are functions of wall time, so a test that holds
/// `now` at zero hands them no history and measures nothing.
fn sweep(variant: CursorMotion, dt: f64, seconds: f64) -> Cursor {
    const CELLS_PER_SECOND: f64 = 240.0;
    let mut c = Cursor::new();
    c.set_variant(variant, 1.0);
    c.set_epoch(0.0);
    let mut now = 0.0;
    while now < seconds {
        now += dt;
        c.move_to((now * CELLS_PER_SECOND) as u16, 0);
        c.update(now, dt, false);
    }
    c
}

/// The span the trail covers, in cells behind the caret.
fn trail_span(c: &Cursor) -> f64 {
    c.trail()
        .first()
        .map_or(0.0, |(oldest, _)| c.position()[0] - oldest[0])
}

#[test]
fn duration_zero_clears_cursor_body_and_trail_effects() {
    let mut phosphor = sweep(CursorMotion::Phosphor, 1.0 / 60.0, 0.2);
    assert!(
        !phosphor.trail().is_empty(),
        "the test did not create a trail"
    );
    phosphor.set_variant(CursorMotion::Phosphor, 0.0);
    assert!(
        phosphor.trail().is_empty(),
        "Duration 0 left phosphor ghosts"
    );
    assert!(!phosphor.is_animating());

    let mut squash = Cursor::new();
    squash.set_variant(CursorMotion::Squash, 1.0);
    squash.move_to(200, 0);
    squash.update(0.0, 1.0 / 60.0, false);
    assert!(squash.squash(false).0 > 1.0);
    squash.set_variant(CursorMotion::Squash, 0.0);
    assert_eq!(squash.squash(false), (1.0, 1.0));
}

/// §5 and §10: `Spring` is suppressed below a three-column jump, because on a
/// single-cell move the overshoot reads as a wobble.
#[test]
fn spring_never_overshoots_a_short_jump() {
    let mut c = Cursor::new();
    c.set_variant(CursorMotion::Spring, 1.0);
    c.move_to(1, 0);
    for _ in 0..240 {
        c.update(0.0, 1.0 / 60.0, false);
        assert!(
            c.position()[0] <= 1.0 + 1e-9,
            "a one-column move overshot to {}",
            c.position()[0]
        );
    }

    // A long jump is allowed to overshoot — that is the variant.
    let mut c = Cursor::new();
    c.set_variant(CursorMotion::Spring, 1.0);
    c.move_to(40, 0);
    let mut overshot = false;
    for _ in 0..240 {
        c.update(0.0, 1.0 / 60.0, false);
        overshot |= c.position()[0] > 40.0;
    }
    assert!(overshot, "a forty-column spring never overshot");
    assert_eq!(c.position(), [40.0, 0.0], "the spring did not settle");
}

#[test]
fn spring_honours_the_duration_multiplier() {
    let after = |scale| {
        let mut c = Cursor::new();
        c.set_variant(CursorMotion::Spring, scale);
        c.move_to(40, 0);
        for _ in 0..6 {
            c.update(0.0, 1.0 / 60.0, false);
        }
        c.position()[0]
    };
    let normal = after(1.0);
    let slow = after(2.0);
    assert!(
        slow < normal,
        "2x Duration did not slow Spring: {slow} vs {normal}"
    );
}

/// §5: below the six-column threshold `Arc` *is* `Ease`; above it the caret bows, and
/// §0.3 still requires it to land exactly on the lattice.
#[test]
fn arc_bows_only_past_its_threshold_and_still_lands_flat() {
    let mut short = Cursor::new();
    short.set_variant(CursorMotion::Arc, 1.0);
    short.move_to(4, 3);
    let mut ease = Cursor::new();
    ease.set_variant(CursorMotion::Ease, 1.0);
    ease.move_to(4, 3);
    for _ in 0..10 {
        short.update(0.0, 1.0 / 60.0, false);
        ease.update(0.0, 1.0 / 60.0, false);
    }
    assert_eq!(
        short.position(),
        ease.position(),
        "short Arc diverged from Ease"
    );

    let mut long = Cursor::new();
    long.set_variant(CursorMotion::Arc, 1.0);
    long.move_to(60, 3);
    let mut bowed = false;
    for _ in 0..240 {
        long.update(0.0, 1.0 / 60.0, false);
        bowed |= long.position()[1] < 3.0 - 0.05;
    }
    assert!(bowed, "a sixty-column Arc never left the straight line");
    assert_eq!(
        long.position(),
        [60.0, 3.0],
        "Arc did not land on the lattice"
    );
}

#[test]
fn arc_bow_does_not_accumulate_between_frames() {
    let mut arc = Cursor::new();
    arc.set_variant(CursorMotion::Arc, 1.0);
    arc.move_to(60, 3);
    let mut ease = Cursor::new();
    ease.set_variant(CursorMotion::Ease, 1.0);
    ease.move_to(60, 3);

    for _ in 0..120 {
        arc.update(0.0, 1.0 / 120.0, false);
        ease.update(0.0, 1.0 / 120.0, false);
        let bow = ease.position()[1] - arc.position()[1];
        assert!(
            (-1e-9..=0.350_001).contains(&bow),
            "the declared 0.35-cell bow accumulated to {bow}"
        );
    }
}

/// §5 and §10: `Phosphor` decays on time, not on frames — the trail must be the same
/// **length** after the same elapsed time at 60 Hz and at 120 Hz.
///
/// Counting instances is not that test: an eight-entry per-frame ring holds eight
/// either way while covering half the wall time on a 120 Hz display, which is exactly
/// the defect §4.6 forbids. The measurement is how far behind the caret the oldest
/// ghost sits.
#[test]
fn phosphor_decays_on_time_not_on_frames() {
    let at_60 = trail_span(&sweep(CursorMotion::Phosphor, 1.0 / 60.0, 0.5));
    let at_120 = trail_span(&sweep(CursorMotion::Phosphor, 1.0 / 120.0, 0.5));
    assert!(at_60 > 1.0, "the trail was empty at 60 Hz");
    assert!(
        (at_60 - at_120).abs() / at_60 < 0.1,
        "the trail spanned {at_60} cells at 60 Hz but {at_120} at 120 Hz"
    );
}

/// §4.4's `Smear` has the same failure mode, and had it: its ghosts were spread over
/// the distance covered since the **previous frame**, so the whole trail was one
/// frame long — half as long at 120 Hz, and a smudge rather than a smear at any rate.
#[test]
fn smear_spans_the_path_travelled_not_one_frame() {
    let at_60 = sweep(CursorMotion::Smear, 1.0 / 60.0, 0.5);
    let at_120 = sweep(CursorMotion::Smear, 1.0 / 120.0, 0.5);
    let span_60 = trail_span(&at_60);
    let span_120 = trail_span(&at_120);

    assert_eq!(at_60.trail().len(), SMEAR_GHOSTS, "§4.4 draws six ghosts");
    // §4.4's oldest ghost lags `1.4 · 6` prototype frames — ~140 ms, which at this
    // sweep's 240 cells/s is ~34 cells. One frame of travel is four.
    assert!(span_60 > 20.0, "the trail spanned only {span_60} cells");
    assert!(
        (span_60 - span_120).abs() / span_60 < 0.1,
        "the trail spanned {span_60} cells at 60 Hz but {span_120} at 120 Hz"
    );

    // §4.4: "Alpha is gated on velocity, so a stationary caret has no trail at all."
    let mut parked = at_60;
    for i in 0..30 {
        parked.update(0.5 + f64::from(i) / 60.0, 1.0 / 60.0, false);
    }
    assert!(parked.trail().is_empty(), "a parked caret kept its smear");
}

/// §5: a 1.9x stretched 2.5 pt bar is a line across the row, so thin carets clamp to
/// 1.3x. Area is preserved either way, so the caret thins as it lengthens.
#[test]
fn squash_clamps_lower_for_thin_carets_and_preserves_area() {
    let mut c = Cursor::new();
    c.set_variant(CursorMotion::Squash, 1.0);
    c.move_to(200, 0);
    c.update(0.0, 1.0 / 60.0, false);

    let (along_block, across_block) = c.squash(false);
    let (along_thin, across_thin) = c.squash(true);
    assert!(along_block > 1.0, "a fast move did not stretch the caret");
    assert!(along_block <= SQUASH_MAX + 1e-9);
    assert!(
        along_thin <= SQUASH_MAX_THIN + 1e-9,
        "a bar caret stretched to {along_thin}"
    );
    for (along, across) in [(along_block, across_block), (along_thin, across_thin)] {
        assert!(
            (along * across - 1.0).abs() < 1e-9,
            "area was not preserved"
        );
    }

    // Every other variant leaves the caret its own shape.
    let mut ease = Cursor::new();
    ease.set_variant(CursorMotion::Ease, 1.0);
    ease.move_to(200, 0);
    ease.update(0.0, 1.0 / 60.0, false);
    assert_eq!(ease.squash(false), (1.0, 1.0));
}

/// §5 `Warp`: the two vertical edges travel independently, so mid-flight the caret
/// spans the gap between them and ends as its plain self again (§0.3).
#[test]
fn warp_stretches_between_its_two_edges_and_closes_up() {
    let mut c = Cursor::new();
    c.set_variant(CursorMotion::Warp, 1.0);
    c.move_to(20, 0);

    let mut widest = 0.0_f64;
    for _ in 0..60 {
        c.update(0.0, 1.0 / 60.0, false);
        if let Some((left, width)) = c.warp_span() {
            widest = widest.max(width);
            assert!(left >= -1e-9 && left <= 20.0 + 1e-9, "span left at {left}");
        }
    }
    assert!(
        widest > 1.0,
        "the edges never separated; widest span was {widest}"
    );
    assert_eq!(c.warp_span(), None, "the warp never closed up");
    assert_eq!(
        c.position(),
        [20.0, 0.0],
        "Warp did not land on the lattice"
    );

    // Every other variant leaves the caret its own width.
    let mut ease = Cursor::new();
    ease.set_variant(CursorMotion::Ease, 1.0);
    ease.move_to(20, 0);
    ease.update(0.0, 1.0 / 60.0, false);
    assert_eq!(ease.warp_span(), None);
}

/// §5 `Beam`: the caret cuts rather than travels, and one wide instance covers the
/// distance instead — peaking mid-flight and gone by the end.
#[test]
fn beam_cuts_the_caret_and_spans_the_travel() {
    let mut c = Cursor::new();
    c.set_variant(CursorMotion::Beam, 1.0);
    c.move_to(30, 0);

    let mut peak = 0.0_f32;
    let mut seen_old = false;
    let mut seen_new = false;
    for _ in 0..30 {
        c.update(0.0, 1.0 / 60.0, false);
        if let Some((left, width, alpha)) = c.beam() {
            peak = peak.max(alpha);
            assert!(
                (left - 0.0).abs() < 1e-9,
                "the beam did not start at the origin"
            );
            assert!(
                (width - 30.0).abs() < 1e-9,
                "the beam spanned {width}, not the travel"
            );
        }
        // The caret is only ever at one end or the other — it never interpolates.
        let x = c.position()[0];
        seen_old |= x == 0.0;
        seen_new |= x == 30.0;
        assert!(x == 0.0 || x == 30.0, "Beam's caret interpolated to {x}");
    }
    assert!(seen_old && seen_new, "the caret never cut across");
    assert!(peak > 0.5, "the beam never lit up; peak alpha was {peak}");
    assert_eq!(c.beam(), None, "the beam outlived its window");
    // And it hands the caret back solid.
    assert!((c.caret_alpha() - 1.0).abs() < 1e-6);

    let mut ease = Cursor::new();
    ease.set_variant(CursorMotion::Ease, 1.0);
    ease.move_to(30, 0);
    ease.update(0.0, 1.0 / 60.0, false);
    assert_eq!(ease.beam(), None);
    assert_eq!(ease.caret_alpha(), 1.0);
}

/// §0.4: swapping variants mid-flight retargets from the current value rather than
/// restarting, so the caret never jumps on the swap.
#[test]
fn a_variant_swap_retargets_from_the_current_position() {
    let mut c = Cursor::new();
    c.set_variant(CursorMotion::Spring, 1.0);
    c.move_to(40, 0);
    for _ in 0..6 {
        c.update(0.0, 1.0 / 60.0, false);
    }
    let mid = c.position();
    c.set_variant(CursorMotion::Ease, 1.0);
    c.update(0.0, 1.0 / 60.0, false);
    let after = c.position();
    assert!(
        (after[0] - mid[0]).abs() < 4.0,
        "the caret jumped from {mid:?} to {after:?} on the swap"
    );
}

#[test]
fn the_cursor_stays_solid_while_typing() {
    let mut c = Cursor::new();
    c.note_keystroke(100.0);
    c.update(100.1, 0.016, true);
    assert!(c.visible(), "caret blinked within 500 ms of a keystroke");
    // `sin(t / 0.290) > -0.35` first goes false just past a second, measured from the
    // keystroke — which is the point of §5.4's reset.
    c.update(101.2, 0.016, true);
    assert!(!c.visible(), "caret should resume blinking after 500 ms");
}

/// §5.4: "Reset the phase on every keystroke and every retarget. A caret that blinks
/// off mid-type reads as dropped input." A free-running phase could be anywhere when
/// suppression lifts, so the first thing the user sees after typing stops has to be
/// a solid caret, not whatever the global clock is doing.
#[test]
fn a_keystroke_restarts_the_blink_waveform() {
    let mut c = Cursor::new();
    c.set_epoch(0.0);
    // Park at a moment the free-running waveform has the caret hidden.
    let hidden = 1.2;
    c.update(hidden, 0.016, true);
    assert!(!c.visible(), "the test did not pick a hidden phase");

    c.note_keystroke(hidden);
    // Just past suppression: the waveform restarted at the keystroke, so this is the
    // on-phase however far into the old cycle the keystroke landed.
    c.update(hidden + BLINK_SUPPRESS + 0.01, 0.016, true);
    assert!(
        c.visible(),
        "the blink phase did not restart on the keystroke"
    );
}

/// §5.4: "Stop the blink entirely … after ~10 s idle." Until it does, the pacer has
/// an unbounded schedule and an unattended terminal never reaches zero frames.
#[test]
fn the_blink_stops_after_ten_idle_seconds() {
    let mut c = Cursor::new();
    c.set_epoch(0.0);
    c.note_keystroke(1.0);
    assert!(
        c.next_blink_transition(2.0, true).is_some(),
        "the blink stopped while the caret was still fresh"
    );

    c.update(1.0 + BLINK_IDLE_STOP + 0.1, 0.016, true);
    assert!(c.visible(), "the idle caret was left in an off phase");
    assert_eq!(
        c.next_blink_transition(1.0 + BLINK_IDLE_STOP + 0.1, true),
        None,
        "an idle caret kept scheduling wakeups"
    );

    // And typing brings it back.
    c.note_keystroke(100.0);
    assert!(c.next_blink_transition(100.0, true).is_some());
}

#[test]
fn disabling_blink_keeps_the_caret_solid() {
    let mut c = Cursor::new();
    c.update(1000.0, 0.016, false);
    assert!(c.visible());
}

/// The schedule and the waveform have to be the same statement, or the pacer wakes
/// the window on a frame that shows the phase it was already showing — and the cell
/// changes state on some later frame that happened for another reason.
#[test]
fn a_cell_blink_flips_exactly_at_the_instant_it_schedules() {
    const EPS: f64 = 1e-6;
    for start in [0.0, 0.4, 1.3, 5.7, 987.65, 1_000_000.0] {
        let at = next_cell_blink_transition(start);
        assert!(at > start, "the schedule looked backwards from {start}");
        assert_eq!(
            cell_blink_on(start),
            cell_blink_on(at - EPS),
            "the phase changed before the instant it was scheduled for, from {start}"
        );
        assert_ne!(
            cell_blink_on(at - EPS),
            cell_blink_on(at + EPS),
            "nothing happened at the scheduled instant, from {start}"
        );
    }
}

/// Two wakes per period, and the period is the caret's. A blink at some other rate
/// beats visibly against the caret sitting on the same screen — and costs whatever
/// its own rate costs, for nothing.
#[test]
fn a_cell_blink_wakes_twice_per_caret_period() {
    let mut at = 0.0;
    let mut wakes = 0;
    loop {
        let next = next_cell_blink_transition(at);
        if next >= BLINK_PERIOD {
            break;
        }
        at = next;
        wakes += 1;
    }
    assert_eq!(wakes, 2, "SGR 5 asked for {wakes} frames per 1.82 s");
}

/// Unlike the caret's, which gives up after ten idle seconds: a program that asked
/// for SGR 5 has not stopped asking just because nobody typed.
#[test]
fn a_cell_blink_never_stops_scheduling() {
    let late = 3_600.0;
    assert!(next_cell_blink_transition(late) > late);
    assert!(next_cell_blink_transition(late) < late + BLINK_PERIOD);
}
