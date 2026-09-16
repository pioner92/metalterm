use super::*;

fn progress_value(raw: &[u8]) -> Option<u8> {
    if raw.is_empty() {
        return None;
    }
    let mut value = 0_u16;
    for byte in raw {
        let digit = byte.checked_sub(b'0').filter(|digit| *digit <= 9)?;
        value = value.saturating_mul(10).saturating_add(u16::from(digit));
    }
    Some(value.min(100) as u8)
}

/// Handles one OSC sequence after the `Perform` edge has preserved printable-run order.
pub(super) fn dispatch(t: &mut TermState, params: &[&[u8]], bell_terminated: bool) {
    let Some(kind) = params.first() else { return };
    match *kind {
        b"0" | b"1" | b"2" => {
            if let Some(title) = params.get(1) {
                let title = String::from_utf8_lossy(title);
                if t.title != title {
                    t.title.clear();
                    t.title.push_str(&title);
                    t.title_revision = t.title_revision.wrapping_add(1);
                }
            }
        }
        // OSC 7: the shell reports its working directory as a file URL. Keep the
        // path and whether its host is this machine: over ssh the same path names a
        // different filesystem and must never become a local open target.
        b"7" => {
            let Some(raw) = params.get(1) else { return };
            let Ok(text) = std::str::from_utf8(raw) else {
                return;
            };
            if let Some(rest) = text.strip_prefix("file://")
                && let Some(slash) = rest.find('/')
            {
                t.record_cwd(
                    percent_decode(&rest[slash..]),
                    osc_host_is_local(&rest[..slash]),
                );
            }
        }
        b"8" => {
            // `OSC 8 ; params ; uri ST`. The uri is interned and the pen carries its
            // id, which every printed cell then takes — that is what makes a link
            // survive line wraps, scrolling and a rewrap for free, and what gives a
            // click something to hit-test against. An empty uri closes the link.
            //
            // A uri that is not valid UTF-8 closes the link rather than opening one on
            // a lossily-decoded address: `from_utf8_lossy` would hand the opener a
            // string with U+FFFD where bytes were, and that is not the link anyone
            // wrote.
            t.link_id = params
                .get(2)
                .and_then(|u| std::str::from_utf8(u).ok())
                .filter(|u| !u.is_empty())
                .and_then(|uri| t.links.intern(uri))
                .unwrap_or(NO_LINK);
        }
        // `OSC 4 ; index ; spec [; index ; spec …]`. Sets a palette entry; `spec`
        // of `?` queries it. Real programs (base16-shell and friends) set the
        // whole 16-colour table in one sequence, so every `index;spec` pair after
        // the leading `4` is handled, not just the first.
        //
        // **A set** reaches only 0–15 — the same footprint `apply_sgr` reads for SGR
        // 30-37/90-97. The 256-cube and greyscale ramp stay pinned to the theme like
        // every other exact colour a program asks for by number, so a set
        // past 15 is dropped rather than growing a table nothing else reads.
        //
        // **A query** answers the whole range, which the set's limit had quietly
        // narrowed as well: 16–255 replied nothing at all, and a program that queries
        // and waits for an answer hangs — defect J2-a, with rio and wezterm both
        // answering. The colour is known (`palette_colour`, the same resolution
        // `SGR 38;5;n` paints with), so there was never anything to withhold. Past 255
        // there is no palette to report and all four engines drop it; the bound is
        // checked before the cast, or `4;99999;?` would answer for index 159.
        b"4" => {
            for pair in params[1..].chunks_exact(2) {
                let [index_raw, spec] = pair else { continue };
                let Ok(index) = std::str::from_utf8(index_raw)
                    .unwrap_or_default()
                    .parse::<u16>()
                else {
                    continue;
                };
                if index > 255 {
                    continue;
                }
                let index = index as u8;
                if *spec == b"?" {
                    t.reply.extend_from_slice(&format_colour_reply(
                        &format!("4;{index}"),
                        palette_colour(&t.ansi, &t.theme, index),
                        bell_terminated,
                    ));
                } else if let Some(slot) = t.ansi.get_mut(usize::from(index))
                    && let Some(colour) = parse_colour_spec(spec)
                {
                    *slot = colour;
                }
            }
        }
        // OSC 10/11/12: default foreground / background / cursor colour, set or query.
        // **All three accept a set since R3-10 (decision D-02); two of them used to be
        // query-only.** The reasons they were refused were both about the renderer, and the
        // seam is where they dissolve: *the core's job is to store the value and report it
        // truthfully*, and how the colour is presented stays the renderer's own decision.
        //
        // * OSC 11 was refused because what is actually on screen is the renderer's
        //   separately-owned clear colour (`Renderer::set_theme`, driven by the user's theme
        //   and now by the window materials), so accepting the set would let a later
        //   `OSC 11;?` — the query neovim polls to detect light or dark — report a colour
        //   that was never painted. Under a parity goal that argument loses to a plainer
        //   one: every engine measured accepts it, and a terminal that *refuses* the set and
        //   then answers with something else is lying about the same thing in the other
        //   direction. The renderer stays free to composite it as a tint under the material.
        // * OSC 12 was refused for want of a model slot; `cursor_colour` is that slot, on
        //   the pattern `cursor_shape` and `cursor_visible` already set (ORA-14).
        //
        // Within the model the only thing `theme.bg` feeds is `Pen::resolved`'s substitute
        // background for an *inverse* cell, which is the honest answer there.
        b"10" | b"11" | b"12" => {
            let Some(spec) = params.get(1).copied() else {
                return;
            };
            let current = if *kind == b"11" {
                t.theme.bg
            } else if *kind == b"12" {
                // The renderer's default until a program says otherwise, which is what
                // `None` means; the query must then answer what the cursor actually is.
                t.cursor_colour.unwrap_or(t.theme.accent)
            } else {
                t.theme.fg
            };
            if spec == b"?" {
                t.reply.extend_from_slice(&format_colour_reply(
                    &String::from_utf8_lossy(kind),
                    current,
                    bell_terminated,
                ));
            } else if let Some(colour) = parse_colour_spec(spec) {
                if *kind == b"10" {
                    t.theme.fg = colour;
                    // Cells store resolved colours, so the ones carrying the *old* default
                    // have to be repainted. The background needs no counterpart: a cell's
                    // `bg == 0` already means "the default", whatever that currently is.
                    t.retint_default_foreground(colour);
                } else if *kind == b"11" {
                    t.theme.bg = colour;
                } else {
                    t.cursor_colour = Some(colour);
                }
            }
        }
        // `OSC 104 [; index …]`, and `OSC 110`/`111`/`112` — the inverse of the two
        // arms above. Bare `104` restores the whole palette, `104;1;2` only the
        // indices named; `110`/`111`/`112` restore the default foreground,
        // background and cursor colour.
        //
        // **Each resets exactly what its set stored, and nothing wider.** `104` is
        // the line RIS already ran (`t.ansi = t.theme.ansi()`), so the two spellings
        // cannot drift; `110`/`111` restore `base_fg`/`base_bg`, which is where the
        // theme's own values went when `OSC 10`/`11` overwrote `theme.fg`/`theme.bg`
        // in place; `112` clears `cursor_colour` back to `None`, which is precisely
        // what "no program has asked" means on that slot.
        //
        // **`113`–`119` are deliberately absent.** xterm's list runs to 119 —
        // pointer, Tektronix and highlight colours — and none of their *set* halves
        // (`13`–`19`) exists here. A reset arm for a colour this terminal never
        // stored would be a claim of a capability we do not have, which is the rule
        // `R4e` set for the terminfo and DA1: advertise only what is really there.
        //
        // Measured against wezterm, which is the only witness on this axis — rio's
        // OSC-colour readback answers a constant in this embedding and so cannot
        // distinguish a reset from a refusal (METHOD §6).
        b"104" | b"110" | b"111" | b"112" => {
            match *kind {
                b"104" if params.len() > 1 => {
                    for index_raw in &params[1..] {
                        let Ok(index) = std::str::from_utf8(index_raw)
                            .unwrap_or_default()
                            .parse::<u16>()
                        else {
                            continue;
                        };
                        // Only 0–15 are stored; past that the palette is pinned to
                        // the theme and there is nothing a reset could restore.
                        if let Some(slot) = t.ansi.get_mut(usize::from(index)) {
                            *slot = t.theme.ansi()[usize::from(index)];
                        }
                    }
                }
                b"104" => t.ansi = t.theme.ansi(),
                b"110" => {
                    t.theme.fg = t.base_fg;
                    // The same repaint `OSC 10`'s set owes: cells hold resolved
                    // colours, so the ones carrying the *overridden* default have to
                    // follow it back.
                    t.retint_default_foreground(t.base_fg);
                }
                b"111" => t.theme.bg = t.base_bg,
                _ => t.cursor_colour = None,
            }
        }
        // **J9 — desktop notifications.** `OSC 9 ; body` is the growl/iTerm2 spelling;
        // `OSC 777 ; notify ; title ; body` is the rxvt one. The core parses and
        // surfaces; the shell posts. Consumers: a long build announcing itself, and
        // Claude Code's own bell.
        //
        // **`OSC 9 ; 4` is not a notification.** OSC 9 carries two protocols on one
        // number: the growl body, and ConEmu-style *progress* (`9;4;state;progress`).
        // A terminal that does not separate them hands the user a banner reading
        // `4;50` every time a program reports a percentage. rio tests for the progress
        // form first and falls back (`performer/handler.rs:1158-1168`); so does this.
        // The report is retained as scalar model state. Native chrome consumes it without
        // turning percentage updates into grid damage or desktop notifications.
        b"9" => {
            let Some(body) = params.get(1).copied() else {
                return;
            };
            if body == b"4" {
                let Some(state) = params.get(2).copied() else {
                    return;
                };
                let previous = t
                    .progress_report
                    .and_then(|report| report.progress)
                    .unwrap_or(0);
                let report = match state {
                    b"0" => None,
                    b"1" => Some(ProgressReport {
                        state: ProgressState::Set,
                        progress: Some(
                            params
                                .get(3)
                                .and_then(|raw| progress_value(raw))
                                .unwrap_or(0),
                        ),
                    }),
                    b"2" => Some(ProgressReport {
                        state: ProgressState::Error,
                        progress: Some(
                            params
                                .get(3)
                                .and_then(|raw| progress_value(raw))
                                .unwrap_or(previous),
                        ),
                    }),
                    b"3" => Some(ProgressReport {
                        state: ProgressState::Indeterminate,
                        progress: Some(previous),
                    }),
                    b"4" => Some(ProgressReport {
                        state: ProgressState::Pause,
                        progress: Some(
                            params
                                .get(3)
                                .and_then(|raw| progress_value(raw))
                                .unwrap_or(previous),
                        ),
                    }),
                    _ => return,
                };
                t.progress_report = report;
                t.progress_revision = t.progress_revision.wrapping_add(1);
                return;
            }
            let Ok(body) = std::str::from_utf8(body) else {
                return;
            };
            t.notification = Some(Notification {
                title: String::new(),
                body: body.to_owned(),
            });
        }
        b"777" => {
            if params.len() < 4 || params[1] != b"notify" {
                return;
            }
            let (Ok(title), Ok(body)) = (
                std::str::from_utf8(params[2]),
                std::str::from_utf8(params[3]),
            ) else {
                return;
            };
            t.notification = Some(Notification {
                title: title.to_owned(),
                body: body.to_owned(),
            });
        }
        b"52" => {
            // `OSC 52 ; selection ; base64`. Only a *set* is honoured here; a read
            // (`?`) would let any program that can write to the tty exfiltrate the
            // clipboard, which is why it stays unimplemented rather than gated.
            if let Some(data) = params.get(2)
                && *data != b"?"
                && let Some(text) = decode_base64(data)
            {
                t.clipboard_request = Some(text);
            }
        }
        b"133" => {
            let marker = match params.get(1).copied() {
                Some(b"A") => b'A',
                Some(b"B") => b'B',
                Some(b"C") => b'C',
                Some(b"D") => b'D',
                _ => return,
            };
            let status = params
                .get(2)
                .and_then(|value| std::str::from_utf8(value).ok())
                .and_then(|value| value.parse::<i32>().ok());
            // A native coordinate event is stronger than synthetic cursor steps. Some
            // integrations preserve older fallback fields while adding click_events, so
            // option order must not make the terminal choose the less capable transport.
            let prompt_click = if marker == b'A'
                && params.get(2..).is_some_and(|options| {
                    options.iter().any(|option| *option == b"click_events=2")
                }) {
                crate::PromptClickTransport::ClickEventsRelative
            } else if marker == b'A'
                && params.get(2..).is_some_and(|options| {
                    options.iter().any(|option| *option == b"click_events=1")
                })
            {
                crate::PromptClickTransport::ClickEventsAbsolute
            } else if marker == b'A'
                && params
                    .get(2..)
                    .is_some_and(|options| options.iter().any(|option| *option == b"mt=click-v1"))
            {
                crate::PromptClickTransport::Metalterm
            } else if marker == b'A'
                && params.get(2..).is_some_and(|options| {
                    options
                        .iter()
                        .any(|option| matches!(*option, b"cl=line" | b"cl=m" | b"cl=v" | b"cl=w"))
                })
            {
                // Ghostty currently routes every advertised `cl` capability through the
                // same conservative single-line left/right implementation. Preserve all
                // four protocol spellings even though the richer vertical algorithms are
                // likewise not implemented yet.
                crate::PromptClickTransport::Line
            } else {
                crate::PromptClickTransport::Disabled
            };
            let point = t.semantic_point();
            t.semantic
                .marker_with_prompt_click(marker, point, t.now_ms, status, prompt_click);
            // A new prompt forgets the reported buffer rather than emptying it. The
            // shell that draws this prompt may not be the one that drew the last —
            // `exec bash` keeps the `A` marker and loses the buffer reports — and
            // holding an empty `Some` would pin the dock to a report that will never
            // come again. A shell that does report re-establishes it immediately,
            // from the same batch of bytes.
            if marker == b'A' {
                t.forget_edit_line();
            }
        }
        // The shell's line-editor buffer. See `crate::editline` for why the pinned
        // input is drawn from this rather than from the cells on screen.
        b"7784" => {
            if params.get(1).copied() == Some(editline::SUB_OFF) {
                t.forget_edit_line();
                return;
            }
            if params.get(1).copied() != Some(editline::SUB_BUFFER) {
                return;
            }
            let cursor = params.get(2).copied().unwrap_or(b"0");
            let text = params.get(3).copied().unwrap_or(b"");
            let suggestion = params.get(4).copied().unwrap_or(b"");
            if t.edit_line
                .get_or_insert_default()
                .update_report(cursor, text, suggestion)
            {
                t.edit_line_revision = t.edit_line_revision.wrapping_add(1);
            }
        }
        // Shell-owned context for chrome. Unlike the line-editor report this survives
        // OSC 133's prompt boundary: activation changes the next prompt's context, not
        // the editable command buffer.
        kind if kind == crate::shell_context::OSC => {
            if params.get(1).copied() != Some(crate::shell_context::SUB_VIRTUAL_ENV) {
                return;
            }
            let raw = params.get(2).copied().unwrap_or_default();
            t.title_stack.update_virtual_env(raw);
        }
        // Opt-in shell-startup profiler markers. They are consumed here rather than
        // painted into the grid; a trace must never change what the terminal displays.
        b"7785" => {
            if std::env::var_os("MT_STARTUP_TRACE").is_none() {
                return;
            }
            let Some(elapsed) = params
                .get(1)
                .and_then(|value| std::str::from_utf8(value).ok())
                .and_then(|value| value.parse::<f64>().ok())
                .filter(|value| value.is_finite())
            else {
                return;
            };
            let Some(label) = params
                .get(2)
                .and_then(|value| std::str::from_utf8(value).ok())
            else {
                return;
            };
            if label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
            {
                eprintln!("mt-shell-startup: {elapsed:>8.3} ms {label}");
            }
        }
        _ => {}
    }
}
