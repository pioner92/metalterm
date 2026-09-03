#![cfg(test)]

use super::*;

/// The design's Regrid rule: "Regrid must not lose scrollback or reflow position; the row
/// under the caret stays under the caret."
///
/// Font size is the Regrid row most likely to break that quietly: it rebuilds the
/// atlas, recomputes the layout and tells the child. Drives a real shell, because
/// scrollback only exists once something has scrolled.
///
/// Deliberately not asserted on the caret's *viewport row index*. A taller cell
/// leaves fewer rows in the same window, so a caret sitting on the last row of a full
/// screen must come up one — the index cannot be preserved and is not what §10 asks
/// for. What must not move is the *text* under the caret, which this reads from the
/// model directly.
///
/// **Nor on the caret's absolute line number, and that is the point of the long line
/// below.** A bigger cell narrows the grid as well as shortening it, so any logical
/// line above the caret that no longer fits costs an extra row — and every line under
/// it, the caret's included, is renumbered by exactly that. `TermState::resize` says
/// as much: it hands `remap_absolute_lines` an old cursor line and a new one as two
/// different numbers. An earlier version of this test asserted they were equal and
/// passed here only because nothing in this machine's session straddled the two
/// widths; on CI something did, and it failed `128 vs 127` on three runs running.
/// So the line is printed on purpose now: the renumbering is the covered case rather
/// than the environment's to supply, and what is asserted is the content.
#[test]
fn a_regrid_keeps_the_scrollback_and_the_line_under_the_caret() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.set_font_size(11.5);
    renderer.start_session();
    if renderer.startup_error.is_some() {
        eprintln!("no shell; skipping");
        return;
    }
    // Wide enough that the narrower grid must break it in two, narrow enough to sit
    // on one row now — the case the runner had and this machine did not. Printed
    // first, so it ends up well up in the scrollback rather than under the caret:
    // a line that rewraps *directly* above the caret leaves its tail there, and that
    // is the reflow working, not the invariant below breaking.
    let cols_before = renderer.layout.cols;
    let wide = usize::from(cols_before).saturating_sub(1);
    let wide_line = "w".repeat(wide);
    renderer.send_input(
        format!("printf '%s\\n' {wide_line}\r").as_bytes(),
        0.0,
        false,
    );

    /// The text of one **live-screen** row, which is what a reflow would slide out from
    /// under the caret.
    ///
    /// Read by absolute line, never through `term.cell(col, row)`. That accessor answers
    /// for the *view*, and at the live bottom the view is not the screen: the dock hides
    /// the shell's prompt row, and the feed anchor spends that row on one more line of
    /// history (`view_offset == 1`, applied by `poll_session` since the hidden-gap fix). Read through the view, the prompt is below the window and `line 120` is the
    /// last row forever — which is how this test came to skip on every run of the gate
    /// while reporting a shell that "did not come back". The caret this is compared with
    /// is `Session::cursor`, a screen coordinate, so the screen is the one space both
    /// sides share.
    fn row_text(renderer: &Renderer, row: u16) -> String {
        row_chars(renderer, row).trim_end().to_string()
    }

    /// One live-screen row as exactly one `char` per column, blank past the end — the
    /// shape a wrapped row must keep so joining it to the next loses no inner blank.
    fn row_chars(renderer: &Renderer, row: u16) -> String {
        let session = renderer.session.as_ref().expect("no session");
        let mut chars = Vec::new();
        match session.absolute_line(live_top(session) + u64::from(row)) {
            Some(line) => line.write_chars(0, renderer.layout.cols, &mut chars),
            None => chars.resize(usize::from(renderer.layout.cols), ' '),
        }
        chars.into_iter().collect()
    }

    /// The absolute line on live-screen row zero: the view's top plus however far the
    /// anchor has scrolled the view above it. The same arithmetic
    /// `live_prompt_screen_rows` uses, for the same reason.
    fn live_top(session: &mt_core::Session) -> u64 {
        session
            .line_at_row(0)
            .saturating_add(session.view_offset() as u64)
    }

    /// Whether live-screen `row` wraps onto the next one.
    fn row_wrapped(renderer: &Renderer, row: u16) -> bool {
        let session = renderer.session.as_ref().expect("no session");
        session
            .absolute_line(live_top(session) + u64::from(row))
            .is_some_and(|line| line.wrapped())
    }

    // Waited for on its own, before the scrollback is piled on top of it. Sending both
    // commands and only counting lines would leave a green run in which the long line
    // never arrived — and it is the whole reason this test is shaped this way. The
    // echo of the command carries the same run of `w`s, so the match is on the row
    // being that line and nothing else.
    let mut now = 0.0;
    let landed = |renderer: &Renderer| {
        (0..renderer.layout.rows).any(|row| row_text(renderer, row) == wide_line)
    };
    for _ in 0..600 {
        now += 0.01;
        renderer.poll_session(now);
        if landed(&renderer) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    if !landed(&renderer) {
        eprintln!("the shell did not print the long line in time; skipping");
        return;
    }

    renderer.send_input(b"printf 'line %s\\n' $(seq 1 120)\r", 0.0, false);
    for _ in 0..600 {
        now += 0.01;
        renderer.poll_session(now);
        if renderer.scrollback_lines() > 40.0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    if renderer.scrollback_lines() <= 0.0 {
        eprintln!("the shell produced no scrollback in time; skipping");
        return;
    }
    /// Every logical line the viewport holds — the rows an autowrap split one across,
    /// joined back — each with the row it starts on.
    ///
    /// **The screen row is the wrong unit here, and CI is what settled that.** With
    /// the assertion written on rows this failed on the runner `"" vs "…:~ runner$"`:
    /// that machine's hostname is 61 characters, so its prompt is 72 columns — one row
    /// at 81 and two at 71. Nothing moved out from under the caret; the line it sits
    /// on was laid out in a new shape, which is what a rewrap is *for*.
    ///
    /// Nor is the caret's own position the unit. A line whose last cell is a blank and
    /// whose text ends exactly at the new width leaves the caret on the row *after*
    /// it, and the engines disagree about that: measured on the oracle stand, rio,
    /// alacritty and qwertty put the caret back at the line's end while wezterm and we
    /// leave it below (`oracle-divergences.md`, B7). A test of §10 must not be a
    /// hostage to which of those a shell's prompt happens to trigger.
    fn logical_lines(renderer: &Renderer) -> Vec<(String, u16)> {
        let rows = renderer.layout.rows;
        let mut out = Vec::new();
        let mut row = 0;
        while row < rows {
            let start = row;
            let mut text = String::new();
            loop {
                text.push_str(&row_chars(renderer, row));
                if !row_wrapped(renderer, row) || row + 1 >= rows {
                    break;
                }
                row += 1;
            }
            out.push((text.trim_end().to_string(), start));
            row += 1;
        }
        out
    }

    /// The last two logical lines that hold anything, newest last — `line 120` and the
    /// prompt. This is what §10's "the row under the caret stays under the caret"
    /// amounts to once the row is dropped as the unit: the text at the bottom of the
    /// buffer, in the same order, still one logical line each.
    fn tail(renderer: &Renderer) -> Vec<String> {
        let lines = logical_lines(renderer);
        let mut tail: Vec<String> = lines
            .iter()
            .filter(|(text, _)| !text.is_empty())
            .rev()
            .take(2)
            .cloned()
            .map(|(text, _)| text)
            .collect();
        tail.reverse();
        tail
    }

    /// Where the last non-empty logical line begins — the caret must not be dragged
    /// above it, which is what a reflow losing the cursor looks like.
    fn last_line_start(renderer: &Renderer) -> u16 {
        logical_lines(renderer)
            .iter()
            .rfind(|(text, _)| !text.is_empty())
            .map_or(0, |&(_, start)| start)
    }

    // The prompt back, before anything is read off the screen. The loop above releases
    // on a line count, which says nothing about the shell having finished — and the
    // output's own last line is `line 120`, so the prompt arriving is exactly the
    // moment something else takes that place. Measured, not supposed: under a
    // full-suite run this test failed `"❯" vs ""` once in seven, having snapshotted
    // the half-drawn bottom and then found the prompt on it.
    let prompt_back =
        |renderer: &Renderer| tail(renderer).last().is_some_and(|line| line != "line 120");
    for _ in 0..600 {
        now += 0.01;
        renderer.poll_session(now);
        if prompt_back(&renderer) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    if !prompt_back(&renderer) {
        eprintln!("the shell did not come back with a prompt in time; skipping");
        return;
    }

    let history = renderer.scrollback_lines();
    let bottom = tail(&renderer);
    let rows_before = renderer.layout.rows;
    let anchor_before = renderer.anchor_gap();
    let prompt_before = renderer
        .session
        .as_ref()
        .map_or(0, trailing_live_prompt_rows);
    let offset_before = renderer
        .session
        .as_ref()
        .map_or(0, mt_core::Session::view_offset);

    // **Nothing is polled between here and the assertions, and that is load-bearing.**
    // The regrid is synchronous — `set_font_size` reshapes the model and signals the
    // child on the way through — so every reading below describes the rewrap and
    // nothing else. A poll here would re-open the window the wait above just closed:
    // the child is signalled `SIGWINCH` by this very call, and a shell that answers it
    // by redrawing its prompt would land that redraw in the middle of the measurement.
    renderer.set_font_size(13.0);

    assert!(
        renderer.layout.rows < rows_before,
        "the setup did not change the row count, so it is not testing a regrid"
    );
    assert!(
        wide > usize::from(renderer.layout.cols) && wide <= usize::from(cols_before),
        "the setup printed a {wide}-column line that fits both grids \
         ({cols_before} → {}), so nothing above the caret rewraps and the renumbering \
         this is here to survive never happens",
        renderer.layout.cols
    );
    assert!(
        renderer.scrollback_lines() >= history,
        "the regrid truncated scrollback: {history} lines before, {} after",
        renderer.scrollback_lines()
    );
    // The failure messages carry what a diagnosis needs: this went red on CI and was
    // unreproducible here for want of exactly these numbers.
    let context = format!(
        "shell {:?}, scrollback {:.0} → {:.0}, rows {rows_before} → {}, cols \
         {cols_before} → {}, prompt {prompt_before} → {}, anchor {anchor_before:?} → {:?}, \
         offset {offset_before} → {}",
        std::env::var("SHELL").unwrap_or_default(),
        history,
        renderer.scrollback_lines(),
        renderer.layout.rows,
        renderer.layout.cols,
        renderer
            .session
            .as_ref()
            .map_or(0, trailing_live_prompt_rows),
        renderer.anchor_gap(),
        renderer
            .session
            .as_ref()
            .map_or(0, mt_core::Session::view_offset),
    );
    assert_eq!(
        tail(&renderer),
        bottom,
        "the regrid lost or reflowed the two lines at the bottom of the buffer — {context}"
    );
    assert!(
        renderer.cursor_cell().1 >= last_line_start(&renderer),
        "the regrid left the caret above the last line of the buffer — {context}"
    );
    assert!(
        renderer.cursor_cell().1 < renderer.layout.rows,
        "the caret was left outside the grid — {context}"
    );
}

/// **`font.family`'s fallback on the product path** (`R9b-05`).
///
/// `mt-atlas`'s own tests establish that `FontSet::preferred` falls through to the
/// design chain and that every printable character still packs ink. This one asks the
/// question the plan actually asks — *"do not fail to a blank grid"*
/// (`prod-readiness.md:1640`) — of the object that owns the grid: a name this machine
/// does not have must leave a terminal with the same layout it had, drawing the same
/// face it drew before, and not an empty one.
#[test]
fn a_family_the_machine_does_not_have_leaves_the_grid_drawing() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let (cols, rows) = (renderer.layout.cols, renderer.layout.rows);
    let resolved_before = renderer.atlas().font().family().to_string();
    assert!(cols > 0 && rows > 0, "the setup produced no grid to lose");

    renderer.set_font_family("NoSuchFontFamilyXYZ");

    assert_eq!(
        (renderer.layout.cols, renderer.layout.rows),
        (cols, rows),
        "an uninstalled family changed the grid's shape"
    );
    assert_eq!(
        renderer.atlas().font().family(),
        resolved_before,
        "an uninstalled family did not fall back to the face the design chain resolves"
    );
    assert!(
        renderer.atlas().font().glyph('M').is_some(),
        "the grid's face draws no 'M' — this is the blank grid"
    );
    // The request is kept even though it resolved elsewhere: the file holds what the
    // user typed, and the row must read back their text rather than silently correcting
    // it to a font they did not ask for.
    assert_eq!(renderer.font_family, "NoSuchFontFamilyXYZ");
}

/// **The fallback's worst moment is the first one** (`R9b-05`): a family that is not
/// installed sitting in the settings file at launch.
///
/// `Renderer::new` opens the atlas with `?`, so without the chain behind the name this
/// is not a blank grid — it is **no terminal at all**, which is the same failure one
/// notch worse. Driven through the settings store rather than by calling
/// `set_font_family`, because the store is the path a real launch takes and a test that
/// set the family by hand would not notice the field wired to the wrong key.
///
/// The store is a `thread_local` and libtest gives each test its own thread, so this
/// cannot reach a neighbouring test; a `Settings::default()` has no path, so its writes
/// go nowhere near the developer's own config.
#[test]
fn an_uninstalled_family_in_the_settings_file_still_opens_a_terminal() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    // The positive control: if a plain renderer cannot be built on this machine at all,
    // the assertion below would be measuring the harness rather than the fallback.
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Ok(plain) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    let design = plain.atlas().font().family().to_string();
    drop(plain);

    let mut settings = mt_core::settings::Settings::default();
    settings.set(
        mt_core::Field::FontFamily,
        &mt_core::Value::Text(String::from("NoSuchFontFamilyXYZ")),
    );
    crate::settings_store::replace_for_tests(settings);

    let renderer = Renderer::new(std::rc::Rc::clone(&ctx), 2.0)
        .expect("a settings file naming an uninstalled family stopped the terminal opening");
    assert_eq!(
        renderer.atlas().font().family(),
        design,
        "the launch did not fall back to the design chain"
    );
    assert!(
        renderer.atlas().font().glyph('M').is_some(),
        "the grid's face draws no 'M' — this is the blank grid"
    );
    assert_eq!(
        renderer.font_family, "NoSuchFontFamilyXYZ",
        "the launch corrected the user's file instead of falling back under it"
    );
}

