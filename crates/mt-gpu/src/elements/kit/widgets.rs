use super::*;

impl<'a> Kit<'a> {
    /// §3.1. Status indicator — **the only way to show a state word**.
    ///
    /// `y` is the pill's vertical **centre**. Returns its width so callers can lay out a
    /// run (`x += pill(...) + 8`).
    pub fn pill(
        &mut self,
        label: &str,
        x: f64,
        y: f64,
        role: Role,
        size: f64,
        align: Align,
    ) -> f64 {
        let scale = self.m.scale;
        let set = self.faces.get_or_open(self.atlas, size, WEIGHT_SEMIBOLD);
        let label_w = run_width(self.atlas, set, label);
        let face = self.atlas.face_set(set).primary();
        let baseline_from_centre = face.baseline() - face.cell_height() / 2.0;

        let width = label_w + PAD_PT * scale;
        let height = (size + 7.0) * scale;
        let origin_x = match align {
            Align::Leading => x,
            Align::Trailing => x - width,
        };

        self.list.shapes.push(ShapeInstance {
            origin: [origin_x as f32, (y - height / 2.0) as f32],
            size: [width as f32, height as f32],
            radius: (height / 2.0) as f32,
            stroke_w: self.m.hairline as f32,
            fill: role.at(self.theme, 0.13),
            stroke_col: role.at(self.theme, 0.30),
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });

        // Centred, with the baseline half a point below the pill's centre (§3.1).
        let pen = [
            (origin_x + (width - label_w) / 2.0) as f32,
            (y + baseline_from_centre + 0.5 * scale) as f32,
        ];
        push_run(
            self.atlas,
            set,
            label,
            pen,
            role.at(self.theme, 0.95),
            &mut self.list.glyphs,
        );
        width
    }

    /// What [`Self::pill`] would return, without drawing it — for callers that must
    /// budget space before committing to a layout.
    pub fn pill_width(&mut self, label: &str, size: f64) -> f64 {
        let set = self.faces.get_or_open(self.atlas, size, WEIGHT_SEMIBOLD);
        run_width(self.atlas, set, label) + PAD_PT * self.m.scale
    }

    /// §3.4. Keycap chip. Keys are **always** chips — never inverted text, never a bare
    /// glyph in a help bar. Returns the advance to the next chip.
    pub fn kbd(&mut self, label: &str, x: f64, y: f64) -> f64 {
        const SIZE_PT: f64 = 9.5;
        const HEIGHT_PT: f64 = 17.0;

        let scale = self.m.scale;
        let set = self.faces.get_or_open(self.atlas, SIZE_PT, WEIGHT_SEMIBOLD);
        let label_w = run_width(self.atlas, set, label);
        let face = self.atlas.face_set(set).primary();
        let baseline_from_centre = face.baseline() - face.cell_height() / 2.0;

        let width = label_w + 14.0 * scale;
        let height = HEIGHT_PT * scale;

        self.list.shapes.push(ShapeInstance {
            origin: [x as f32, (y - height / 2.0) as f32],
            size: [width as f32, height as f32],
            radius: self.m.chip_radius as f32,
            stroke_w: self.m.hairline as f32,
            fill: Role::Fg.at(self.theme, 0.07),
            stroke_col: Role::Fg.at(self.theme, 0.18),
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });

        let pen = [
            (x + (width - label_w) / 2.0) as f32,
            (y + baseline_from_centre) as f32,
        ];
        push_run(
            self.atlas,
            set,
            label,
            pen,
            Role::Fg.at(self.theme, 0.8),
            &mut self.list.glyphs,
        );
        width + 7.0 * scale
    }

    /// What [`Self::kbd`] would return, without drawing it — for callers that must know
    /// whether a binding fits a row before they commit to one.
    pub fn kbd_advance(&mut self, label: &str) -> f64 {
        const SIZE_PT: f64 = 9.5;
        let set = self.faces.get_or_open(self.atlas, SIZE_PT, WEIGHT_SEMIBOLD);
        run_width(self.atlas, set, label) + 14.0 * self.m.scale + 7.0 * self.m.scale
    }

