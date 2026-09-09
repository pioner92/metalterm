use super::*;

const MAX_PROMPT_CLICK_STEPS: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptClickSurface {
    Dock,
    Grid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptClickEncoding {
    Rejected,
    NoOp,
    Write,
}

/// Immutable mouse-down witness. The mouse-up path recomputes the same value: Dock edit-line
/// revisions, synthetic cursor changes, prompt transitions and changed targets cancel the
/// gesture. Native coordinate transports revalidate the live prompt and cell, then leave
/// the shell authoritative over its current multiline editor layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptClickCandidate {
    surface: PromptClickSurface,
    current: usize,
    target: usize,
    revision: u64,
    transport: mt_core::PromptClickTransport,
    event_cell: Option<(u16, u16)>,
}

impl PromptClickCandidate {
    #[must_use]
    pub const fn dock_target(self) -> Option<usize> {
        match self.surface {
            PromptClickSurface::Dock => Some(self.target),
            PromptClickSurface::Grid => None,
        }
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn is_dock(self) -> bool {
        matches!(self.surface, PromptClickSurface::Dock)
    }
}

impl Renderer {
    /// Resolves a plain single press without allocating or changing the model.
    pub fn prompt_click_candidate_at(
        &self,
        device: [f64; 2],
        cell: Option<(u16, u16)>,
    ) -> Option<PromptClickCandidate> {
        // The PTY and displayed model intentionally differ during a Nu resize.
        // A click must wait for the new prompt geometry, including mouse-up for
        // a press witnessed before the transition.
        if self.native_resize.is_some() {
            return None;
        }
        if let Some(target) = self.dock_caret_boundary_at(device) {
            let session = self.session.as_ref()?;
            let line = session.edit_line()?;
            return Some(PromptClickCandidate {
                surface: PromptClickSurface::Dock,
                // EditLine clamps the reported cursor while decoding, so this is already
                // an in-bounds character offset. Recounting the complete buffer here made
                // each press and release O(command length).
                current: line.cursor(),
                target,
                revision: session.edit_line_revision(),
                transport: mt_core::PromptClickTransport::Metalterm,
                event_cell: None,
            });
        }
        let (col, row) = cell?;
        let session = self.session.as_ref()?;
        let plan = session.prompt_click_plan(col, row)?;
        Some(PromptClickCandidate {
            surface: PromptClickSurface::Grid,
            current: plan.current,
            target: plan.target,
            revision: session.semantic_revision(),
            transport: plan.transport,
            event_cell: Some(plan.event_cell),
        })
    }

    /// Commits only the exact state witnessed on mouse-down. Returns whether the click
    /// still belonged to an editable input, including the no-op case where it hit the
    /// current caret.
    pub fn commit_prompt_click(
        &mut self,
        candidate: PromptClickCandidate,
        device: [f64; 2],
        cell: Option<(u16, u16)>,
        now: f64,
    ) -> bool {
        if self.prompt_click_candidate_at(device, cell) != Some(candidate) {
            return false;
        }
        let application_cursor = self
            .session
            .as_ref()
            .is_some_and(mt_core::Session::application_cursor);
        let mut out = std::mem::take(&mut self.mouse_scratch);
        out.clear();
        match encode_prompt_click(&mut out, candidate, application_cursor) {
            PromptClickEncoding::Rejected => {
                self.mouse_scratch = out;
                return false;
            }
            PromptClickEncoding::NoOp => {
                self.mouse_scratch = out;
                return true;
            }
            PromptClickEncoding::Write => {}
        }
        let accepted = self
            .session
            .as_ref()
            .is_some_and(|session| session.write(&out));
        self.mouse_scratch = out;
        if accepted {
            self.pacer.note_input_activity(now);
        }
        accepted
    }