/// **The atlas cache is keyed on the family, and this is what says so** (`R9b-05`).
///
/// `AtlasKey` was `(size, scale)` until `font.family` shipped. With the family left
/// out, `ctx.atlas` hands a terminal that has just changed family the **cached atlas
/// of the old one**: `set_font_family` runs to completion, every `mt-atlas` test of
/// `FontSet::preferred` still passes, and the setting silently does nothing. That is
/// the one failure here that no test below the renderer can see.
///
/// **`R7-02d-05`: it used to read `ctx.atlas_count() > atlases_before` as well, and
/// that half was an instrument fault.** `GpuContext` is **shared** across the tests in
/// a process, so if any earlier test had already opened the target atlas the count did
/// not move and this reddened — inside the gate, under load, and never on its own
/// (measured 11 green runs against 1 red). A gate step that fails by neighbour lands on
/// whichever session runs next. What the row actually needs is that the atlas the
/// renderer is **handed** is keyed on the family it asked for, and that is asserted
/// directly, three times, with no reference to the shared context's history: away from
/// the default, back to it, and to the target again — the last of which is a **cache
/// hit**, so it is exactly the reading a count can never give.
#[test]
fn changing_the_family_opens_a_different_atlas_rather_than_the_cached_one() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    let before = renderer.atlas().font().family().to_string();
    let target = mt_atlas::font::installed_monospace_families()
        .into_iter()
        .find_map(|requested| {
            let set = mt_atlas::FontSet::with_family(&requested, 15.0, 2.0).ok()?;
            (set.primary().family() != before)
                .then(|| (requested, set.primary().family().to_string()))
        });
    let Some((requested, resolved)) = target else {
        eprintln!("no second installed monospace family; skipping");
        return;
    };
    renderer.set_font_family(&requested);

    assert_eq!(
        renderer.atlas().font().family(),
        resolved,
        "the family changed but the atlas did not: {before} was handed back from the \
         cache, so `font.family` applied to nothing"
    );

    // And back: the original atlas is still keyed where it was, so returning is a
    // cache hit rather than a second 16 MB texture.
    renderer.set_font_family("");
    assert_eq!(renderer.atlas().font().family(), before);

    // And once more to the requested family, which is the half the count could never
    // say. With
    // the family out of `AtlasKey` this hands back whatever `(size, scale)` last
    // resolved to — `before` — so the assertion above and this one both fail on the
    // mutation `R9b-05` was filed for, and neither depends on how many atlases the
    // shared context happens to hold.
    renderer.set_font_family(&requested);
    assert_eq!(
        renderer.atlas().font().family(),
        resolved,
        "returning to a family already cached handed back {before}: `AtlasKey` is not \
         keyed on the family"
    );
}

