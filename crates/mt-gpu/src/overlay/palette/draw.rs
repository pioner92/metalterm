use super::*;

impl Palette {
    /// `now` is the frame clock, in seconds — the same one [`Self::key`] gets.
    ///
    /// It used to be `f64::MAX` here, on the reasoning that a click is always "now". But
    /// `run` arms the destructive confirm at `now + CONFIRM_SECONDS`, and `f64::MAX` plus
    /// anything is still `f64::MAX`, so the `now < until` test on the *second* click was
    /// `MAX < MAX` — false. Every click re-armed, and a destructive command could not be
    /// run by clicking at all. The armed confirm also never expired, because `advance`
    /// compares a real clock against `f64::MAX`.
    /// The box line `index` occupies, or `None` when the list clipped it away.
    ///
    /// **The one place the list's geometry is computed.** Drawing and hit-testing each
    /// had their own walk, and the two agreed exactly until the list scrolled: one
    /// iterated from the first line and the other skipped to the first *visible* one,
    /// from the same starting `y`, so the highlight sat a whole scroll-distance away
    /// from the pointer. Anything that needs to know where a line is asks here.
    pub(super) fn line_box(
        &self,
        index: usize,
        list_top: f64,
        list_bottom: f64,
        scale: f64,
    ) -> Option<Rect> {
        let line = *self.lines.get(index)?;
        let height = match line {
            Line::Header(_) => HEADER_H_PT,
            Line::Row(_) => ROW_H_PT,
        } * scale;
        let y = list_top + (self.line_offset_pt(index) - self.line_offset_pt(self.scroll)) * scale;
        // A line that would straddle either edge is dropped whole: the design language
        // drops content rather than drawing through it, and a half-drawn row reads as a
        // rendering bug rather than as "there is more".
        if y + height <= list_top || y + height > list_bottom {
            return None;
        }
        Some(Rect {
            x: 0.0,
            y,
            w: 0.0,
            h: height,
        })
    }

    /// The line under `point`, if the pointer is over one.
    pub(super) fn line_at(&self, point: [f64; 2], panel: Rect, scale: f64) -> Option<usize> {
        let list_top = panel.y + (QUERY_H_PT + LIST_PAD_TOP_PT) * scale;
        let list_bottom = panel.bottom() - LIST_PAD_BOTTOM_PT * scale;
        (0..self.lines.len()).find(|index| {
            self.line_box(*index, list_top, list_bottom, scale)
                .is_some_and(|box_| point[1] >= box_.y && point[1] < box_.bottom())
        })
    }

    /// Moves the hover. Returns whether anything changed, so a pointer sliding inside one
    /// row does not rebuild the panel's geometry on every event it delivers.
    pub(in crate::overlay) fn hover(
        &mut self,
        point: Option<[f64; 2]>,
        panel: Rect,
        scale: f64,
    ) -> bool {
        self.pointer = point;
        let line = point
            .and_then(|point| self.line_at(point, panel, scale))
            .filter(|index| matches!(self.lines.get(*index), Some(Line::Row(_))));
        let changed = line != self.hovered;
        self.hovered = line;
        changed
    }

    pub(in crate::overlay) fn click(
        &mut self,
        point: [f64; 2],
        panel: Rect,
        scale: f64,
        now: f64,
    ) -> Option<Action> {
        let index = self.line_at(point, panel, scale)?;
        if !matches!(self.lines.get(index), Some(Line::Row(_))) {
            return None;
        }
        self.select(Some(index), false, now);
        // A click is a deliberate pick, so it runs — but a destructive row still wants
        // its second press, and `run` enforces that against a real clock.
        self.run(now, true)
    }

    /// A wheel notch, in lines. Re-resolves the hover against the content that moved
    /// under the stationary pointer.
    pub(in crate::overlay) fn scroll(&mut self, lines: f64, panel: Rect, scale: f64) {
        let delta = lines.round() as isize;
        let max = self.lines.len().saturating_sub(1);
        self.scroll = (self.scroll as isize - delta).clamp(0, max as isize) as usize;
        let pointer = self.pointer;
        self.hover(pointer, panel, scale);
    }

    /// Advances what is left on the CPU.
    ///
    /// Not the band: §6.1's ease runs in the vertex stage now, so it neither rebuilds
    /// this panel's geometry nor reports itself here. It still has to keep the display
    /// awake, and that is [`Self::wake_for`] — told once, at the keypress, rather than
    /// on every frame of the journey.
    pub(in crate::overlay) fn advance(&mut self, _dt: f64, now: f64) -> bool {
        if let Some((_, until)) = self.confirm
            && now >= until
        {
            self.confirm = None;
        }
        self.confirm.is_some()
    }