    /// Moves the shell editor's real cursor to the active end of a settled dock
    /// selection. Pointer motion stays entirely local; this is called once on mouse-up so
    /// the next ordinary key is ordered after one compact cursor synchronization rather
    /// than after a stream of writes from `mouseDragged:`.
    ///
    /// The selection names the exact `dock_text` snapshot. If the shell changed that
    /// buffer during the gesture, fail closed and let the next model reconciliation clear
    /// the stale range instead of moving within a different command.
    pub fn sync_dock_selection_head(&mut self, now: f64) -> bool {
        let Some(target) = self.dock_selection_head() else {
            return false;
        };
        let (current, chars) = {
            let Some(session) = self.session.as_ref() else {
                return false;
            };
            let Some(line) = session.edit_line() else {
                return false;
            };
            if self.dock_text != line.text() {
                return false;
            }
            (line.cursor(), line.text().chars().count())
        };
        let mut out = [0u8; 64];
        let Some(len) = super::dock_selection::encode_dock_cursor(&mut out, chars, target) else {
            return false;
        };
        if current == target {
            return true;
        }
        let accepted = self
            .session
            .as_ref()
            .is_some_and(|session| session.write(&out[..len]));
        if accepted {
            self.pacer.note_input_activity(now);
        }
        accepted
    }

    /// Finds a stable device-pixel point which resolves through the production hit-test
    /// to the requested live editor state. AppKit E2E uses this only to aim a real
    /// `NSEvent`; the test offers it to the shipped responder selectors and it still
    /// crosses view conversion, mouse-down, mouse-up and the PTY write path normally.
    #[doc(hidden)]
    pub fn prompt_click_point_for_test(
        &mut self,
        current: usize,
        target: usize,
        now: f64,
    ) -> Option<([f64; 2], PromptClickCandidate)> {
        // Offscreen AppKit fixtures do not acquire a drawable, but hit-testing must use
        // the same Dock geometry a visible frame would build. Rebuilding the CPU overlay
        // layer here creates that geometry without presenting or touching a GPU command
        // buffer; production never calls this test seam.
        if self.dock_is_input() {
            self.rebuild_overlay_layer(now);
        }
        if let Some(geometry) = self.dock_geometry.filter(|_| self.dock_is_input()) {
            let line = self.session.as_ref()?.edit_line()?;
            let visible = line
                .text()
                .get(geometry.visible_byte_start..geometry.visible_byte_end)?;
            let relative = target.checked_sub(geometry.hidden_chars)?;
            if relative <= visible.chars().count() {
                let cells: u32 = visible
                    .chars()
                    .take(relative)
                    .map(|ch| u32::from(mt_core::char_width(ch)))
                    .sum();
                let band = self.layout.card_band();
                let point = [
                    geometry.text_x + f64::from(cells) * geometry.cell,
                    band.0 + band.1 * 0.5,
                ];
                if let Some(candidate) = self.prompt_click_candidate_at(point, None)
                    && candidate.current == current
                    && candidate.target == target
                {
                    return Some((point, candidate));
                }
            }
        }

        for (row, info) in self.rows.iter().enumerate() {
            let row = u16::try_from(row).ok()?;
            for col in 0..self.layout.cols {
                let point = [
                    self.layout.pad_x + (f64::from(col) + 0.25) * self.layout.cell_w,
                    f64::from(info.y) + self.layout.cell_h * 0.5,
                ];
                if let Some(candidate) = self.prompt_click_candidate_at(point, Some((col, row)))
                    && candidate.current == current
                    && candidate.target == target
                {
                    return Some((point, candidate));
                }
            }
        }
        None
    }