/// The user-visible bug, end to end through a real shell: narrowing the window used
/// to cut the right-hand end off every line and never give it back.
///
/// `a_regrid_keeps_the_scrollback_and_the_line_under_the_caret` covers a change in
/// the row count. This covers the column count, which is the one that rewraps.
#[test]
fn narrowing_the_window_rewraps_the_output_instead_of_cutting_it() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.set_font_size(11.5);
    renderer.start_session();
    if renderer.startup_error.is_some() {
        eprintln!("no shell; skipping");
        return;
    }

    // Long enough to need most of the width, so halving it must wrap.
    let width = usize::from(renderer.layout.cols).saturating_sub(12);
    let body = "=".repeat(width.saturating_sub(11));
    renderer.send_input(
        format!("printf 'HEAD{body}TAIL\\n'\r").as_bytes(),
        0.0,
        false,
    );

    /// Every visible row, joined — the cheapest way to ask "is this text still here".
    fn visible(renderer: &Renderer) -> String {
        let term = renderer.session.as_ref().expect("no session").term();
        (0..renderer.layout.rows)
            .map(|row| {
                (0..renderer.layout.cols)
                    .map(|col| term.cell(col, row).map_or(' ', |cell| cell.ch))
                    .collect::<String>()
            })
            .collect()
    }

    let mut now = 0.0;
    for _ in 0..600 {
        now += 0.01;
        renderer.poll_session(now);
        if visible(&renderer).contains("TAIL") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    if !visible(&renderer).contains("TAIL") {
        eprintln!("the shell produced no output in time; skipping");
        return;
    }
    let cols_before = renderer.layout.cols;

    // Halve the width. The line no longer fits, so it has to wrap rather than lose
    // its tail — which is exactly what the old `cols.min(self.cols)` copy destroyed.
    renderer.resize(600.0, 700.0, 2.0);
    renderer.poll_session(now + 0.1);
    assert!(
        renderer.layout.cols < cols_before,
        "the setup did not change the column count, so it is not testing a rewrap"
    );
    assert!(
        visible(&renderer).contains("TAIL"),
        "narrowing truncated the line instead of wrapping it"
    );

    // And back: the two halves rejoin on one row.
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.poll_session(now + 0.2);
    let term_cols = renderer.layout.cols;
    let rejoined = (0..renderer.layout.rows).any(|row| {
        let term = renderer.session.as_ref().expect("no session").term();
        let text: String = (0..term_cols)
            .map(|col| term.cell(col, row).map_or(' ', |cell| cell.ch))
            .collect();
        text.contains("HEAD") && text.contains("TAIL")
    });
    assert!(rejoined, "widening left the line split across two rows");
}

