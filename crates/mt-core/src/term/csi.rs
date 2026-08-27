use super::*;

#[inline(always)]
fn reverse_wrap_mode_fast_path(
    t: &mut TermState,
    params: &Params,
    intermediates: &[u8],
    action: char,
) -> bool {
    if intermediates.first() != Some(&b'?') {
        return false;
    }

    let mut params = params.iter();
    let mode = params
        .next()
        .and_then(|param| param.first().copied())
        .unwrap_or(0);
    if params.next().is_some() {
        return false;
    }

    let extended = match mode {
        45 => false,
        1045 => true,
        _ => return false,
    };

    match action {
        'h' | 'l' if intermediates == b"?" => {
            let set = action == 'h';
            if extended {
                t.private_modes.set_reverse_extended(set);
            } else {
                t.private_modes.set_reverse(set);
            }
        }
        'p' if intermediates == b"?$" => {
            let enabled = if extended {
                t.private_modes.reverse_extended()
            } else {
                t.private_modes.reverse()
            };
            t.reply.extend_from_slice(b"\x1b[?");
            push_num(&mut t.reply, mode);
            t.reply.push(b';');
            push_num(&mut t.reply, if enabled { 1 } else { 2 });
            t.reply.extend_from_slice(b"$y");
        }
        _ => return false,
    }
    true
}