    #[doc(hidden)]
    #[must_use]
    pub fn prompt_click_state_for_test(&self) -> (bool, bool, bool) {
        let expects = self
            .session
            .as_ref()
            .is_some_and(mt_core::Session::expects_edit_line);
        let reported = self
            .session
            .as_ref()
            .and_then(mt_core::Session::edit_line)
            .is_some();
        (expects, reported, self.dock_is_input())
    }
}

fn encode_prompt_click(
    out: &mut Vec<u8>,
    candidate: PromptClickCandidate,
    application_cursor: bool,
) -> PromptClickEncoding {
    let steps = candidate.current.abs_diff(candidate.target);
    let (left, right): (&[u8], &[u8]) = match candidate.transport {
        mt_core::PromptClickTransport::Disabled => return PromptClickEncoding::Rejected,
        mt_core::PromptClickTransport::Metalterm => {
            (mt_core::PROMPT_CLICK_LEFT, mt_core::PROMPT_CLICK_RIGHT)
        }
        mt_core::PromptClickTransport::Line if application_cursor => (b"\x1bOD", b"\x1bOC"),
        mt_core::PromptClickTransport::Line => (b"\x1b[D", b"\x1b[C"),
        mt_core::PromptClickTransport::ClickEventsAbsolute
        | mt_core::PromptClickTransport::ClickEventsRelative => {
            let Some(cell) = candidate.event_cell else {
                return PromptClickEncoding::Rejected;
            };
            append_sgr_click(out, cell);
            return PromptClickEncoding::Write;
        }
    };
    if steps == 0 {
        return PromptClickEncoding::NoOp;
    }
    if steps > MAX_PROMPT_CLICK_STEPS {
        return PromptClickEncoding::Rejected;
    }
    let key = if candidate.target < candidate.current {
        left
    } else {
        right
    };
    out.reserve(key.len().saturating_mul(steps));
    for _ in 0..steps {
        out.extend_from_slice(key);
    }
    PromptClickEncoding::Write
}

fn append_sgr_click(out: &mut Vec<u8>, (col, row): (u16, u16)) {
    out.extend_from_slice(b"\x1b[<0;");
    append_decimal(out, u32::from(col) + 1);
    out.push(b';');
    append_decimal(out, u32::from(row) + 1);
    out.push(b'M');
}

fn append_decimal(out: &mut Vec<u8>, value: u32) {
    let mut digits = [0u8; 10];
    let mut value = value;
    let mut start = digits.len();
    loop {
        start -= 1;
        digits[start] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    out.extend_from_slice(&digits[start..]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_resize_rejects_clicks_until_the_editor_geometry_is_current() {
        let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let mut renderer = Renderer::new(ctx, 2.0).unwrap();
        renderer.dock_startup = DockStartupState::Hidden;
        renderer.resize(1200.0, 700.0, 2.0);
        let size = renderer.win_size();
        let mut session = Session::spawn(size).expect("could not spawn a session");
        session.feed_bytes(b"\x1bc\x1b]133;A;click_events=1\x07nu> \x1b]133;B\x07echo");
        session.pump(0);
        renderer.session = Some(session);
        renderer.refresh_row_infos();
        let candidate = renderer
            .prompt_click_candidate_at([0.0; 2], Some((5, 0)))
            .unwrap();
        for awaiting_query in [true, false] {
            renderer.native_resize = Some(super::super::session::NativeResize {
                size,
                cell_px: (8, 16),
                bounded: false,
                deadline: 1.0,
                paint_revision: 0,
                awaiting_query,
            });
            assert!(
                renderer
                    .prompt_click_candidate_at([0.0; 2], Some((5, 0)))
                    .is_none()
            );
            assert!(!renderer.commit_prompt_click(candidate, [0.0; 2], Some((5, 0)), 0.5));
        }
        renderer.native_resize = None;
        assert_eq!(
            renderer.prompt_click_candidate_at([0.0; 2], Some((5, 0))),
            Some(candidate)
        );
    }

    fn candidate(
        current: usize,
        target: usize,
        transport: mt_core::PromptClickTransport,
    ) -> PromptClickCandidate {
        PromptClickCandidate {
            surface: PromptClickSurface::Grid,
            current,
            target,
            revision: 1,
            transport,
            event_cell: Some((4, 2)),
        }
    }

    #[test]
    fn a_stale_candidate_is_not_equal_to_a_new_editor_state() {
        let base = PromptClickCandidate {
            surface: PromptClickSurface::Grid,
            current: 10,
            target: 4,
            revision: 7,
            transport: mt_core::PromptClickTransport::Line,
            event_cell: Some((4, 2)),
        };
        assert_ne!(
            base,
            PromptClickCandidate {
                revision: 8,
                ..base
            }
        );
        assert_ne!(base, PromptClickCandidate { current: 9, ..base });
    }

    #[test]
    fn only_a_dock_candidate_exposes_a_selection_boundary() {
        let grid = PromptClickCandidate {
            surface: PromptClickSurface::Grid,
            current: 4,
            target: 2,
            revision: 1,
            transport: mt_core::PromptClickTransport::Metalterm,
            event_cell: Some((2, 0)),
        };
        assert_eq!(grid.dock_target(), None);
        assert_eq!(
            PromptClickCandidate {
                surface: PromptClickSurface::Dock,
                event_cell: None,
                ..grid
            }
            .dock_target(),
            Some(2)
        );
    }

    #[test]
    fn sgr_click_coordinates_are_formatted_without_allocation_helpers() {
        let mut out = Vec::new();
        append_sgr_click(&mut out, (4, 2));
        assert_eq!(out, b"\x1b[<0;5;3M");

        out.clear();
        append_sgr_click(&mut out, (u16::MAX, u16::MAX));
        assert_eq!(out, b"\x1b[<0;65536;65536M");
    }

    #[test]
    fn every_transport_encodes_the_exact_pty_payload() {
        let mut out = Vec::new();
        assert_eq!(
            encode_prompt_click(
                &mut out,
                candidate(3, 1, mt_core::PromptClickTransport::Metalterm),
                false,
            ),
            PromptClickEncoding::Write
        );
        assert_eq!(
            out,
            [mt_core::PROMPT_CLICK_LEFT, mt_core::PROMPT_CLICK_LEFT].concat()
        );

        out.clear();
        assert_eq!(
            encode_prompt_click(
                &mut out,
                candidate(1, 3, mt_core::PromptClickTransport::Line),
                false,
            ),
            PromptClickEncoding::Write
        );
        assert_eq!(out, b"\x1b[C\x1b[C");

        out.clear();
        encode_prompt_click(
            &mut out,
            candidate(3, 1, mt_core::PromptClickTransport::Line),
            true,
        );
        assert_eq!(out, b"\x1bOD\x1bOD");

        out.clear();
        encode_prompt_click(
            &mut out,
            candidate(99, 0, mt_core::PromptClickTransport::ClickEventsRelative),
            false,
        );
        assert_eq!(out, b"\x1b[<0;5;3M");
    }

    #[test]
    fn no_op_invalid_and_excessive_moves_never_write_bytes() {
        let mut out = Vec::new();
        assert_eq!(
            encode_prompt_click(
                &mut out,
                candidate(4, 4, mt_core::PromptClickTransport::Metalterm),
                false,
            ),
            PromptClickEncoding::NoOp
        );
        assert!(out.is_empty());

        assert_eq!(
            encode_prompt_click(
                &mut out,
                candidate(0, 1, mt_core::PromptClickTransport::Disabled),
                false,
            ),
            PromptClickEncoding::Rejected
        );
        assert!(out.is_empty());

        assert_eq!(
            encode_prompt_click(
                &mut out,
                candidate(
                    0,
                    MAX_PROMPT_CLICK_STEPS + 1,
                    mt_core::PromptClickTransport::Metalterm,
                ),
                false,
            ),
            PromptClickEncoding::Rejected
        );
        assert!(out.is_empty());

        assert_eq!(
            encode_prompt_click(
                &mut out,
                candidate(
                    0,
                    MAX_PROMPT_CLICK_STEPS,
                    mt_core::PromptClickTransport::Metalterm,
                ),
                false,
            ),
            PromptClickEncoding::Write
        );
        assert_eq!(
            out.len(),
            mt_core::PROMPT_CLICK_RIGHT.len() * MAX_PROMPT_CLICK_STEPS
        );
        out.clear();

        let mut missing_cell = candidate(0, 0, mt_core::PromptClickTransport::ClickEventsAbsolute);
        missing_cell.event_cell = None;
        assert_eq!(
            encode_prompt_click(&mut out, missing_cell, false),
            PromptClickEncoding::Rejected
        );
        assert!(out.is_empty());
    }
}