/// A drag has to rewrap as it goes, not once it ends.
///
/// The model reshape and the child's `SIGWINCH` are deliberately separable: the grid
/// follows the window every step so the text visibly flows, while the child is held
/// at its old geometry so a wide drag is not twenty prompt redraws. Running both
/// through one call coupled them, and the whole drag then looked frozen until
/// mouse-up.
#[test]
fn the_grid_follows_the_window_while_the_drag_is_still_going() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.set_font_size(11.5);
    renderer.start_session();
    if renderer.startup_error.is_some() {
        eprintln!("no shell; skipping");
        return;
    }
    let cols_before = renderer.session.as_ref().expect("no session").cols();

    renderer.set_live_resizing(true);
    renderer.resize(600.0, 700.0, 2.0);

    let cols_after = renderer.session.as_ref().expect("no session").cols();
    assert!(
        cols_after < cols_before,
        "the grid stayed at {cols_before} columns for the whole drag"
    );
    assert_eq!(
        cols_after, renderer.layout.cols,
        "the grid and the window disagree mid-drag"
    );
}

/// The regression the coalescing gate used to exist for.
///
/// Telling the shell about every distinct column count during a drag is one
/// `SIGWINCH` and one prompt redraw each. That used to stack twenty prompts: the grid
/// was truncated rather than rewrapped, which threw away the cursor's line, and the
/// shell then redrew below the copy still on screen. The rewrap is what actually
/// fixes it — this asserts so, because the gate is no longer there to hide it.
#[test]
fn a_wide_drag_does_not_duplicate_the_output_behind_it() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.set_font_size(11.5);
    renderer.start_session();
    if renderer.startup_error.is_some() {
        eprintln!("no shell; skipping");
        return;
    }

    fn occurrences(renderer: &Renderer, needle: &str) -> usize {
        let session = renderer.session.as_ref().expect("no session");
        let term = session.term();
        let (cols, rows) = (term.cols(), mt_core::GridSource::rows(session));
        (0..rows)
            .map(|row| {
                (0..cols)
                    .map(|col| term.cell(col, row).map_or(' ', |cell| cell.ch))
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
            .matches(needle)
            .count()
    }

    renderer.send_input(b"printf 'ONLYONCE\\n'\r", 0.0, false);
    let mut now = 0.0;
    for _ in 0..600 {
        now += 0.01;
        renderer.poll_session(now);
        if occurrences(&renderer, "ONLYONCE") > 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    if occurrences(&renderer, "ONLYONCE") == 0 {
        eprintln!("the shell produced no output in time; skipping");
        return;
    }
    // Keep polling past the first sighting: the command's echo lands before the line
    // it prints, and a count taken between the two is not the settled one.
    for _ in 0..60 {
        now += 0.01;
        renderer.poll_session(now);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // The echo of the command plus the line it printed. Anything past this is the
    // drag having duplicated something.
    let settled = occurrences(&renderer, "ONLYONCE");

    // A drag as the window actually delivers one: a distinct width every step.
    renderer.set_live_resizing(true);
    for step in 0..20 {
        renderer.resize(1200.0 - f64::from(step) * 24.0, 700.0, 2.0);
        now += 0.01;
        renderer.poll_session(now);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    renderer.set_live_resizing(false);
    renderer.resize(1200.0 - 19.0 * 24.0, 700.0, 2.0);
    for _ in 0..60 {
        now += 0.01;
        renderer.poll_session(now);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    let seen = occurrences(&renderer, "ONLYONCE");
    assert!(
        seen <= settled,
        "the drag left {seen} copies of the output on screen, up from {settled}"
    );
}

#[test]
fn the_settle_eases_out_and_reports_settled_when_idle() {
    assert_eq!(
        settle_progress(None, 12.0),
        1.0,
        "nothing settling is settled"
    );
    assert_eq!(
        settle_progress(Some(1.0), 1.0),
        0.0,
        "starts at the old layout"
    );
    assert_eq!(settle_progress(Some(1.0), 1.0 + SETTLE_SECONDS), 1.0);
    assert_eq!(
        settle_progress(Some(1.0), 99.0),
        1.0,
        "clamped past the end"
    );
    // Cubic ease-out: half the time is well past half the distance.
    let half = settle_progress(Some(0.0), SETTLE_SECONDS / 2.0);
    assert!((0.8..0.9).contains(&half), "not an ease-out: {half}");
}

/// A drag rewraps at every column count, so stamping there would reset the animation
/// twenty times a second and leave the grid parked at the start of it — offset and
/// dim — until the mouse came up.
#[test]
fn a_drag_does_not_arm_the_settle_but_the_release_does() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_session();
    if renderer.startup_error.is_some() {
        eprintln!("no shell; skipping");
        return;
    }
    renderer.start_clock(0.0);

    renderer.set_live_resizing(true);
    renderer.resize(900.0, 700.0, 2.0);
    assert!(
        renderer.settle_start.is_none(),
        "a drag step armed the settle"
    );

    renderer.set_live_resizing(false);
    renderer.resize(600.0, 700.0, 2.0);
    assert!(
        renderer.settle_start.is_some(),
        "the release did not arm the settle"
    );
}

/// A discrete width resize must update the PTY grid and preserve the visual settle.
#[test]
fn a_discrete_width_resize_reflows_and_arms_the_settle() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_session();
    if renderer.startup_error.is_some() {
        eprintln!("no shell; skipping");
        return;
    }
    renderer.start_clock(0.0);

    renderer.resize(600.0, 700.0, 2.0);
    assert!(
        renderer.settle_start.is_some(),
        "the discrete resize did not arm its reflow settle"
    );
    assert_eq!(
        renderer
            .session
            .as_ref()
            .map(|session| (session.cols(), session.rows())),
        Some((renderer.layout.cols, renderer.layout.rows)),
        "arming the transition suppressed the required PTY reflow"
    );
}

/// Moving a horizontal split changes usable rows, not columns. The model and child still
/// need the new grid, but animating the surviving rows from their previous y coordinates
/// makes unchanged text look as though it reflowed.
#[test]
fn a_rows_only_resize_updates_the_grid_without_arming_a_settle() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_session();
    if renderer.startup_error.is_some() {
        eprintln!("no shell; skipping");
        return;
    }
    renderer.start_clock(0.0);
    let before = (renderer.layout.cols, renderer.layout.rows);

    renderer.resize(1200.0, 500.0, 2.0);

    assert_eq!(renderer.layout.cols, before.0, "the test changed columns");
    assert_ne!(
        renderer.layout.rows, before.1,
        "the test did not change rows"
    );
    assert!(
        renderer.settle_start.is_none(),
        "a rows-only resize armed a reflow settle"
    );
    assert_eq!(
        renderer
            .session
            .as_ref()
            .map(|session| (session.cols(), session.rows())),
        Some((renderer.layout.cols, renderer.layout.rows)),
        "suppressing the animation also suppressed the required PTY resize"
    );

    // AppKit can wrap a divider drag in live-resize callbacks. Its mouse-up pass is
    // unbounded just like a window drag, but matching columns mean it must still land
    // directly instead of manufacturing a width reflow on release.
    renderer.set_live_resizing(true);
    renderer.resize(1200.0, 400.0, 2.0);
    assert!(
        renderer.settle_start.is_none(),
        "a live rows-only resize armed a reflow settle"
    );
    renderer.set_live_resizing(false);
    assert!(
        renderer.settle_start.is_none(),
        "a live rows-only resize armed a reflow settle on release"
    );
    assert_eq!(
        renderer
            .session
            .as_ref()
            .map(|session| (session.cols(), session.rows())),
        Some((renderer.layout.cols, renderer.layout.rows)),
        "the rows-only mouse-up pass did not finish the PTY resize"
    );
}

/// Mouse-up runs the final *unbounded* rewrap, so every cell on screen can change and
/// `rebuild_grid` rebuilds all of them. Staleness is per slot, though, and the release
/// only ever set `grid_dirty` — one bool, consumed by one frame. A drag long enough to
/// have drained the tracker therefore left the slots it had already filled holding
/// mid-drag content, with nothing that would ever ask them for the rest.
#[test]
fn the_release_of_a_drag_owes_the_rebuilt_grid_to_every_slot() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.rebuild_grid();
    // Where a drag of more than `FRAMES_IN_FLIGHT` frames leaves the tracker: every
    // slot has been given the grid as it stood a moment ago.
    let drain = |renderer: &mut Renderer| {
        for slot in 0..FRAMES_IN_FLIGHT {
            renderer.slot_dirty.clear(slot);
        }
    };
    drain(&mut renderer);

    renderer.set_live_resizing(true);
    renderer.resize(900.0, 700.0, 2.0);
    renderer.rebuild_grid();
    drain(&mut renderer);

    // The release, as `viewDidEndLiveResize` delivers it: no further size callback
    // follows it, so nothing else is going to mark anything.
    renderer.set_live_resizing(false);
    renderer.rebuild_grid();

    for slot in 0..FRAMES_IN_FLIGHT {
        assert_eq!(
            renderer.slot_dirty.work(slot),
            SlotWork::Everything,
            "slot {slot} was left holding the grid from before the release"
        );
    }
}

/// The animation is only worth anything if the old layout actually reaches the GPU:
/// a row that moved must report a different `prev_y`, and a cell that slid along its
/// line a different `prev_col`.
#[test]
fn the_old_layout_reaches_the_row_and_cell_buffers() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.set_font_size(11.5);
    renderer.start_session();
    if renderer.startup_error.is_some() {
        eprintln!("no shell; skipping");
        return;
    }
    renderer.start_clock(0.0);

    let width = usize::from(renderer.layout.cols).saturating_sub(12);
    let body = "=".repeat(width.saturating_sub(11));
    renderer.send_input(
        format!("printf 'HEAD{body}TAIL\\n'\r").as_bytes(),
        0.0,
        false,
    );
    let mut now = 0.0;
    for _ in 0..600 {
        now += 0.01;
        renderer.poll_session(now);
        std::thread::sleep(std::time::Duration::from_millis(5));
        if renderer
            .session
            .as_ref()
            .is_some_and(|s| s.cursor_line() > 1)
        {
            break;
        }
    }

    // Halving the width wraps that line, so its tail moves down and left.
    renderer.resize(600.0, 700.0, 2.0);
    assert!(renderer.settle_start.is_some(), "no settle was armed");
    assert!(
        renderer.rows.iter().any(|row| row.prev_y != row.y),
        "every row claims it did not move"
    );
    assert!(
        renderer
            .settle
            .prev_col
            .iter()
            .enumerate()
            .any(|(at, &prev)| {
                prev != mt_core::screen::NO_PREV
                    && usize::from(prev) != at % usize::from(renderer.layout.cols)
            }),
        "no cell reports having changed column"
    );
    assert_eq!(
        renderer.uniforms().reflow_p,
        0.0,
        "the settle starts at the old layout"
    );
}