    /// How long the display still has to be woken for, seconds.
    pub(in crate::overlay) fn wake_for(&self, now: f64) -> f64 {
        self.ease.remaining_seconds(now)
    }

    // ---- drawing (§7) -------------------------------------------------------

    pub(in crate::overlay) fn draw(
        &self,
        kit: &mut Kit,
        panel: Rect,
        opacity: f64,
        now: f64,
        time_ms: u32,
    ) {
        let scale = kit.metrics().scale;
        // The palette is always behind `scrim` (mod.rs), so its shadow needs the
        // stronger of the two alphas to still separate it from an already-dark backdrop.
        controls::panel(kit, panel, PANEL_RADIUS_PT, opacity, scale, true);
        self.draw_query(kit, panel, opacity, time_ms, scale);
        self.draw_list(kit, panel, opacity, now, time_ms, scale);
    }

    fn draw_query(&self, kit: &mut Kit, panel: Rect, opacity: f64, time_ms: u32, scale: f64) {
        let left = panel.x + QUERY_PAD_X_PT * scale;
        let (baseline, line_h) = kit.text_metrics(QUERY_PT, WEIGHT_REGULAR);
        let baseline_y = panel.y + (QUERY_H_PT * scale - line_h) / 2.0 + baseline;

        let prompt = "\u{276f}";
        let advance = kit.text(
            prompt,
            [left, baseline_y],
            QUERY_PT,
            WEIGHT_REGULAR,
            with_alpha(kit.theme().d2(), opacity as f32),
        );
        let query_x = left + advance + 9.0 * scale;
        let width = kit.text(
            &self.query,
            [query_x, baseline_y],
            QUERY_PT,
            WEIGHT_REGULAR,
            // §3: "Query text | 11 pt, `f`" — the role at full weight, not a fraction of
            // it. The query is what the user is typing; it is not secondary to anything.
            controls::ink(kit, Role::Fg, 1.0, opacity),
        );

        // The caret blinks on the shader's shared curve, so an open palette with nothing
        // happening still uploads nothing per frame.
        kit.push_shape(ShapeInstance {
            origin: [
                (query_x + width + 1.0 * scale) as f32,
                (baseline_y - CARET_H_PT * scale * 0.82) as f32,
            ],
            size: [(CARET_W_PT * scale) as f32, (CARET_H_PT * scale) as f32],
            radius: 0.0,
            stroke_w: 0.0,
            fill: controls::ink(kit, Role::Accent, 1.0, opacity),
            stroke_col: 0,
            grad_to: 0,
            birth_ms: time_ms,
            anim: shape_anim::PULSE,
            square_corners: 0,
        });

        let counter_w = kit.text_width(&self.counter, COUNTER_PT, WEIGHT_REGULAR);
        let (cb, cl) = kit.text_metrics(COUNTER_PT, WEIGHT_REGULAR);
        kit.text(
            &self.counter,
            [
                panel.right() - QUERY_PAD_X_PT * scale - counter_w,
                panel.y + (QUERY_H_PT * scale - cl) / 2.0 + cb,
            ],
            COUNTER_PT,
            WEIGHT_REGULAR,
            with_alpha(kit.theme().d2(), opacity as f32),
        );

        controls::rule(
            kit,
            panel.x,
            panel.y + QUERY_H_PT * scale,
            panel.w,
            opacity as f32,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_list(
        &self,
        kit: &mut Kit,
        panel: Rect,
        opacity: f64,
        now: f64,
        time_ms: u32,
        scale: f64,
    ) {
        let list_top = panel.y + (QUERY_H_PT + LIST_PAD_TOP_PT) * scale;
        let list_bottom = panel.bottom() - LIST_PAD_BOTTOM_PT * scale;
        let left = panel.x + LIST_PAD_X_PT * scale;
        let width = panel.w - 2.0 * LIST_PAD_X_PT * scale;
        let scrolled = self.line_offset_pt(self.scroll) * scale;

        if self.lines.is_empty() {
            // §6.4: one dim row, and the panel does not collapse or resize.
            let (baseline, line_h) = (kit.body_baseline(), kit.buffer_line_height());
            kit.body(
                "no command matches",
                [
                    left + ROW_PAD_X_PT * scale,
                    list_top + (ROW_H_PT * scale - line_h) / 2.0 + baseline,
                ],
                controls::ink(kit, Role::Dim, 1.0, opacity),
            );
            return;
        }

        // The band first, so every row's text lands on top of it — and at its *target*,
        // because §7.2's journey is the vertex stage's now (`shape_anim::SLIDE`).
        let band_y = list_top + self.ease.target() * scale - scrolled;
        if band_y >= list_top - ROW_H_PT * scale && band_y < list_bottom {
            kit.row_in(
                Rect {
                    x: left,
                    y: band_y,
                    w: width,
                    h: ROW_H_PT * scale,
                },
                ROW_RADIUS_PT * scale,
                // Re-anchored on every rebuild: the delta is what is left *now* and the
                // birth is this frame, so the shader never has to be told about a past
                // it cannot see.
                RowStyle::Band {
                    anim: shape_anim::slide(self.ease.remaining(now) * scale),
                    birth_ms: time_ms,
                },
            );
        }

        // Under the band, so a hovered *and* selected row reads as selected: the band is
        // the thing `⏎` acts on, and it must never be the one that gets covered.
        if let Some(hovered) = self.hovered.filter(|index| *index != self.selected)
            && let Some(box_) = self.line_box(hovered, list_top, list_bottom, scale)
        {
            kit.row_in(
                Rect {
                    x: left,
                    y: box_.y,
                    w: width,
                    h: box_.h,
                },
                ROW_RADIUS_PT * scale,
                RowStyle::Hover,
            );
        }

        for index in 0..self.lines.len() {
            let Some(box_) = self.line_box(index, list_top, list_bottom, scale) else {
                continue;
            };
            match self.lines[index] {
                Line::Header(group) => {
                    let (baseline, _) = kit.text_metrics(controls::EYEBROW_PT, WEIGHT_MEDIUM);
                    controls::eyebrow(
                        kit,
                        group.label(),
                        left + ROW_PAD_X_PT * scale,
                        box_.y + 5.0 * scale + baseline,
                        opacity,
                    );
                }
                Line::Row(position) => {
                    self.draw_row(kit, position, index, left, box_.y, width, opacity, scale);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_row(
        &self,
        kit: &mut Kit,
        position: usize,
        line: usize,
        left: f64,
        y: f64,
        width: f64,
        opacity: f64,
        scale: f64,
    ) {
        let ranked = self.ranked[position];
        let command = &self.commands[ranked.command];
        let selected = line == self.selected;
        let (baseline, line_h) = (kit.body_baseline(), kit.buffer_line_height());
        let text_x = left + ROW_PAD_X_PT * scale;
        let baseline_y = y + (ROW_H_PT * scale - line_h) / 2.0 + baseline;

        // The keybinding column is right-aligned and always present when there is one:
        // the palette is how bindings are learned (§8).
        let mut budget = width - 2.0 * ROW_PAD_X_PT * scale;
        let confirming = matches!(self.confirm, Some((index, _)) if index == ranked.command);
        let right_label = if confirming {
            Some("press again")
        } else {
            command.binding
        };
        if let Some(label) = right_label {
            let w = kit.text_width(label, COUNTER_PT, WEIGHT_REGULAR);
            // §6.3: a destructive command renders its binding column in `error`.
            let role = if confirming {
                Role::Warn
            } else if command.destructive {
                Role::Err
            } else {
                Role::Dim
            };
            // On the selected row the band is behind it, and `dim` against the band is
            // the same value — the binding would vanish on exactly the row the user is
            // looking at. The role is kept; the alpha is not.
            let ink = if selected && role == Role::Dim {
                with_alpha(Role::Fg.color(kit.theme()), (0.72 * opacity) as f32)
            } else {
                controls::ink(kit, role, 1.0, opacity)
            };
            kit.text(
                label,
                [left + width - ROW_PAD_X_PT * scale - w, baseline_y],
                COUNTER_PT,
                WEIGHT_REGULAR,
                ink,
            );
            budget -= w + 9.0 * scale;
        }

        let cells =
            &self.cells[ranked.cells.0 as usize..(ranked.cells.0 + ranked.cells.1) as usize];
        let cell_w = kit.body_width("0");
        // §5.1: the same `matchRun` buffer search, completion and fuzzy find call, so
        // consecutive matched cells merge into one run rather than into a row of chips.
        kit.match_runs(
            cells,
            text_x,
            cell_w,
            y + 3.0 * scale,
            ROW_H_PT * scale - 6.0 * scale,
            Role::Accent,
            MatchMode::Fill,
            selected,
        );

        // The design: "`f` at rest, `#ffd0a2` when selected". That literal is the theme's `link`
        // — Metalterm's `l` is exactly `#ffd0a2` — so the selected label reads a role
        // rather than a colour, and every other palette follows it.
        let plain = if selected {
            controls::ink(kit, Role::Link, 1.0, opacity)
        } else {
            controls::ink(kit, Role::Fg, 1.0, opacity)
        };
        let accent = controls::ink(kit, Role::Accent, 1.0, opacity);
        draw_matched(
            kit,
            &command.title,
            cells,
            [text_x, baseline_y],
            cell_w,
            accent,
            plain,
            budget,
        );
    }
}