    /// §3.3. List-row background. **Every** selected row in the product is this shape —
    /// a completion row, a table row and a picker row are pixel-identical.
    pub fn row(&mut self, y: f64, height: f64, element_width: f64, active: bool) {
        let inset = self.m.pad - ROW_INSET_PT * self.m.scale;
        self.row_in(
            Rect {
                x: inset,
                y,
                w: element_width - 2.0 * self.m.pad + 2.0 * ROW_INSET_PT * self.m.scale,
                h: height,
            },
            self.m.row_radius,
            if active {
                RowStyle::Active
            } else {
                RowStyle::Passive
            },
        );
    }

    /// The selected row in an explicit box and at an explicit corner — the **dense variant**
    /// the palette spec asks for.
    ///
    /// A palette row is radius 5 against an element's 7 and takes its left edge from the
    /// panel rather than from the element padding, so the box and the corner are
    /// parameters. Everything that carries meaning — the fill, the stroke, and the fact
    /// that a selection is a *band* and not a tinted label — stays here, once, which is
    /// what keeps "a selected row is pixel-identical across all four surfaces" true
    /// rather than aspirational.
    pub fn row_in(&mut self, rect: Rect, radius: f64, style: RowStyle) {
        let (fill, stroke_col, stroke_w) = match style {
            RowStyle::Active => (
                Role::Accent.at(self.theme, 0.12),
                Role::Accent.at(self.theme, 0.30),
                self.m.hairline,
            ),
            // §3's `accent @ .15` is what the mock *looks like*, not a blend factor —
            // see `design_alpha`.
            RowStyle::Band { .. } => (
                self.theme.selection_a(),
                self.theme.line2(),
                0.5 * self.m.device_scale,
            ),
            // The design token `hover` surface. Neutral where the band is
            // accent-tinted, so the row the pointer is on and the row `⏎` would run are
            // different in *kind* and not merely in strength.
            RowStyle::Hover => (self.theme.bg1(), 0, 0.0),
            RowStyle::Passive => (Role::Fg.at(self.theme, 0.06), 0, 0.0),
        };
        self.list.shapes.push(ShapeInstance {
            origin: [rect.x as f32, rect.y as f32],
            size: [rect.w as f32, rect.h as f32],
            radius: radius as f32,
            stroke_w: stroke_w as f32,
            fill,
            stroke_col,
            grad_to: 0,
            birth_ms: match style {
                RowStyle::Band { birth_ms, .. } => birth_ms,
                _ => 0,
            },
            anim: match style {
                RowStyle::Band { anim, .. } => anim,
                _ => 0,
            },
            square_corners: 0,
        });
    }