/// §5's fill is not a scroll. With the dock owning input on a full screen, the hidden
/// prompt row's gap is filled by one line of history, so the model's `view_offset` is 1
/// while the animator is at the live bottom. `Screen::reflow` reads a positive offset as
/// "the user is reading this line" and pins the view's top line — which on a rows-only
/// shrink walks the view away from the prompt by one row per row lost, and on a widening
/// snaps it back: the horizontal-divider jitter, present only with the dock on. The view
/// has to keep following the live bottom, exactly as it does with the dock off.
#[test]
fn a_dock_fill_does_not_pin_the_view_top_across_a_resize() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    // A full screen with history, then a prompt the dock owns.
    let mut setup = String::new();
    for line in 0..120 {
        setup.push_str(&format!("line {line}\r\n"));
    }
    setup.push_str("\x1b]133;A\x07\u{276f} \x1b]133;B\x07\x1b]7784;buf;0;\x07");
    session.term_mut().advance(setup.as_bytes(), 0);
    renderer.session = Some(session);
    // The band the dock reserves, so the layout under test is the one the app draws.
    renderer.sync_chrome();
    renderer.apply_scroll(0.0);
    renderer.refresh_row_infos();

    let fill = renderer.anchor_gap().1;
    assert_eq!(
        fill, 1,
        "the hidden prompt row should be filled by one history line"
    );
    let session = renderer.session.as_ref().unwrap();
    assert_eq!(session.view_offset(), fill, "the fill is the whole offset");
    assert!(
        renderer.scroll.is_at_bottom(),
        "the animator is at the live bottom"
    );
    let rows_before = renderer.layout.rows;
    let top_before = session.line_at_row(0);
    let cell_h = renderer.layout.cell_h;

    // Each resize is followed by the frame that draws it, and the picture has to agree
    // with the model the frame left behind — the model alone can be right while the
    // instances still hold a view that moved under them.
    let drawn_matches = |renderer: &mut Renderer, what: &str| {
        renderer.prepare_frame_unpaced(1.0, 0.016);
        let stale = rows_drawn_from_a_stale_view(renderer);
        assert!(
            stale.is_empty(),
            "{what}: rows {stale:?} were drawn from a stale view"
        );
    };

    // One row fewer: the top pane of a horizontal split shrinking by a cell.
    renderer.resize(1200.0, 700.0 - cell_h, 2.0);
    drawn_matches(&mut renderer, "after the shrink");
    let session = renderer.session.as_ref().unwrap();
    assert_eq!(
        renderer.layout.rows,
        rows_before - 1,
        "the test did not lose a row"
    );
    assert_eq!(
        session.view_offset(),
        fill,
        "the rows-only shrink walked the view away from the live bottom"
    );
    assert_eq!(
        session.line_at_row(0),
        top_before + 1,
        "the view did not follow the live bottom down by the row it lost"
    );
    assert!(
        renderer.scroll.is_at_bottom(),
        "the shrink scrolled the animator back"
    );
    assert!(
        view_holds_only_the_fill(&renderer),
        "the prompt left the live bottom"
    );

    // And back: the view returns to where it was, with nothing left over.
    renderer.resize(1200.0, 700.0, 2.0);
    drawn_matches(&mut renderer, "after the regrowth");
    let session = renderer.session.as_ref().unwrap();
    assert_eq!(
        session.view_offset(),
        fill,
        "the regrowth left a stray offset"
    );
    assert_eq!(
        session.line_at_row(0),
        top_before,
        "the regrowth did not restore the view"
    );

    // Width is the same bug: a narrowing wraps lines into more rows, and a pinned top
    // line leaves the prompt further below the view with every column lost.
    renderer.resize(900.0, 700.0, 2.0);
    drawn_matches(&mut renderer, "after the narrowing");
    let session = renderer.session.as_ref().unwrap();
    assert_eq!(
        session.view_offset(),
        renderer.anchor_gap().1,
        "the width reflow pinned the view's top line instead of the live bottom"
    );
    assert!(
        renderer.scroll.is_at_bottom(),
        "the width reflow scrolled the animator back"
    );
    assert!(
        view_holds_only_the_fill(&renderer),
        "the width reflow left the prompt behind"
    );
}