/// Handles one CSI after the `Perform` edge has preserved printable-run order.
pub(super) fn dispatch(
    t: &mut TermState,
    params: &Params,
    intermediates: &[u8],
    ignore: bool,
    action: char,
) {
    // `vte` marks a CSI ignored after a malformed/overlong parameter or
    // intermediate run. Guessing from the final byte in that state turns broken or
    // unsupported protocol probes into real screen mutations, so the parser's
    // classification is authoritative.
    if ignore {
        return;
    }
    if reverse_wrap_mode_fast_path(t, params, intermediates, action) {
        return;
    }
    // **A surplus parameter makes it a different control function — `R4c-01`.** `CUP`
    // takes two, so `CSI 3;5;1 H` is not a `CUP`, and wezterm, qwertty and libghostty all
    // drop the sequence. We took the first two and discarded the rest, because the only
    // arity `vte` enforces is its own **32-parameter** overflow: the threshold measurement
    // read *"first filler count at which a CUP stops being honoured: mt 31 · rio 31 · wez 1
    // · qw 1 · gh 1"*, with rio on our side of it because it shares vte's ground dispatch
    // with us and not because it made the same decision.
    //
    // Two of the six measured cases changed **content**, which is why this is not
    // cosmetic: `abcde\e[1;1H\e[2;1@` left `"  abcde"` on us against `"abcde"` on both
    // witnesses, and `abcde\e[1;3H\e[0;1K` left `"ab"` against `"abcde"`.
    //
    // **Narrow twice over.** [`fixed_arity`] names only the finals this function actually
    // implements in the standard form, so nothing that used to reach a `_ => {}` changes;
    // and the test is skipped entirely unless `intermediates` is empty, because a final's
    // arity is not a property of the byte on its own — `CSI Pl ; Pr s` is DECSLRM where a
    // bare `CSI s` saves the cursor, and every private form takes a list. A **variadic**
    // final takes as many parameters as it is given, and there every lineage agrees with
    // us; `a7_a_surplus_parameter_…` in `semantics.rs` keeps that half green.
    if intermediates.is_empty()
        && let Some(arity) = fixed_arity(action)
        && params.iter().count() > arity
    {
        return;
    }
    let arg = |n: usize, default: u16| -> u16 {
        params
            .iter()
            .nth(n)
            .and_then(|p| p.first().copied())
            .filter(|&v| v != 0)
            .unwrap_or(default)
    };
    let standard = intermediates.is_empty();
    let private = intermediates == b"?";
    let bg = t.pen.blank(&t.theme);

    match action {
        // Primary DA. We answer as a VT220 that does ANSI colour and nothing we
        // cannot back up: no `4` (sixel) and no `9`, because claiming a capability we
        // have not implemented is worse than staying quiet — the program then sends
        // sequences we drop on the floor.
        'c' if intermediates.is_empty() => t.reply.extend_from_slice(b"\x1b[?62;22c"),
        // Secondary DA: terminal id 0, firmware = our own version, no cartridge.
        'c' if intermediates == b">" => {
            let version = env!("CARGO_PKG_VERSION")
                .split('.')
                .next()
                .and_then(|major| major.parse::<u16>().ok())
                .unwrap_or(0);
            t.reply
                .extend_from_slice(format!("\x1b[>0;{version};1c").as_bytes());
        }
        'n' if intermediates.is_empty() => match arg(0, 0) {
            // DSR: the terminal is fine.
            5 => t.reply.extend_from_slice(b"\x1b[0n"),
            // CPR. One-based, and the *deferred* wrap column is reported as the
            // column the cursor is still on — which is what `readline` needs to work
            // out whether the prompt wrapped.
            6 => t
                .reply
                .extend_from_slice(format!("\x1b[{};{}R", t.row + 1, t.col + 1).as_bytes()),
            _ => {}
        },
        // The private DSR forms this terminal answers: DECXCPR (`?6n`, which also
        // reports the page) and the colour-scheme query (`?996n`), answered from
        // the value the shell last set — dark until it says otherwise. Everything
        // else stays silent, as it did when this arm knew only `?6n`.
        'n' if intermediates == b"?" => match arg(0, 0) {
            6 => t
                .reply
                .extend_from_slice(format!("\x1b[?{};{};1R", t.row + 1, t.col + 1).as_bytes()),
            996 => {
                let bytes = t.color_scheme_bytes();
                t.reply.extend_from_slice(bytes);
            }
            _ => {}
        },
        // XTWINOPS, `CSI Ps [; Ps [; Ps]] t` — I13/I14/I15. Only the reporting and
        // title-stack operations; nothing here moves, resizes, raises or lowers a
        // window, which is the half of xterm's list every modern engine declines.
        //
        // **The three size reports answer from real state**, never from a constant:
        // the cell metrics come from the renderer through `set_cell_size` and the
        // grid from the model. Field order and framing were measured off Ghostty on
        // this machine, not read off a specification — `CSI 14 t` → `\x1b[4;560;756t`,
        // `CSI 16 t` → `\x1b[6;40;18t`, `CSI 18 t` → `\x1b[8;14;42t`, on a 42 × 14
        // grid: height before width in all three, and 14 × 40 = 560, 42 × 18 = 756
        // exactly. rio emits the same three shapes
        // (`crosswords/mod.rs:4425-4461`).
        //
        // **`CSI 21 t` — report the window title — stays refused, and this is a
        // security decision, not a gap.** The title carries whatever the shell put
        // there: the current directory, a branch name, the command running. A
        // program that can write to the tty can already ask; letting it *read back*
        // turns the title into an exfiltration channel with no user action, which is
        // the reasoning `REMEDIATION` §1.6 Group 1 records for `OSC 52` reads. We are
        // not alone in it either — probed on this machine, **Ghostty answers nothing
        // to `CSI 21 t`** while answering 14, 16 and 18 in the same run.
        //
        // Arity follows Ghostty, whose rule is the strictest of the three and the
        // only one that is right about the sub-parameter: a report op carrying extra
        // parameters is dropped (`qwertty-term-vt-0.4.0/src/stream.rs:1534-1546`,
        // `params.len() == 1`), and `22`/`23` act only on the *window* title —
        // `Ps2` of 0 (both) or 2 (window), never 1 (icon), which this terminal does
        // not have. A bare `CSI 22 t` takes the parameter default of 0 and pushes,
        // which is rio's reading and xterm's default-parameter convention that every
        // other arm in this function already follows.
        't' if intermediates.is_empty() => {
            let count = params.len();
            match arg(0, 0) {
                14 if count == 1 => {
                    let (width, height) = t.text_area_px();
                    t.reply.extend_from_slice(b"\x1b[4;");
                    push_num(&mut t.reply, height);
                    t.reply.push(b';');
                    push_num(&mut t.reply, width);
                    t.reply.push(b't');
                }
                16 if count == 1 => {
                    t.reply.extend_from_slice(b"\x1b[6;");
                    push_num(&mut t.reply, t.cell_height_px);
                    t.reply.push(b';');
                    push_num(&mut t.reply, t.cell_width_px);
                    t.reply.push(b't');
                }
                18 if count == 1 => {
                    let (cols, rows) = (t.cols(), t.rows());
                    t.reply.extend_from_slice(b"\x1b[8;");
                    push_num(&mut t.reply, rows);
                    t.reply.push(b';');
                    push_num(&mut t.reply, cols);
                    t.reply.push(b't');
                }
                22 if matches!(arg(1, 0), 0 | 2) => t.push_title(),
                23 if matches!(arg(1, 0), 0 | 2) => t.pop_title(),
                _ => {}
            }
        }
        // DECSCUSR. `0` means "back to the terminal's own default", which is the
        // user's setting — hence `None` rather than a hard-coded block.
        'q' if intermediates == b" " => {
            // Read raw, not through `arg`: that helper treats 0 as "absent" and
            // substitutes the default, and 0 is a meaningful DECSCUSR value.
            let param = params
                .iter()
                .next()
                .and_then(|p| p.first().copied())
                .unwrap_or(1);
            let (shape, blink) = match param {
                1 => (Some(CursorShape::Block), Some(true)),
                2 => (Some(CursorShape::Block), Some(false)),
                3 => (Some(CursorShape::Underline), Some(true)),
                4 => (Some(CursorShape::Underline), Some(false)),
                5 => (Some(CursorShape::Bar), Some(true)),
                6 => (Some(CursorShape::Bar), Some(false)),
                _ => (None, None),
            };
            t.cursor_shape = shape;
            t.cursor_blink = blink;
        }
        // CUU/CUD. Under DECOM the margins are a cage the cursor cannot step out
        // of, which `set_row` applies. With DECOM off they are not: xterm still
        // stops a `CUU` at the top margin when the cursor starts inside the region,
        // and this deliberately does not — that rule is independent of DECOM and
        // belongs with a `CUP` that can also start outside, not smuggled in here.
        'A' if standard => {
            let row = t.row.saturating_sub(arg(0, 1));
            t.set_row(row);
        }
        'B' | 'e' if standard => {
            let row = t.row.saturating_add(arg(0, 1));
            t.set_row(row);
        }
        'C' | 'a' if standard => {
            t.col = t
                .col
                .saturating_add(arg(0, 1))
                .min(t.cols().saturating_sub(1));
            t.wrap_pending = false;
        }
        'D' if standard => {
            let count = arg(0, 1);
            if !t.wrap_pending && count <= t.col {
                t.col -= count;
            } else {
                t.cursor_left(count);
            }
        }
        // CNL/CPL: CUD/CUU with the carriage returned. Ink-family programs (Claude
        // Code among them) repaint their frame with these. They share `set_row` with
        // `CUU`/`CUD` above, so the margin rule is theirs by construction — with
        // DECOM off a scroll margin does not stop the move (the divergence the
        // `'A'` comment documents), and under DECOM the region cages it.
        'E' if standard => {
            let row = t.row.saturating_add(arg(0, 1));
            t.set_row(row);
            t.col = 0;
        }
        'F' if standard => {
            let row = t.row.saturating_sub(arg(0, 1));
            t.set_row(row);
            t.col = 0;
        }
        'G' | '`' if standard => {
            t.col = (arg(0, 1) - 1).min(t.cols().saturating_sub(1));
            t.wrap_pending = false;
        }
        // VPA, and CUP/HVP below: the row argument counts from the origin, which
        // DECOM moves to the top margin. `row_origin` is 0 without it, so the
        // absolute case is the same arithmetic rather than a second branch.
        'd' if standard => {
            let row = t.row_origin().saturating_add(arg(0, 1) - 1);
            t.set_row(row);
        }
        'H' | 'f' if standard => {
            let row = t.row_origin().saturating_add(arg(0, 1) - 1);
            t.set_row(row);
            t.col = (arg(1, 1) - 1).min(t.cols().saturating_sub(1));
        }
        // DECSED/DECSEL (`\e[?J`, `\e[?K`) are **not** handled: they fall through to the
        // catch-all and nothing happens. They differ from ED/EL only for protected cells,
        // and this model has no protection attribute — so aliasing them to the ordinary
        // erase made the one sequence whose entire purpose is to *spare* protected cells
        // remove them, and a form-entry program lost its template (R3-08 / D-03; measured
        // `\e[1"qPROT\e[0"qXXXX\e[1;1H\e[?2K` → ours `""`, rio and wezterm `"PROTXXXXIJ"`,
        // qwertty `"PROT"`). rio and wezterm ignore both entirely, which is the majority,
        // and a no-op is also what our own DA1 promises: selective erase is DA1 parameter
        // **6**, which `\e[?62;22c` deliberately does not advertise. Real DECSCA is an R7
        // capability row — only the ghostty lineage implements it — and it needs a per-cell
        // protection bit against a 20-byte `Cell`, the same side table SGR 58/59 wants.
        //
        // Every other private/intermediate spelling is a different protocol and must not
        // alias ED/EL either, which is what `standard` says here.
        'J' if standard => {
            let (cols, rows, row, col) = (t.cols(), t.rows(), t.row, t.col);
            match params
                .iter()
                .next()
                .and_then(|p| p.first().copied())
                .unwrap_or(0)
            {
                0 => {
                    t.screen.erase_screen_cells(row, col, cols, bg);
                    for r in row + 1..rows {
                        t.screen.erase_screen_cells(r, 0, cols, bg);
                    }
                }
                1 => {
                    for r in 0..row {
                        t.screen.erase_screen_cells(r, 0, cols, bg);
                    }
                    t.screen.erase_screen_cells(row, 0, col + 1, bg);
                }
                2 => {
                    for r in 0..rows {
                        t.screen.erase_screen_cells(r, 0, cols, bg);
                    }
                }
                // ED 3 erases saved lines and leaves the visible display intact.
                // Inline TUIs rely on that distinction after a width change: Codex
                // emits `2J 3J` before repainting its one authoritative viewport. If
                // 3J is ignored, reflowed copies of the old viewport survive in
                // history and appear as duplicate welcome blocks on the first wheel
                // tick. `Screen::clear_history` also returns a scrolled-back user to
                // the live display, as erasing the rows they were reading requires.
                3 => t.screen.clear_history(),
                // Unknown modes are ignored.
                _ => {}
            }
        }
        // DECSEL, the line-wise half of the arm above. Same reason, same non-handling.
        'K' if standard => {
            let (cols, row, col) = (t.cols(), t.row, t.col);
            // A pending wrap parks the cursor on the last column, so erasing from it
            // would eat the character just printed there. Every mainstream engine
            // starts one column later — see `oracle-divergences.md`, B3.
            let from = if t.wrap_pending {
                (col + 1).min(cols)
            } else {
                col
            };
            match params
                .iter()
                .next()
                .and_then(|p| p.first().copied())
                .unwrap_or(0)
            {
                0 => t.screen.erase_cells(row, from, cols, bg),
                1 => t.screen.erase_cells(row, 0, col + 1, bg),
                2 => t.screen.erase_cells(row, 0, cols, bg),
                _ => {}
            }
        }
        'L' if standard => {
            let (top, bottom, row, n) = (t.scroll_top, t.scroll_bottom, t.row, arg(0, 1));
            if row >= top && row <= bottom {
                t.screen.scroll_down(row, bottom, n, bg);
            }
        }
        'M' if standard => {
            let (top, bottom, row, n) = (t.scroll_top, t.scroll_bottom, t.row, arg(0, 1));
            if row >= top && row <= bottom {
                t.scroll_up(row, bottom, n, bg);
            }
        }
        'P' if standard => {
            let (row, col, n) = (t.row, t.col, arg(0, 1));
            t.screen.delete_cells(row, col, n, bg);
        }
        '@' if standard => {
            let (row, col, n) = (t.row, t.col, arg(0, 1));
            t.screen.insert_cells(row, col, n, bg);
        }
        'X' if standard => {
            let (row, col, n, cols) = (t.row, t.col, arg(0, 1), t.cols());
            t.screen
                .erase_cells(row, col, col.saturating_add(n).min(cols), bg);
        }
        'S' if standard => {
            let (top, bottom, n) = (t.scroll_top, t.scroll_bottom, arg(0, 1));
            t.scroll_up(top, bottom, n, bg);
        }
        'T' if standard => {
            let (top, bottom, n) = (t.scroll_top, t.scroll_bottom, arg(0, 1));
            t.screen.scroll_down(top, bottom, n, bg);
        }
        // DECSTBM. The `?` guard is what keeps XTRESTORE (`CSI ? Pm r`, "put these
        // private modes back") out of here: without it `CSI ? 1 r` parsed as a
        // scroll region of `1 .. rows`, passed the sanity check below, and homed the
        // cursor — a visible jump in answer to a sequence that asked for nothing of
        // the sort. The mode stack XTSAVE/XTRESTORE want is not implemented, so both
        // are ignored; `CSI ? Pm s` misses SCOSC below for the same reason.
        'r' if intermediates.is_empty() => {
            let rows = t.rows();
            let top = arg(0, 1) - 1;
            // A bottom past the last row is clamped, not refused — xterm's DECSTBM does
            // `if (bot > MaxRows) bot = MaxRows`, and rio, wezterm and qwertty all follow
            // it. Refusing outright meant `CSI 2;99r` set no region *and* skipped the
            // homing below, so a program that asked for a region scrolled the whole
            // screen (row R4b-01). `top` stays unclamped, as xterm leaves it: a top at or
            // past the bottom still fails `top < bottom` and sets nothing.
            let bottom = params
                .iter()
                .nth(1)
                .and_then(|p| p.first().copied())
                .filter(|&v| v != 0)
                .map_or(rows - 1, |v| v - 1)
                .min(rows - 1);
            if top < bottom {
                t.scroll_top = top;
                t.scroll_bottom = bottom;
                // DECSTBM homes the cursor, and *where* home is is what DECOM
                // decides: the region's top-left with it, the page's without it.
                // This used to home to the margin unconditionally, which put the
                // cursor at an address a program with DECOM off had not asked for
                // — its next `CUP 1;1` and this landed on different rows.
                t.col = 0;
                t.row = t.row_origin();
                t.wrap_pending = false;
            }
        }
        // SCOSC / SCORC: the ANSI spelling of DECSC/DECRC, sharing its one slot the
        // way xterm shares it — a program that saves with `CSI s` and restores with
        // `ESC 8` (or the reverse, which `tput sc`/`rc` and hand-rolled prompts do
        // freely) must not be handed a cursor it never saved.
        //
        // `CSI s` is unambiguous here **only because this terminal implements no
        // left/right margins**: with DECSLRM (`?69`) enabled — which nothing here
        // sets, and there is no `69` arm above — the same sequence means "set the
        // left and right margins" instead, and a terminal that supports both has to
        // fork on the mode. If margins are ever added, this arm forks with them.
        's' if intermediates.is_empty() => t.save_cursor(),
        'u' if intermediates.is_empty() => t.restore_cursor(),
        // The kitty keyboard protocol's four operations, which are four features and
        // not one. `?` asks what is in effect, `>` pushes a level, `<` pops levels,
        // `=` writes the level in place. Same four finals in both lineages —
        // `rio .../performer/handler.rs:1498-1527`,
        // `wezterm .../terminalstate/performer.rs:523-577`.
        //
        // **The query is the advertisement.** A program that gets an answer starts
        // pushing flags and expects its keys back kitty-encoded, and that encoding
        // lives in `mt_shell::keys` — one crate up, outside anything the oracle can
        // witness. `KITTY_KEYBOARD_ADVERTISED` is the one switch that ties the two
        // halves together: it says the encoder on the other side of the seam is
        // reading `keyboard_protocol()`.
        'u' if intermediates == b"?" => {
            if KITTY_KEYBOARD_ADVERTISED {
                t.reply.extend_from_slice(t.kitty_flags_report().as_bytes());
            }
        }
        'u' if intermediates == b">" => t.keyboard.push(kitty_flag_arg(arg(0, 0))),
        'u' if intermediates == b"<" => t.keyboard.pop(arg(0, 1)),
        'u' if intermediates == b"=" => {
            t.keyboard.set(kitty_flag_arg(arg(0, 0)), arg(1, 1));
        }
        'm' if standard => t.apply_sgr(params),
        // XTMODKEYS, `CSI > Pp ; Pv m`. Only resource 4 — `modifyOtherKeys` — is a
        // mode this terminal has anything to do with; xterm's other three
        // (`modifyKeyboard`, `modifyCursorKeys`, `modifyFunctionKeys`) select between
        // encodings we do not vary and are dropped, which is wezterm's answer too
        // (`terminalstate/mod.rs:1960-1965`, a log line and nothing else).
        //
        // An omitted or zero `Pv` turns the mode off — `Some(0) => None` at
        // `wezterm .../terminalstate/mod.rs:1954-1957`. Note the arm above this one:
        // `standard` is what keeps `CSI > 4 ; 0 m` out of `apply_sgr`, and
        // `modify_other_keys_is_not_reinterpreted_as_sgr` is its guard. That test is
        // about the *parse*; this arm is the mode it was parsing.
        'm' if intermediates == b">" => {
            if arg(0, 0) == 4 {
                t.keyboard.modify_other_keys = arg(1, 0).min(2) as u8;
            }
        }
        // REP: repeats the last character `print()` placed. `last_printed` is only
        // ever set by a print, never cleared by anything else — a cursor move or
        // control byte in between does not reset it, matching real xterm, where
        // `x`, move, `REP` still repeats `x`. `None` — nothing has been printed
        // since the terminal opened — is the one case that's a no-op rather than a
        // fallback to space.
        'b' if standard => {
            if let Some(ch) = t.last_printed {
                for _ in 0..arg(0, 1) {
                    t.print_char(ch);
                }
            }
        }
        // TBC: Ps 0 clears the stop at the cursor, whether a program put it there or
        // it came from the power-on grid — the distinction the sparse model used to
        // draw here was defect D3-a. Ps 3 clears every stop, which an all-false table
        // says on its own. Unknown Ps (1, 2 — line/all tabs in an unsupported
        // vertical-tab sense) are ignored, matching how an unknown ED/EL mode is
        // dropped above.
        'g' if standard => match arg(0, 0) {
            0 => {
                if let Some(stop) = t.tab_stops.get_mut(usize::from(t.col)) {
                    *stop = false;
                }
            }
            3 => t.tab_stops.fill(false),
            _ => {}
        },
        // CHT is repeated HT, including HT's refusal to cancel a deferred wrap — see
        // the `b'\t'` arm in `execute` for why (defect D1-a). `CBT` below still clears
        // it: that one moves the cursor *back* off the last column, so the wrap it
        // would have applied has nowhere left to be pending.
        'I' if standard => {
            for _ in 0..arg(0, 1) {
                t.col = t.next_tab_stop(t.col);
            }
        }
        'Z' if standard => {
            for _ in 0..arg(0, 1) {
                t.col = t.prev_tab_stop(t.col);
            }
            t.wrap_pending = false;
        }
        'h' | 'l' if private => {
            let set = action == 'h';
            for p in params.iter() {
                match p.first().copied().unwrap_or(0) {
                    1 => t.application_cursor = set,
                    // DECOM. Switching it either way homes the cursor, because the
                    // coordinates it is sitting on mean something different the
                    // instant the mode changes — leaving it put would strand it at
                    // an address neither side meant. See `row_origin`/`row_limit`
                    // for what the mode actually does to every addressing arm.
                    6 => {
                        t.origin_mode = set;
                        t.col = 0;
                        t.row = t.row_origin();
                        t.wrap_pending = false;
                    }
                    7 => t.autowrap = set,
                    45 => t.private_modes.set_reverse(set),
                    // AT&T 610 / xterm cursor-blink mode. `None` means the user's
                    // setting still owns the cursor; once an application sends the
                    // mode, the renderer follows that explicit value.
                    12 => t.cursor_blink = Some(set),
                    25 => t.cursor_visible = set,
                    // DECNKM: the private-mode spelling of DECKPAM/DECKPNM
                    // (`ESC =` / `ESC >` in `esc_dispatch`). One bit, so the two
                    // spellings cannot drift — a program may set with one and
                    // clear with the other.
                    66 => t.application_keypad = set,
                    2004 => t.bracketed_paste = set,
                    // Focus reporting and alternate scroll. Both are pure mode bits
                    // here: what they *do* happens on an event the model never sees
                    // (a window becoming key, a wheel notch), so each hands the shell
                    // a predicate and the exact bytes — `focus_report` and
                    // `alternate_scroll_keys`.
                    1004 => t.focus_events = set,
                    // Colour-scheme reporting, the same shape as `?1004`: a mode
                    // bit here, the bytes and the trigger with the shell — see
                    // `color_scheme_report` and `set_color_scheme`.
                    2031 => t.report_color_scheme = set,
                    // `?2048`, in-band size reports — the same shape again: a bit
                    // here, the bytes and the trigger in `in_band_size_report`.
                    // **Setting it emits one report immediately**, which is measured
                    // rather than assumed: Ghostty answered `\x1b[48;38;130;1520;2340t`
                    // on the mode set alone, before any resize. That is the whole
                    // point of the mode — a program learns its pixel geometry without
                    // waiting for the user to drag a window — and a terminal that
                    // only reported on resize would leave neovim measuring nothing
                    // until the first drag. Clearing it is silent.
                    2048 => {
                        t.in_band_size_reports = set;
                        if set {
                            let mut out = std::mem::take(&mut t.reply);
                            t.in_band_size_report(&mut out);
                            t.reply = out;
                        }
                    }
                    1007 => t.alternate_scroll = set,
                    // Synchronized output. `h` opens a redraw, `l` closes it; the
                    // renderer withholds frames in between. Deliberately not
                    // idempotence-checked — a program that sends `h` twice means the
                    // second one too, and the renderer's deadline is what bounds it.
                    2026 => t.synchronized_output = set,
                    // `?2027`, grapheme clustering. Settable since `R7-02g` landed the
                    // machinery, and **default set** — which is rio's default
                    // (`crosswords/mod.rs:522`, `grapheme_clustering_default: true`) and,
                    // by rio's own note there, ghostty's and contour's too. Parity is
                    // therefore the mode being *on* unless a program turns it off, not
                    // the reverse. Reset restores the per-codepoint spelling for
                    // everything printed afterwards; cells already stored keep theirs,
                    // exactly as a mode change never rewrites what is already on screen.
                    2027 => t.grapheme_clustering = set,
                    code if t.mouse.set_mode(code, set) => {}
                    // `?1048` is the cursor half of `1049` on its own: xterm splits
                    // `1047` (switch the screen), `1048` (save/restore the cursor)
                    // and `1049` (both). It takes the DECSC slot, which is the slot
                    // xterm's own `1048` saves into — so `ESC 7` … `CSI ?1048l`
                    // round-trips, and it must be listed before the screen-switch
                    // arm below rather than folded into it.
                    1048 => {
                        t.private_modes.set_mode_1048(set);
                        if set {
                            t.save_cursor();
                        } else {
                            t.restore_cursor();
                        }
                    }
                    1045 => t.private_modes.set_reverse_extended(set),
                    // `47`/`1047` are screen-buffer switches without the DECSC half.
                    //
                    // `1049` is "save the cursor *and* switch": it overwrites the
                    // primary screen's DECSC slot before entering, while the alternate
                    // screen has its own persistent slot. An ESC 7 inside the full-screen
                    // program therefore cannot clobber the primary save, but an ESC 8
                    // after exit sees the state 1049 saved on entry — exactly Ghostty's
                    // per-screen behavior.
                    code @ (1047 | 1049 | 47) => {
                        let was_alternate = t.alternate_active();
                        if set {
                            t.enter_alternate(code);
                        } else {
                            t.leave_alternate(code);
                        }
                        // The kitty flag stack belongs to the screen, as it does in
                        // both lineages, so it changes places when the screens do —
                        // a full-screen program that pushes flags and dies without
                        // popping them must not leave the shell underneath it in a
                        // protocol the shell never asked for. Guarded on the
                        // transition rather than on `set`: `enter_alternate` and
                        // `leave_alternate` both return early when they are already
                        // where they are being sent, and a second `?1049h` would
                        // otherwise swap a stack that never moved.
                        if t.alternate_active() != was_alternate {
                            t.keyboard.swap_screens();
                        }
                    }
                    _ => {}
                }
            }
        }
        // ANSI (non-private) modes: `CSI Pm h` / `CSI Pm l`. Structurally the twin of
        // the private arm above, and it has to exist even for a short list — without
        // it every ANSI mode a program sets is dropped silently, IRM included, and
        // `smir`/`rmir` come free with our entry's `use=xterm-256color`.
        'h' | 'l' if intermediates.is_empty() => {
            let set = action == 'h';
            for p in params.iter() {
                match p.first().copied().unwrap_or(0) {
                    // IRM. Applied in `print_char`; `ICH`'s own primitive does the
                    // shifting, so insert mode and `CSI @` cannot drift apart.
                    4 => t.insert_mode = set,
                    // LNM. Applied in `execute`'s line-feed arm. The Return *key*
                    // half is the shell's — see `newline_mode`.
                    20 => t.newline_mode = set,
                    _ => {}
                }
            }
        }
        // DECRQM, DEC-private form: `CSI ? Pm $ p`. Reports whether a mode this
        // terminal recognizes is currently set — the very list `'h'|'l'` above
        // owns, read back rather than kept as a second table that could drift
        // from it. `1` set / `2` reset / `0` not recognized, per the standard.
        //
        // Ghostty reports 1048 as a real set/reset lifecycle even though its action is
        // save/restore. ESC 7/8 and CSI s/u share the cursor slot but do not toggle this
        // bit; only DECSET/DECRST 1048 do.
        'p' if intermediates == b"?$" => {
            let mode = arg(0, 0);
            let owned = match mode {
                1 => Some(t.application_cursor),
                6 => Some(t.origin_mode),
                7 => Some(t.autowrap),
                45 => Some(t.private_modes.reverse()),
                code @ (9 | 1000 | 1002 | 1003 | 1006 | 1016) => t.mouse.mode(code),
                12 => t.cursor_blink,
                25 => Some(t.cursor_visible),
                47 | 1047 | 1049 => Some(t.alternate_active()),
                1048 => Some(t.private_modes.mode_1048()),
                1045 => Some(t.private_modes.reverse_extended()),
                66 => Some(t.application_keypad),
                1004 => Some(t.focus_events),
                2031 => Some(t.report_color_scheme),
                2048 => Some(t.in_band_size_reports),
                1007 => Some(t.alternate_scroll),
                // tmux and neovim both probe for `?2026` before they use it, and read
                // `0` as "not supported" — so this arm is what actually turns the
                // mode on in the wild.
                2026 => Some(t.synchronized_output),
                2004 => Some(t.bracketed_paste),
                // Answered off the same field the `'h'|'l'` arm writes, for the reason
                // the arm below gives about every other mode: a second table drifts.
                2027 => Some(t.grapheme_clustering),
                _ => None,
            };
            let status = match owned {
                Some(true) => 1,
                Some(false) => 2,
                None => 0,
            };
            t.reply.extend_from_slice(b"\x1b[?");
            push_num(&mut t.reply, mode);
            t.reply.push(b';');
            push_num(&mut t.reply, status);
            t.reply.extend_from_slice(b"$y");
        }
        // DECRQM, ANSI form: `CSI Pm $ p`. Read back off the same two flags the
        // plain `'h'|'l'` arm above owns, for the reason the private form gives:
        // a second table would drift from the first. Everything else — SRM, KAM,
        // and the rest of the ANSI list — is honestly reported as "not recognized"
        // rather than guessed at.
        'p' if intermediates == b"$" => {
            let mode = arg(0, 0);
            let owned = match mode {
                4 => Some(t.insert_mode),
                20 => Some(t.newline_mode),
                _ => None,
            };
            let status = match owned {
                Some(true) => 1,
                Some(false) => 2,
                None => 0,
            };
            t.reply
                .extend_from_slice(format!("\x1b[{mode};{status}$y").as_bytes());
        }
        // DECSTR: the soft reset. Same mode cleanup as RIS (`esc_dispatch` `ESC c`)
        // but the screen, scrollback and cursor position are left exactly where
        // they were — a program uses this to unstick a wedged mode without the
        // user losing their place.
        'p' if intermediates == b"!" => {
            t.bracketed_paste = false;
            // Deliberately wider than DEC's list, which does not name the mouse
            // (R6-03, `ADDENDUM.md` §R6.3(c)): wezterm keeps mouse tracking
            // through DECSTR — one witness, convicts nobody — and the literal
            // reading is wezterm's. Ours clears it anyway, for the reason this
            // arm exists at all: a program that died holding a mode must not
            // leave it on, and stray mouse reports at a shell prompt are the
            // canonical such wedge. The line drawn against Q2-a is deliberate —
            // LNM stays because it is a user-facing mode a program rarely holds;
            // the mouse is cleared for the same reason `?1004` and `?2004` are,
            // and dropping only the mouse from this list while keeping those two
            // would leave the arm clearing the rare leaks and keeping the common
            // one. INTENTIONALLY_DIFFERENT, closed by R7-02b; the measured state
            // stays asserted in `compound.rs`'s
            // `the_alt_screen_does_not_save_and_restore_mouse_tracking`.
            t.mouse = Tracking::default();
            t.application_cursor = false;
            // IRM back to replace is named explicitly in DECSTR's own list; the rest
            // are here for the reason the whole sequence exists — a program that died
            // holding a mode must not leave it on.
            //
            // LNM is deliberately absent, where RIS (`esc_dispatch`'s `ESC c`) still
            // clears it: the specification does not list LNM among DECSTR's effects,
            // and wezterm — the only oracle that implements DECSTR at all — keeps it.
            // Defect Q2-a, one witness, so the confidence is capped.
            t.insert_mode = false;
            t.focus_events = false;
            // Same class as `?1004`: a dead program must not leave the shell
            // sending scheme reports at its successor. The light/dark *value*
            // stays — it is the OS's truth, not the program's mode.
            t.report_color_scheme = false;
            // Same class again: a dead program must not leave the terminal narrating
            // every resize at its successor's prompt. The cell metrics are *not*
            // cleared with it — they are the renderer's measurement, not the
            // program's mode, exactly as the light/dark value above is the OS's.
            t.in_band_size_reports = false;
            // Back to the *default*, not to zero — a reset that cleared this would
            // leave the wheel dead for every pager started afterwards.
            t.alternate_scroll = true;
            // A block left open is the definitive wedged mode: the pane shows nothing
            // until the renderer's deadline fires. Both resets exist to unstick
            // exactly this, so neither may leave it holding.
            t.synchronized_output = false;
            // Pinned Ghostty's DECSTR clears classic reverse wrap but preserves
            // the extended mode; RIS clears both in `esc_dispatch`.
            t.autowrap = true;
            t.private_modes.soft_reset();
            t.cursor_visible = true;
            t.scroll_top = 0;
            t.scroll_bottom = t.rows().saturating_sub(1);
            // Both are named in DECSTR's own list: origin mode back to absolute,
            // the keypad back to numeric. Origin mode especially — left set, every
            // later `CUP` in the session is silently offset.
            t.origin_mode = false;
            t.application_keypad = false;
            // `modifyOtherKeys` goes off and the kitty flag stack stays, which is
            // the only reading a lineage gives us: wezterm's soft reset clears
            // `modify_other_keys` (`terminalstate/mod.rs:1268`) and leaves
            // `keyboard_stack` alone — that stack is cleared by `full_reset` only
            // (`term/src/screen.rs:92-94`). A program uses DECSTR to unstick a mode
            // it did not set; the kitty stack it pushed itself is not that.
            t.keyboard.modify_other_keys = 0;
            t.cursor_shape = None;
            t.cursor_blink = None;
            t.shifted_out = false;
            t.g0_is_dec_graphics = false;
            t.g1_is_dec_graphics = false;
            t.pen = Pen::new(&t.theme);
            // Ghostty clears 1048's mode bit but deliberately preserves both saved
            // cursor slots across DECSTR. A later DECRC therefore still restores the
            // pre-soft-reset state.
        }
        // XTVERSION: `CSI > Ps q`. Answered as a DCS string per xterm's own format.
        // The request is a CSI, not a DCS — the reply is simply spelled as one — so
        // this stays here rather than moving in with `hook`/`put`/`unhook` above.
        'q' if intermediates == b">" => {
            let version = env!("CARGO_PKG_VERSION");
            t.reply
                .extend_from_slice(format!("\x1bP>|Metalterm {version}\x1b\\").as_bytes());
        }
        _ => {}
    }
}