    /// §3.3. Toolbar strip — the same geometry as a row, at `fg @ 0.05`.
    pub fn bar(&mut self, y: f64, height: f64, element_width: f64) {
        let inset = self.m.pad - ROW_INSET_PT * self.m.scale;
        self.list.shapes.push(ShapeInstance {
            origin: [inset as f32, y as f32],
            size: [
                (element_width - 2.0 * self.m.pad + 2.0 * ROW_INSET_PT * self.m.scale) as f32,
                height as f32,
            ],
            radius: self.m.row_radius as f32,
            stroke_w: 0.0,
            fill: Role::Fg.at(self.theme, 0.05),
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
    }

    /// Element body text, at the **grid's** size — set 0 — but positioned by an
    /// explicit pen rather than a column, because an element's rows carry no cells.
    ///
    /// Returns the advance so a caller can lay out a run.
    pub fn body(&mut self, text: &str, pen: [f64; 2], color: u32) -> f64 {
        f64::from(push_run(
            self.atlas,
            0,
            text,
            [pen[0] as f32, pen[1] as f32],
            color,
            &mut self.list.glyphs,
        ))
    }

    /// Element body text in one of the family's cuts — bold, italic, or both.
    ///
    /// The cut changes the picture, not the pen, so a styled run occupies exactly the
    /// columns an unstyled one would.
    pub fn body_styled(&mut self, text: &str, pen: [f64; 2], color: u32, style: Style) -> f64 {
        f64::from(push_run_styled(
            self.atlas,
            0,
            text,
            [pen[0] as f32, pen[1] as f32],
            color,
            style,
            &mut self.list.glyphs,
        ))
    }

    /// The grid face's baseline, device px below a row's top.
    pub fn body_baseline(&self) -> f64 {
        let face = self.atlas.face_set(0).primary();
        face.baseline() * face.scale()
    }

    /// T, the only font size allowed inside the feed and input dock.
    pub fn buffer_size(&self) -> f64 {
        self.atlas.font().size()
    }

    pub fn buffer_line_height(&self) -> f64 {
        self.atlas.font().cell_height() * self.atlas.font().scale()
    }

    /// The character that just landed, carrying the Keypress variant's entrance.
    ///
    /// Its own run rather than a stamp over the line's, because a run's instances skip
    /// blanks — the nth glyph is not the nth character, and the one that has to animate
    /// is picked by character index. One line of chrome, three runs at most.
    pub fn text_typed(
        &mut self,
        text: &str,
        pen: [f64; 2],
        size: f64,
        weight: f64,
        color: u32,
        birth_ms: u32,
    ) -> f64 {
        let before = self.list.glyphs.len();
        let advance = self.text(text, pen, size, weight, color);
        for glyph in &mut self.list.glyphs[before..] {
            glyph.birth_ms = birth_ms;
            glyph.anim = crate::uitext::ui_anim::KEYPRESS;
        }
        advance
    }

    /// The keypress echo: a warm duplicate of a glyph that has just
    /// landed, expanding off it over 220 ms.
    ///
    /// Pushed *after* the glyph it copies and never in place of it — the design is explicit that
    /// the character arrives in the same frame as the key and never waits for an
    /// animation to reveal it.
    pub fn echo(
        &mut self,
        ch: char,
        pen: [f64; 2],
        size: f64,
        weight: f64,
        color: u32,
        birth_ms: u32,
    ) {
        let size = size * self.m.zoom;
        let set = self.faces.get_or_open(self.atlas, size, weight);
        let before = self.list.glyphs.len();
        let mut buffer = [0u8; 4];
        push_run(
            self.atlas,
            set,
            ch.encode_utf8(&mut buffer),
            [pen[0] as f32, pen[1] as f32],
            color,
            &mut self.list.glyphs,
        );
        for glyph in &mut self.list.glyphs[before..] {
            glyph.birth_ms = birth_ms;
            glyph.anim = crate::uitext::ui_anim::ECHO;
        }
    }

    /// The atlas size class a chrome run of this size and weight is drawn in.
    ///
    /// Exposed because an effect that has to *re-look-up* those same glyphs — the decay
    /// scattering the characters an edit removed — must ask the same face they were
    /// drawn from, or it scatters a different glyph at the same place.
    pub fn face_set(&mut self, size: f64, weight: f64) -> u8 {
        self.faces
            .get_or_open(self.atlas, size * self.m.zoom, weight)
    }

    /// Width of `text` in the body face, device px.
    pub fn body_width(&self, text: &str) -> f64 {
        run_width(self.atlas, 0, text)
    }

    /// Body text clipped to `budget`, dropping the end [`Truncate`] names and marking
    /// the cut with an ellipsis. Returns the width drawn.
    ///
    /// Exists once, because overprinting is the failure mode every element shares: the
    /// design language drops content rather than drawing through it (§6, `alt-screen`).
    /// The count of characters that fit is arithmetic, not a search — the face is
    /// monospaced.
    pub fn body_truncated(
        &mut self,
        text: &str,
        pen: [f64; 2],
        color: u32,
        budget: f64,
        end: Truncate,
    ) -> f64 {
        if budget <= 0.0 {
            return 0.0;
        }
        if self.body_width(text) <= budget {
            return self.body(text, pen, color);
        }
        const ELLIPSIS: &str = "\u{2026}";
        let mark = self.body_width(ELLIPSIS);
        let room = budget - mark;
        if room <= 0.0 {
            return 0.0;
        }
        let fits = (room / self.m.cell_w).floor().max(0.0) as usize;
        let total = text.chars().count();

        match end {
            Truncate::Head => {
                let skip = total.saturating_sub(fits);
                let byte = text
                    .char_indices()
                    .nth(skip)
                    .map_or(text.len(), |(offset, _)| offset);
                let mut drawn = self.body(ELLIPSIS, pen, color);
                drawn += self.body(&text[byte..], [pen[0] + drawn, pen[1]], color);
                drawn
            }
            Truncate::Tail => {
                let byte = text
                    .char_indices()
                    .nth(fits)
                    .map_or(text.len(), |(offset, _)| offset);
                let mut drawn = self.body(&text[..byte], pen, color);
                drawn += self.body(ELLIPSIS, [pen[0] + drawn, pen[1]], color);
                drawn
            }
        }
    }

    /// Body text with its matched cells recoloured, clipped to `budget`.
    ///
    /// §3.6: the highlight sits behind the glyph and never out-weighs it — **the
    /// recoloured glyph is the primary signal**. So every element that draws a match
    /// draws it this way, and there is one implementation of the split.
    ///
    /// `matched` is ascending, so it is walked with a cursor rather than searched per
    /// character; segments are sliced out of `text`, never collected. Returns the width
    /// drawn.
    pub fn body_matched(
        &mut self,
        text: &str,
        matched: &[u16],
        pen: [f64; 2],
        accent: u32,
        plain: u32,
        budget: f64,
    ) -> f64 {
        let cell = self.m.cell_w;
        let total = text.chars().count();
        // How many cells fit, leaving room for the ellipsis when it is needed.
        let room = (budget / cell).floor().max(0.0) as usize;
        let (limit, clipped) = if budget <= 0.0 || total <= room {
            (total, false)
        } else {
            (room.saturating_sub(1), true)
        };

        let mut cursor = 0usize;
        let mut cell_index = 0usize;
        let mut byte = 0usize;
        let mut chars = text.char_indices().peekable();

        while cell_index < limit && chars.peek().is_some() {
            let hot = matched.get(cursor) == Some(&(cell_index as u16));
            let mut end_cell = cell_index;
            let mut end_byte = byte;
            while end_cell < limit {
                let Some(&(offset, ch)) = chars.peek() else {
                    break;
                };
                let here = matched.get(cursor) == Some(&(end_cell as u16));
                if here != hot {
                    break;
                }
                if here {
                    cursor += 1;
                }
                chars.next();
                end_cell += 1;
                end_byte = offset + ch.len_utf8();
            }
            self.body(
                &text[byte..end_byte],
                [pen[0] + cell_index as f64 * cell, pen[1]],
                if hot { accent } else { plain },
            );
            cell_index = end_cell;
            byte = end_byte;
        }

        if clipped {
            self.body(
                "\u{2026}",
                [pen[0] + cell_index as f64 * cell, pen[1]],
                plain,
            );
            cell_index += 1;
        }
        cell_index as f64 * cell
    }

    /// §3.5. The one-line explainer at the bottom of a card. Returns the size it chose.
    ///
    /// Starts at 9.5 and shrinks in 0.5 pt steps to a floor of 6.5 until it fits
    /// `elementWidth - 2P`. **Captions must never clip.**
    ///
    /// The step is computed, not searched: the face is monospaced, so advance is linear
    /// in size and the fitting size follows from one measurement. A loop would open a
    /// `FontSet` — ~23 ms — per step it tried.
    pub fn caption(&mut self, text: &str, rect: Rect) -> f64 {
        const START_PT: f64 = 9.5;
        const FLOOR_PT: f64 = 6.5;
        const STEP_PT: f64 = 0.5;

        let scale = self.m.scale;
        let available = rect.w - 2.0 * self.m.pad;

        let set = self.faces.get_or_open(self.atlas, START_PT, WEIGHT_REGULAR);
        let full = run_width(self.atlas, set, text);

        let (size, set) = if full <= available || full <= 0.0 {
            (START_PT, set)
        } else {
            // Largest half-point step whose width fits, from the linear relation.
            let ideal = START_PT * available / full;
            let stepped = ((ideal / STEP_PT).floor() * STEP_PT).clamp(FLOOR_PT, START_PT);
            let set = self.faces.get_or_open(self.atlas, stepped, WEIGHT_REGULAR);
            (stepped, set)
        };

        // From the element's own bottom edge, not from the viewport's.
        let baseline = rect.bottom() - 16.0 * scale;
        push_run(
            self.atlas,
            set,
            text,
            [(rect.x + self.m.pad) as f32, baseline as f32],
            Role::Dim.at(self.theme, 0.5),
            &mut self.list.glyphs,
        );
        size
    }

    /// §3.6. Character-level match highlight, **shared by fuzzy find, completion and
    /// buffer search** — one implementation, three call sites.
    ///
    /// `cells` are matched cell indices in ascending order. Consecutive indices are
    /// coalesced into runs and drawn as one rounded rect each, spanning exactly
    /// `sum(advance)`: `nd` reads as one continuous match, not two chips, and separated
    /// matches keep identical optical spacing because the rect is exactly one cell wide
    /// with no ±1 fudge.
    ///
    /// One pass, no allocation.
    #[allow(clippy::too_many_arguments)]
    pub fn match_runs(
        &mut self,
        cells: &[u16],
        x0: f64,
        cell_w: f64,
        y: f64,
        h: f64,
        role: Role,
        mode: MatchMode,
        strong: bool,
    ) {
        let mut i = 0;
        while i < cells.len() {
            let start = cells[i];
            let mut end = start;
            while i + 1 < cells.len() && cells[i + 1] == end + 1 {
                i += 1;
                end = cells[i];
            }
            i += 1;
            let span = f64::from(end - start + 1);
            self.match_run(
                x0 + f64::from(start) * cell_w,
                y,
                span * cell_w,
                h,
                role,
                mode,
                strong,
            );
        }
    }

    /// One already-merged run. Prefer [`Self::match_runs`], which does the merging that
    /// §8 requires.
    #[allow(clippy::too_many_arguments)]
    pub fn match_run(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        role: Role,
        mode: MatchMode,
        strong: bool,
    ) {
        // A hairline of background above and below, so a run never touches the row edge.
        let inset = (h * 0.07).max(0.5);
        let radius = (h * 0.15).min(2.5);

        if !matches!(mode, MatchMode::Underline) {
            let base = if matches!(mode, MatchMode::Ink) {
                0.05
            } else if strong {
                0.095 * 2.3
            } else {
                0.095
            };
            self.list.shapes.push(ShapeInstance {
                origin: [x as f32, (y + inset) as f32],
                size: [w as f32, (h - 2.0 * inset) as f32],
                radius: radius as f32,
                stroke_w: 0.0,
                fill: role.at(self.theme, base as f32),
                stroke_col: 0,
                grad_to: 0,
                birth_ms: 0,
                anim: 0,
                square_corners: 0,
            });
        }

        if matches!(mode, MatchMode::Underline | MatchMode::Tick) {
            let t = (h * 0.075).max(1.0);
            let alpha = if strong { 0.62 } else { 0.34 };
            self.list.shapes.push(ShapeInstance {
                origin: [x as f32, (y + h - inset - t) as f32],
                size: [w as f32, t as f32],
                radius: (t / 2.0) as f32,
                stroke_w: 0.0,
                fill: role.at(self.theme, alpha),
                stroke_col: 0,
                grad_to: 0,
                birth_ms: 0,
                anim: 0,
                square_corners: 0,
            });
        }
    }
}