/// The view is at the live bottom when the model's offset is §5's fill and nothing
/// more: every line above the fill is a line the view has walked away from the prompt.
fn view_holds_only_the_fill(renderer: &Renderer) -> bool {
    renderer
        .session
        .as_ref()
        .is_some_and(|session| session.view_offset() == renderer.anchor_gap().1)
}

/// The same rewrap runs behind a full-screen program — the chrome flip on the way in,
/// every divider step while it is up, the flip on the way out — against a primary whose
/// animator has been parked at zero for the alternate screen.
///
/// What this pins is that `LiveBottom` *clears* the offset on the parked path rather
/// than keeping it: a rewrap of a sparse screen over contiguous history pulls that
/// history back onto the screen, so an offset kept as it was becomes real scrollback and
/// quitting the program lands the view rows above the prompt. It cannot tell the parked
/// anchor from the live animator's reading — both say "bottom" here — and a pinned
/// `TopLine` happens to saturate to the same answer; the `TopLine` half of
/// `ParkedPrimary`'s lifecycle is held by
/// `sparse_fill_and_alternate_screen_cycles_do_not_accumulate_viewport_offset`.
///
/// A full screen cannot show this: its fill is one row, and the band the alternate screen
/// hands back grows the parked grid by more than that, which zeroes the offset before any
/// drag. A *sparse* screen over deep history can — zsh erasing a completion list leaves
/// exactly that, and §5 fills the whole gap from history.
#[test]
fn a_resize_behind_a_full_screen_program_keeps_the_parked_primary_at_its_bottom() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 1400.0, 2.0);
    renderer.start_clock(0.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    // The band first: a rewrap of a sparse screen over contiguous history pulls that
    // history back onto the screen, so the geometry has to be final before the content
    // that is meant to stay sparse is written.
    session.term_mut().advance(b"\x1b]7784;buf;0;\x07", 0);
    renderer.session = Some(session);
    renderer.sync_chrome();
    let mut setup = String::new();
    for line in 0..120 {
        setup.push_str(&format!("line {line}\r\n"));
    }
    // Three live rows left over contiguous history, then the prompt: the gap §5 fills
    // is most of the screen, well past the band.
    setup.push_str("\x1b[3;1H\x1b[J\x1b]133;A\x07\u{276f} \x1b]133;B\x07\x1b]7784;buf;0;\x07");
    renderer
        .session
        .as_mut()
        .unwrap()
        .term_mut()
        .advance(setup.as_bytes(), 0);
    renderer.apply_scroll(0.0);
    renderer.refresh_row_infos();
    assert!(
        renderer.anchor_gap().1 > 6,
        "the setup's fill does not reach past the band"
    );
    assert!(
        view_holds_only_the_fill(&renderer),
        "the setup is not at the bottom"
    );
    let cell_h = renderer.layout.cell_h;

    renderer
        .session
        .as_mut()
        .unwrap()
        .feed_bytes(b"\x1b[?1049h");
    renderer.poll_session(1.0);
    assert!(renderer.alt_screen(), "the program did not take the screen");
    // A divider dragged well past the band the alternate screen gave back — a shrink
    // smaller than that only ever grows the parked grid — then a width change.
    renderer.resize(1200.0, 1400.0 - 6.0 * cell_h, 2.0);
    renderer.resize(1000.0, 1400.0 - 8.0 * cell_h, 2.0);

    renderer
        .session
        .as_mut()
        .unwrap()
        .feed_bytes(b"\x1b[?1049l");
    renderer.poll_session(2.0);
    assert!(
        !renderer.alt_screen(),
        "the program did not give the screen back"
    );
    assert!(
        renderer.scroll.is_at_bottom(),
        "leaving the program left the animator scrolled back"
    );
    assert!(
        view_holds_only_the_fill(&renderer),
        "the resizes behind the program walked the parked view off the prompt: offset {} \
         with fill {}",
        renderer.session.as_ref().unwrap().view_offset(),
        renderer.anchor_gap().1
    );
}
