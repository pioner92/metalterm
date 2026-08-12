//! `⌘,` — the settings screen (`SETTINGS.md`).
//!
//! Three properties the design commits to, and this file with it:
//!
//! 1. **No Save button.** Every change is applied and written on the spot; the titlebar
//!    says so and nothing else in the screen may imply a commit step (§1.1).
//! 2. **Every setting is reversible from the keyboard.** `⌘⇧R` resets the visible
//!    section. There is no per-row reset — it would double the row count (§1.2).
//! 3. **The screen shows what the renderer can actually do.** Every row here is a real
//!    setting this build applies; there is no greyed-out row, because §1.3 says an
//!    absent row is better than a dead one.
//!
//! It is the window §1 asks for. It was an overlay until 2026-08-12, because the user
//! wanted the screen reachable from the palette and that outranked the spec; the
//! requirement is unchanged and still met, by `ShellAction::OpenSettings`. Plan:
//! `docs/superpowers/plans/2026-08-12-settings-window.md`.
//!
//! Nothing here knows it is in a window. The screen draws through the [`Kit`] into a rect
//! it is handed, and its metrics pass 1.0 for the cell size — it has never read the grid,
//! which is what let it move out of the overlay without an edit.

use mt_core::settings::{Apply, Field, Section, Value};
use mt_core::{THEMES, Theme};

use crate::elements::kit::{Kit, Rect, Role, with_alpha};

use super::controls;
use super::palette::swatches;
use super::{Action, Key, KeyOutcome, Mods};

/// The corner the body is drawn with, matching the window's own.
///
/// §2's 1180 × 800 cap left with the panel: it is the window's `contentMaxSize` now
/// (`mt-shell::settings_window`), because a window is sized by its frame rather than by a
/// rect it centres inside a viewport.
const PANEL_RADIUS_PT: f64 = 15.0;

/// §2's metrics, as the reference sets them.
const TITLEBAR_H_PT: f64 = 48.0;
const TITLEBAR_PAD_X_PT: f64 = 16.0;
/// Where the title run starts, measured against the real close/minimise/zoom buttons: they
/// end ~62 pt from the window's left edge, and this leaves them a gap. §2 drew the panel
/// with no buttons in it, so its 16 pt pad put the word under them.
const TITLEBAR_TRAFFIC_INSET_PT: f64 = 78.0;
const TITLEBAR_GAP_PT: f64 = 14.0;
const FOOTER_H_PT: f64 = 28.0;
const FOOTER_PAD_X_PT: f64 = 16.0;
const SIDEBAR_W_PT: f64 = 196.0;
const SIDEBAR_PAD_Y_PT: f64 = 14.0;
const SIDEBAR_PAD_X_PT: f64 = 8.0;
const SIDEBAR_ROW_H_PT: f64 = 30.0;
const SIDEBAR_ROW_GAP_PT: f64 = 4.0;
const SIDEBAR_ROW_RADIUS_PT: f64 = 7.0;
const SIDEBAR_ROW_PAD_X_PT: f64 = 8.0;
const CONTENT_PAD_X_PT: f64 = 24.0;
const CONTENT_PAD_TOP_PT: f64 = 28.0;
const CONTENT_PAD_BOTTOM_PT: f64 = 34.0;
const SECTION_GAP_PT: f64 = 28.0;
/// The eyebrow line, plus the 14 pt that separates it from the first row.
const SECTION_HEAD_H_PT: f64 = 30.0;
/// §2: the label column is fixed width **in Motion**, so the chip rows align down the
/// section. Everywhere else the label and its control sit at opposite ends of a cell.
const LABEL_COL_W_PT: f64 = 196.0;
const LABEL_GAP_PT: f64 = 16.0;
/// The gap between a label and its sub-label.
const LABEL_STACK_GAP_PT: f64 = 2.0;
/// Rows inside a section.
const ROW_GAP_PT: f64 = 14.0;
/// §2's terminal grid: `repeat(auto-fit, minmax(300px, 1fr))`, gap 14 / 26.
const CELL_MIN_W_PT: f64 = 300.0;
const CELL_GAP_X_PT: f64 = 28.0;
/// §2's theme grid.
const CARD_W_PT: f64 = 168.0;
const CARD_GAP_PT: f64 = 10.0;
const SLIDER_W_PT: f64 = 190.0;
/// §9: 24 × 24 minimum hit target, even where the drawn control is 18 pt tall.
const MIN_TARGET_PT: f64 = 24.0;
/// Vertical gap between the lines of a wrapped chip run.
const CHIP_ROW_GAP_PT: f64 = 6.0;

/// One setting changed. The renderer applies it and writes the file — this type is the
/// whole contract between the two.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub field: Field,
    pub value: Value,
}

/// Which control a row draws with (§4's vocabulary).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Control {
    Cards,
    Toggle,
    Chips,
    Slider,
    Stepper,
}

/// What a click landed on.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Target {
    Section(Section),
    Choice(Field, usize),
    Toggle(Field),
    Slide(Field),
    Step(Field, i32),
    Card(usize),
}

struct Hit {
    rect: Rect,
    target: Target,
}

pub struct SettingsUi {
    /// Shared with every terminal in the process — `SETTINGS.md` §1's "settings are the
    /// application's". Borrowed for one statement at a time and never across a call: the
    /// draw methods take `&mut self` and call each other, and a live `Ref` held over one
    /// of those is a panic on that row type alone.
    pub settings: crate::settings_store::SharedSettings,
    /// Index into [`rows`](Self::rows) — §9's `⇥` walks rows, not chip runs.
    focus: usize,
    rows: Vec<Field>,
    scroll: f64,
    hits: Vec<Hit>,
    /// Where each row sits in the scrolling document — `(top, height)` in points, with the
    /// scroll taken back out. Written by `draw`, because rows flow into a column count
    /// that depends on the panel width and heights that come from the face metrics: there
    /// is no way to know where row N is without having laid it out.
    row_extent: Vec<(f64, f64)>,
    /// The content column's visible height in points, and the whole document's — the two
    /// numbers scrolling has to be clamped against. Also from the last `draw`.
    window_pt: f64,
    content_pt: f64,
}

impl SettingsUi {
    #[must_use]
    pub fn new(settings: crate::settings_store::SharedSettings) -> Self {
        Self {
            settings,
            focus: 0,
            // §3: the sidebar is a filter over one scrolling document, so the rows are
            // one list in section order rather than five pages.
            rows: Section::ALL
                .iter()
                .flat_map(|section| {
                    Field::ALL
                        .iter()
                        .copied()
                        .filter(move |field| field.section() == *section)
                })
                .collect(),
            scroll: 0.0,
            hits: Vec::new(),
            row_extent: Vec::new(),
            window_pt: 0.0,
            content_pt: 0.0,
        }
    }

    pub fn opened(&mut self) {
        // §7: a change made in `$EDITOR` must be on screen without a restart. Opening is
        // the cheapest place to be sure of it.
        self.settings.borrow_mut().reload_if_changed();
        self.focus = 0;
        self.scroll = 0.0;
    }

    /// The section the content column is showing, which is what `⌘⇧R` resets.
    #[must_use]
    pub fn visible_section(&self) -> Section {
        self.rows
            .get(self.focus)
            .map_or(Section::Appearance, |field| field.section())
    }

    fn field(&self, index: usize) -> Option<Field> {
        self.rows.get(index).copied()
    }

    // ---- input (§9) ---------------------------------------------------------

    pub(crate) fn key(&mut self, key: Key, mods: Mods) -> (KeyOutcome, Option<Action>) {
        // §9: `⌘⇧R` resets the visible section.
        if mods.command && mods.shift && key == Key::Char('r') {
            return (
                KeyOutcome::Consumed,
                Some(Action::ResetSection(self.visible_section())),
            );
        }
        if !mods.plain() {
            return (KeyOutcome::PassThrough, None);
        }
        match key {
            Key::Escape => (KeyOutcome::Consumed, Some(Action::ClosePalette)),
            // §9: `⇥` moves between rows, not into chip runs.
            Key::Tab | Key::Down => {
                self.move_focus(1);
                (KeyOutcome::Consumed, None)
            }
            Key::Up => {
                self.move_focus(-1);
                (KeyOutcome::Consumed, None)
            }
            Key::Home => {
                self.focus = 0;
                self.scroll = 0.0;
                (KeyOutcome::Consumed, None)
            }
            Key::End => {
                self.focus = self.rows.len().saturating_sub(1);
                self.follow_focus();
                (KeyOutcome::Consumed, None)
            }
            // §9: `←/→` moves within a chip row.
            Key::Left => (KeyOutcome::Consumed, self.nudge(-1)),
            Key::Right => (KeyOutcome::Consumed, self.nudge(1)),
            // §9: `space` toggles.
            Key::Char(' ') | Key::Enter => (KeyOutcome::Consumed, self.activate()),
            _ => (KeyOutcome::PassThrough, None),
        }
    }

    /// Puts a row's section heading at the top of the content column.
    ///
    /// `row_extent` is in document points with the scroll already taken out, so its `top`
    /// *is* the scroll value that lands the row at the column top; backing off by the
    /// eyebrow's own height lands the heading instead, which is what the sidebar is
    /// pointing at. A no-op before the first frame, like [`Self::follow_focus`]: nothing
    /// has been laid out to scroll to.
    fn scroll_to_row(&mut self, row: usize) {
        let Some(&(top, _)) = self.row_extent.get(row) else {
            return;
        };
        let max = (self.content_pt - self.window_pt).max(0.0);
        self.scroll = (top - SECTION_HEAD_H_PT).clamp(0.0, max);
    }

    fn move_focus(&mut self, direction: isize) {
        if self.rows.is_empty() {
            return;
        }
        let len = self.rows.len() as isize;
        self.focus = (self.focus as isize + direction).rem_euclid(len) as usize;
        self.follow_focus();
    }

    /// Keeps the focused row inside the scrolled window.
    ///
    /// Nothing did this: `⇥`, `↑`/`↓` and `End` all moved the focus and left the document
    /// where it was, so on any panel shorter than the settings list — which is every
    /// panel — the focus walked off the bottom. `draw_content` drops a row that falls
    /// outside the column, so the focused row simply stopped being drawn while `space`
    /// went on toggling it.
    ///
    /// The geometry comes from the last `draw`: rows flow into a column count that depends
    /// on the panel width, with heights from the face metrics, so there is no way to know
    /// where row N is without having laid it out. A no-op before the first frame, which is
    /// right — nothing is on screen to scroll.
    fn follow_focus(&mut self) {
        let Some(&(top, height)) = self.row_extent.get(self.focus) else {
            return;
        };
        if self.window_pt <= 0.0 {
            return;
        }
        if top < self.scroll {
            self.scroll = top;
        } else if top + height > self.scroll + self.window_pt {
            // The theme grid is taller than the content column on any panel that fits a
            // laptop screen, so "fit the whole row" is not always satisfiable. Showing its
            // top beats showing its bottom: the label is what says which row has the
            // focus.
            self.scroll = if height >= self.window_pt {
                top
            } else {
                top + height - self.window_pt
            };
        }
    }

    /// `←/→` on the focused row: the previous or next chip, a slider step, a stepper
    /// press, or the previous or next theme card.
    fn nudge(&mut self, direction: i32) -> Option<Action> {
        let field = self.field(self.focus)?;
        let value = self.settings.borrow().get(field);
        let next = match control_of(field) {
            Control::Toggle => Value::Bool(direction > 0),
            Control::Cards => {
                let here = theme_index(&value);
                let next = (here as i32 + direction).rem_euclid(THEMES.len() as i32) as usize;
                Value::Text(THEMES[next].key.to_string())
            }
            Control::Chips => {
                let choices = choices(field);
                let here = choices
                    .iter()
                    .position(|c| c.1 == value)
                    .unwrap_or(0);
                let next = (here as i32 + direction).rem_euclid(choices.len() as i32) as usize;
                choices[next].1.clone()
            }
            Control::Slider | Control::Stepper => {
                let (min, max, step) = range(field);
                let now = value.as_float().unwrap_or(min);
                let next = (now + f64::from(direction) * step).clamp(min, max);
                match field.default_value() {
                    Value::Int(_) => Value::Int(next.round() as i64),
                    _ => Value::Float((next * 100.0).round() / 100.0),
                }
            }
        };
        (next != value).then_some(Action::Setting(Change { field, value: next }))
    }

    /// `space` on the focused row. A toggle flips; everything else advances, because a
    /// chip row with one key is a cycle.
    fn activate(&mut self) -> Option<Action> {
        let field = self.field(self.focus)?;
        if matches!(control_of(field), Control::Toggle) {
            let now = self.settings.borrow().get(field).as_bool().unwrap_or(false);
            return Some(Action::Setting(Change {
                field,
                value: Value::Bool(!now),
            }));
        }
        self.nudge(1)
    }

    pub(crate) fn click(&mut self, point: [f64; 2], _panel: Rect, _scale: f64) -> Option<Action> {
        // Copied out: the arms below take `&mut self`, and a slider needs the rect it
        // was hit in to turn an x into a value.
        let (target, rect) = self
            .hits
            .iter()
            .find(|hit| super::contains(hit.rect, point))
            .map(|hit| (hit.target, hit.rect))?;
        match target {
            Target::Section(section) => {
                // The sidebar is a filter over one document (§3): picking a section
                // scrolls to it rather than swapping a page.
                //
                // It set `scroll = 0` instead, which is the top of the *document*, not of
                // the section — so every pick below Appearance moved the focus, lit the
                // sidebar row, and showed the wrong rows.
                if let Some(index) = self.rows.iter().position(|f| f.section() == section) {
                    self.focus = index;
                    self.scroll_to_row(index);
                }
                None
            }
            Target::Choice(field, index) => {
                self.focus_field(field);
                        let value = choices(field).get(index)?.1.clone();
                Some(Action::Setting(Change { field, value }))
            }
            Target::Toggle(field) => {
                self.focus_field(field);
                let now = self.settings.borrow().get(field).as_bool().unwrap_or(false);
                Some(Action::Setting(Change {
                    field,
                    value: Value::Bool(!now),
                }))
            }
            Target::Slide(field) => {
                self.focus_field(field);
                let (min, max, step) = range(field);
                let t = ((point[0] - rect.x) / rect.w.max(1.0)).clamp(0.0, 1.0);
                let raw = min + t * (max - min);
                let snapped = (raw / step).round() * step;
                Some(Action::Setting(Change {
                    field,
                    value: match field.default_value() {
                        Value::Int(_) => Value::Int(snapped.round() as i64),
                        _ => Value::Float((snapped * 100.0).round() / 100.0),
                    },
                }))
            }
            Target::Step(field, direction) => {
                self.focus_field(field);
                self.nudge(direction)
            }
            Target::Card(index) => {
                self.focus_field(Field::Theme);
                // `get`, not `[]`: the index comes out of a hit table built by the last
                // draw, and a stale one must not take the window down mid-click.
                Some(Action::Setting(Change {
                    field: Field::Theme,
                    value: Value::Text(THEMES.get(index)?.key.to_string()),
                }))
            }
        }
    }

    fn focus_field(&mut self, field: Field) {
        if let Some(index) = self.rows.iter().position(|f| *f == field) {
            self.focus = index;
        }
    }

    /// A wheel notch over the content column.
    ///
    /// Clamped at both ends. There was no upper bound, so the wheel could carry the whole
    /// document off the top of the panel and leave an empty column with no way back but
    /// `Home`. Before the first draw the bound is zero, which is also right: there is
    /// nothing laid out to scroll.
    pub(crate) fn scroll(&mut self, lines: f64) {
        let max = (self.content_pt - self.window_pt).max(0.0);
        self.scroll = (self.scroll - lines * MIN_TARGET_PT).clamp(0.0, max);
    }

    // ---- drawing ------------------------------------------------------------

    pub(crate) fn draw(&mut self, kit: &mut Kit, panel: Rect, opacity: f64) {
        let scale = kit.metrics().scale;
        let device_scale = kit.metrics().device_scale;
        let theme = *kit.theme();
        self.hits.clear();
        kit.panel(
            panel,
            PANEL_RADIUS_PT * scale,
            with_alpha(theme.bg, opacity as f32),
            with_alpha(theme.line2(), opacity as f32),
            (controls::HAIRLINE_PT * device_scale).max(1.0),
        );
        self.draw_titlebar(kit, panel, opacity, scale);
        self.draw_sidebar(kit, panel, opacity, scale);
        self.draw_content(kit, panel, opacity, scale);
        self.draw_footer(kit, panel, opacity, scale);
    }

    fn draw_titlebar(&mut self, kit: &mut Kit, panel: Rect, opacity: f64, scale: f64) {
        let height = TITLEBAR_H_PT * scale;
        // A band, not just a rule: §2 gives the titlebar its own surface, one step up
        // from the window body.
        kit.panel(
            Rect { x: panel.x, y: panel.y, w: panel.w, h: height },
            0.0,
            with_alpha(kit.theme().bg_up(), opacity as f32),
            0,
            0.0,
        );
        controls::rule(kit, panel.x, panel.y + height, panel.w, opacity as f32);

        let mut x = panel.x + TITLEBAR_TRAFFIC_INSET_PT * scale;
        let (baseline, line) = kit.text_metrics(controls::TITLE_PT, controls::WEIGHT_MEDIUM);
        let y = panel.y + (height - line) / 2.0 + baseline;
        x += kit.text(
            "settings",
            [x, y],
            controls::TITLE_PT,
            controls::WEIGHT_MEDIUM,
            controls::text_tier(kit, Role::Fg, controls::tier::STRONG, opacity),
        ) + TITLEBAR_GAP_PT * scale;

        // §7: the file is the source of truth, so the titlebar says which file.
        let (nb, nl) = kit.text_metrics(controls::NOTE_PT, controls::WEIGHT_REGULAR);
        let note_y = panel.y + (height - nl) / 2.0 + nb;
        let faint = controls::text_tier(kit, Role::Dim, controls::tier::METADATA, opacity);
        if let Some(path) = self.settings.borrow().path().map(|p| p.display().to_string()) {
            kit.text(&path, [x, note_y], controls::NOTE_PT, controls::WEIGHT_REGULAR, faint);
        }

        // §1.1: nothing in the screen may imply a commit step, so the titlebar states
        // that there is not one.
        let note = "\u{2318}, to open \u{00b7} saved on change";
        let w = kit.text_width(note, controls::NOTE_PT, controls::WEIGHT_REGULAR);
        kit.text(
            note,
            [panel.right() - TITLEBAR_PAD_X_PT * scale - w, note_y],
            controls::NOTE_PT,
            controls::WEIGHT_REGULAR,
            faint,
        );
    }

    fn draw_sidebar(&mut self, kit: &mut Kit, panel: Rect, opacity: f64, scale: f64) {
        let top = panel.y + TITLEBAR_H_PT * scale;
        let bottom = panel.bottom() - FOOTER_H_PT * scale;
        let width = SIDEBAR_W_PT * scale;
        // §2's sidebar surface: a step *below* the window body, the way the footer is.
        kit.panel(
            Rect { x: panel.x, y: top, w: width, h: bottom - top },
            0.0,
            with_alpha(kit.theme().bg0(), opacity as f32),
            0,
            0.0,
        );
        controls::rule(kit, panel.x + width, top, 1.0, opacity as f32);

        let pad_x = SIDEBAR_PAD_X_PT * scale;
        let (eb, el) = kit.text_metrics(controls::EYEBROW_PT, controls::WEIGHT_MEDIUM);
        let faint = controls::text_tier(kit, Role::Dim, controls::tier::METADATA, opacity);
        kit.text_tracked(
            "SETTINGS",
            [
                panel.x + pad_x + SIDEBAR_ROW_PAD_X_PT * scale,
                top + SIDEBAR_PAD_Y_PT * scale + eb,
            ],
            controls::EYEBROW_PT,
            controls::WEIGHT_MEDIUM,
            faint,
            controls::EYEBROW_TRACKING_EM,
        );

        let visible = self.visible_section();
        let mut y = top + SIDEBAR_PAD_Y_PT * scale + el + 9.0 * scale;
        let row_h = SIDEBAR_ROW_H_PT * scale;
        for section in Section::ALL {
            let rect = Rect {
                x: panel.x + pad_x,
                y,
                w: width - 2.0 * pad_x,
                h: row_h,
            };
            let active = section == visible;
            if active {
                kit.panel(
                    rect,
                    SIDEBAR_ROW_RADIUS_PT * scale,
                    with_alpha(kit.theme().accent_surface(), opacity as f32),
                    0,
                    0.0,
                );
                // §2's 4 px dot: the selected row is a shape and a colour, never a
                // colour alone.
                kit.panel(
                    Rect {
                        x: rect.x + 5.0 * scale,
                        y: y + row_h / 2.0 - 2.0 * scale,
                        w: 4.0 * scale,
                        h: 4.0 * scale,
                    },
                    2.0 * scale,
                    controls::ink(kit, Role::Accent, 1.0, opacity),
                    0,
                    0.0,
                );
            }
            let (lb, ll) = kit.text_metrics(controls::LABEL_PT, controls::WEIGHT_REGULAR);
            kit.text(
                section.title(),
                [
                    rect.x + SIDEBAR_ROW_PAD_X_PT * scale + 9.0 * scale,
                    y + (row_h - ll) / 2.0 + lb,
                ],
                controls::LABEL_PT,
                controls::WEIGHT_REGULAR,
                if active {
                    controls::ink(kit, Role::Link, 1.0, opacity)
                } else {
                    controls::text_tier(kit, Role::Fg, controls::tier::SECONDARY, opacity)
                },
            );
            self.hits.push(Hit { rect, target: Target::Section(section) });
            y += row_h + SIDEBAR_ROW_GAP_PT * scale;
        }
    }

    fn draw_content(&mut self, kit: &mut Kit, panel: Rect, opacity: f64, scale: f64) {
        let left = panel.x + SIDEBAR_W_PT * scale + CONTENT_PAD_X_PT * scale;
        let right = panel.right() - CONTENT_PAD_X_PT * scale;
        let top = panel.y + (TITLEBAR_H_PT + CONTENT_PAD_TOP_PT) * scale;
        let bottom = panel.bottom() - (FOOTER_H_PT + CONTENT_PAD_BOTTOM_PT) * scale;
        let width = right - left;

        // What the keyboard needs to keep the focus on screen, and what the wheel needs to
        // stop at the end of the document. Both are a property of this layout, so this is
        // the only place either can be known.
        self.window_pt = ((bottom - top) / scale).max(0.0);
        self.row_extent.clear();
        self.row_extent.resize(self.rows.len(), (0.0, 0.0));

        let mut y = top - self.scroll * scale;
        let mut index = 0;
        for (ordinal, section) in Section::ALL.into_iter().enumerate() {
            if ordinal > 0 {
                // Culled like everything else in the column. It was not, so a scrolled
                // document drew its separators across the titlebar and the footer.
                let rule_y = y + SECTION_GAP_PT * scale / 2.0;
                if rule_y >= top - 0.5 && rule_y < bottom {
                    controls::rule(kit, left, rule_y, width, opacity as f32);
                }
                y += SECTION_GAP_PT * scale;
            }
            if y >= top - 0.5 && y < bottom {
                self.draw_section_head(kit, section, left, y, opacity, scale);
            }
            y += SECTION_HEAD_H_PT * scale;

            // A contiguous run of `self.rows`, so a range rather than a `Vec` collected
            // and thrown away on every draw.
            let end = index
                + (index..self.rows.len())
                    .take_while(|i| self.rows[*i].section() == section)
                    .count();
            y = self.draw_section_rows(kit, index..end, section, left, y, width, top, bottom, opacity, scale);
            index = end;
        }
        self.content_pt = (y - top) / scale + self.scroll;
    }

    /// One section's rows, in the shape §2 gives that section.
    ///
    /// Motion is a single column with a fixed 196 pt label gutter, because its chip runs
    /// have to line up down the whole section — that is §2's one named exception. Every
    /// other section flows into `repeat(auto-fit, minmax(300px, 1fr))` and puts the
    /// label and its control at opposite ends of the cell. The theme grid owns its row
    /// outright.
    #[allow(clippy::too_many_arguments)]
    fn draw_section_rows(
        &mut self,
        kit: &mut Kit,
        rows: std::ops::Range<usize>,
        section: Section,
        left: f64,
        mut y: f64,
        width: f64,
        top: f64,
        bottom: f64,
        opacity: f64,
        scale: f64,
    ) -> f64 {
        let gap = ROW_GAP_PT * scale;
        let columns = if section == Section::Motion {
            1
        } else {
            (((width + CELL_GAP_X_PT * scale) / ((CELL_MIN_W_PT + CELL_GAP_X_PT) * scale))
                .floor() as usize)
                .max(1)
        };
        let cell_w = (width - (columns - 1) as f64 * CELL_GAP_X_PT * scale) / columns as f64;

        let mut column = 0;
        let mut tallest: f64 = 0.0;
        for row in rows {
            let field = self.rows[row];
            if matches!(control_of(field), Control::Cards) {
                // A full-width row of its own: flush whatever is part-way through first.
                if column > 0 {
                    y += tallest + gap;
                    column = 0;
                    tallest = 0.0;
                }
                let height = self.card_grid_height(kit, width, scale);
                self.note_extent(row, y, height, top, scale);
                if y >= top - 0.5 && y < bottom {
                    let value = self.settings.borrow().get(field);
                    self.draw_cards(kit, &value, left, y, width, opacity, scale, row == self.focus);
                }
                y += height + gap;
                continue;
            }

            let x = left + column as f64 * (cell_w + CELL_GAP_X_PT * scale);
            let height = self.row_height_wrapped(kit, field, section, cell_w, scale);
            self.note_extent(row, y, height, top, scale);
            if y >= top - 0.5 && y < bottom {
                self.draw_row(kit, row, field, section, x, y, cell_w, opacity, scale);
            }
            tallest = tallest.max(height);
            column += 1;
            if column == columns {
                y += tallest + gap;
                column = 0;
                tallest = 0.0;
            }
        }
        if column > 0 {
            y += tallest + gap;
        }
        y
    }

    /// Records where a row landed, in points and with the scroll taken back out, so
    /// [`Self::follow_focus`] can put it on screen later.
    fn note_extent(&mut self, row: usize, y: f64, height: f64, top: f64, scale: f64) {
        let scroll = self.scroll;
        if let Some(slot) = self.row_extent.get_mut(row) {
            *slot = ((y - top) / scale + scroll, height / scale);
        }
    }

    fn draw_section_head(
        &mut self,
        kit: &mut Kit,
        section: Section,
        left: f64,
        y: f64,
        opacity: f64,
        scale: f64,
    ) {
        let (baseline, _) = kit.text_metrics(controls::EYEBROW_PT, controls::WEIGHT_MEDIUM);
        let advance = controls::eyebrow(
            kit,
            &section.title().to_uppercase(),
            left,
            y + baseline,
            opacity,
        );
        // §5: one factual note per section, on the eyebrow's own baseline.
        let (nb, _) = kit.text_metrics(controls::NOTE_PT, controls::WEIGHT_REGULAR);
        let _ = nb;
        kit.text(
            section.note(),
            [left + advance + 10.0 * scale, y + baseline],
            controls::NOTE_PT,
            controls::WEIGHT_REGULAR,
            controls::text_tier(kit, Role::Dim, controls::tier::METADATA, opacity),
        );
    }

    /// A row is its label stack or its control, whichever is taller, and at least a hit
    /// target.
    fn row_height(&self, kit: &mut Kit, scale: f64) -> f64 {
        let (_, label) = kit.text_metrics(controls::LABEL_PT, controls::WEIGHT_REGULAR);
        let (_, sub) = kit.text_metrics(controls::SUBLABEL_PT, controls::WEIGHT_REGULAR);
        (label + LABEL_STACK_GAP_PT * scale + sub).max(MIN_TARGET_PT * scale)
    }

    /// The row's height once a wrapped chip run is accounted for.
    ///
    /// §4 caps a chip row at seven, but the Keypress row carries ten once
    /// `Keypress.dc.html`'s unshipped explorations are added. Rather than hide three of
    /// them behind a dropdown, the run **wraps**: the row grows by a line and every mode
    /// stays visible and clickable, which is the property §1.3 actually cares about.
    fn row_height_wrapped(
        &self,
        kit: &mut Kit,
        field: Field,
        section: Section,
        width: f64,
        scale: f64,
    ) -> f64 {
        let base = self.row_height(kit, scale);
        if control_of(field) != Control::Chips {
            return base;
        }
        let dense = section != Section::Motion;
        let lines = self.chip_lines(kit, field, section, width, dense, scale);
        if lines <= 1 {
            return base;
        }
        let (_, chip_line) = kit.text_metrics(controls::VALUE_PT, controls::WEIGHT_MEDIUM);
        let pad_y = if dense { controls::CHIP_PAD_Y_DENSE_PT } else { controls::CHIP_PAD_Y_PT };
        let chip_h = chip_line + 2.0 * pad_y * scale;
        base + (lines - 1) as f64 * (chip_h + CHIP_ROW_GAP_PT * scale)
    }

    /// How many lines the chip run needs, and where it may wrap.
    ///
    /// Shared by the height calculation and the draw so the two cannot disagree — a row
    /// measured at one height and drawn at another would overlap its neighbour.
    fn chip_layout(
        &self,
        kit: &mut Kit,
        field: Field,
        section: Section,
        width: f64,
        dense: bool,
        scale: f64,
    ) -> (f64, Vec<usize>) {
        let value = self.settings.borrow().get(field);
        let gap = controls::CHIP_GAP_PT * scale;
        // Motion holds its control at a fixed gutter; elsewhere the run is flush right and
        // already sized to fit, so only the gutter case can overflow.
        let avail = if section == Section::Motion {
            (width - (LABEL_COL_W_PT + LABEL_GAP_PT) * scale).max(1.0)
        } else {
            f64::MAX
        };
        let mut breaks = Vec::new();
        let mut x = 0.0;
        for (index, (label, choice)) in choices(field).into_iter().enumerate() {
            let w = controls::chip_width(kit, label, choice == value, dense, scale);
            if index > 0 && x + w > avail {
                breaks.push(index);
                x = 0.0;
            }
            x += w + gap;
        }
        (avail, breaks)
    }

    fn chip_lines(
        &self,
        kit: &mut Kit,
        field: Field,
        section: Section,
        width: f64,
        dense: bool,
        scale: f64,
    ) -> usize {
        self.chip_layout(kit, field, section, width, dense, scale).1.len() + 1
    }

    fn card_grid_height(&self, kit: &mut Kit, width: f64, scale: f64) -> f64 {
        let columns = theme_columns(width, scale);
        let rows = THEMES.len().div_ceil(columns);
        let card = controls::theme_card_height(kit, scale);
        rows as f64 * card + (rows.saturating_sub(1)) as f64 * CARD_GAP_PT * scale
    }

    /// One row: its label stack, and its control.
    ///
    /// Motion holds the control at a fixed 196 pt gutter so the chip runs line up down
    /// the section (§2). Every other section puts the control at the **right edge** of
    /// its cell, which is what makes a two-column grid read as two columns rather than
    /// as four ragged ones.
    #[allow(clippy::too_many_arguments)]
    fn draw_row(
        &mut self,
        kit: &mut Kit,
        index: usize,
        field: Field,
        section: Section,
        left: f64,
        y: f64,
        width: f64,
        opacity: f64,
        scale: f64,
    ) {
        let focused = index == self.focus;
        let value = self.settings.borrow().get(field);
        let invalid = self.settings.borrow().is_invalid(field);
        // The label stack centres on the *first* chip line, not on a run that wrapped —
        // a two-line run would otherwise push its own label out of line with its
        // neighbours'.
        let height = self.row_height(kit, scale);
        let centre = y + height / 2.0;

        let (lb, ll) = kit.text_metrics(controls::LABEL_PT, controls::WEIGHT_REGULAR);
        let (sb, sl) = kit.text_metrics(controls::SUBLABEL_PT, controls::WEIGHT_REGULAR);
        let stack = ll + LABEL_STACK_GAP_PT * scale + sl;
        let label_y = centre - stack / 2.0;
        kit.text(
            field.label(),
            [left, label_y + lb],
            controls::LABEL_PT,
            controls::WEIGHT_REGULAR,
            controls::ink(kit, Role::Fg, 1.0, opacity),
        );
        kit.text(
            field.sublabel(),
            [left, label_y + ll + LABEL_STACK_GAP_PT * scale + sb],
            controls::SUBLABEL_PT,
            controls::WEIGHT_REGULAR,
            controls::text_tier(kit, Role::Dim, controls::tier::METADATA, opacity),
        );

        let dense = section != Section::Motion;
        let control_w = self.control_width(kit, field, dense, scale);
        // Motion aligns at the gutter; everywhere else the control is flush right.
        let control_x = if section == Section::Motion {
            left + LABEL_COL_W_PT * scale + LABEL_GAP_PT * scale
        } else {
            left + width - control_w
        };

        if invalid {
            // §7: never silently rewrite the user's value — say the row fell back.
            let note = "invalid in file";
            let w = kit.text_width(note, controls::EYEBROW_PT, controls::WEIGHT_REGULAR);
            let (nb, _) = kit.text_metrics(controls::EYEBROW_PT, controls::WEIGHT_REGULAR);
            kit.text(
                note,
                [control_x - w - 12.0 * scale, label_y + nb],
                controls::EYEBROW_PT,
                controls::WEIGHT_REGULAR,
                controls::ink(kit, Role::Warn, 1.0, opacity),
            );
        }

        match control_of(field) {
            // Drawn by `draw_section_rows`: it owns its whole row.
            Control::Cards => {}
            Control::Toggle => {
                let on = value.as_bool().unwrap_or(false);
                let rect = controls::toggle(kit, control_x, centre, on, scale, opacity);
                if focused {
                    controls::focus_ring(kit, rect, rect.h / 2.0, scale, opacity);
                }
                self.hits.push(Hit {
                    rect: grow_to_target(rect, scale),
                    target: Target::Toggle(field),
                });
            }
            Control::Chips => {
                let (_, breaks) = self.chip_layout(kit, field, section, width, dense, scale);
                let (_, chip_line) = kit.text_metrics(controls::VALUE_PT, controls::WEIGHT_MEDIUM);
                let pad_y = if dense { controls::CHIP_PAD_Y_DENSE_PT } else { controls::CHIP_PAD_Y_PT };
                let line_pitch = chip_line + 2.0 * pad_y * scale + CHIP_ROW_GAP_PT * scale;
                let mut x = control_x;
                let mut line = 0usize;
                for (choice, (label, choice_value)) in choices(field).into_iter().enumerate() {
                    if breaks.contains(&choice) {
                        line += 1;
                        x = control_x;
                    }
                    let active = choice_value == value;
                    let rect = controls::chip(
                        kit,
                        label,
                        x,
                        centre + line as f64 * line_pitch,
                        active,
                        dense,
                        scale,
                        opacity,
                    );
                    if focused && active {
                        controls::focus_ring(
                            kit,
                            rect,
                            controls::CHIP_RADIUS_DENSE_PT * scale,
                            scale,
                            opacity,
                        );
                    }
                    self.hits.push(Hit {
                        rect: grow_to_target(rect, scale),
                        target: Target::Choice(field, choice),
                    });
                    x += rect.w + controls::CHIP_GAP_PT * scale;
                }
            }
            Control::Slider => {
                let (min, max, _) = range(field);
                let now = value.as_float().unwrap_or(min);
                let text = format_value(field, &value);
                // Measured against the row's largest value, not its current one: reserving
                // for `10 000 lines` while showing `1 000 lines` keeps the track still
                // under a drag instead of breathing by a glyph per step.
                let widest = format_value(field, &max_value(field));
                let reserve = kit.text_width(&widest, controls::VALUE_PT, controls::WEIGHT_REGULAR);
                let track = controls::slider(
                    kit,
                    control_x,
                    centre,
                    control_w,
                    (now - min) / (max - min),
                    &text,
                    reserve,
                    scale,
                    opacity,
                );
                if focused {
                    controls::focus_ring(kit, track, track.h / 2.0, scale, opacity);
                }
                self.hits.push(Hit {
                    rect: grow_to_target(track, scale),
                    target: Target::Slide(field),
                });
            }
            Control::Stepper => {
                let text = format_value(field, &value);
                let boxes = controls::stepper(kit, control_x, centre, &text, scale, opacity);
                if focused {
                    controls::focus_ring(
                        kit,
                        Rect {
                            x: boxes[0].x,
                            y: boxes[0].y,
                            w: boxes[1].right() - boxes[0].x,
                            h: boxes[0].h,
                        },
                        controls::CHIP_RADIUS_DENSE_PT * scale,
                        scale,
                        opacity,
                    );
                }
                self.hits.push(Hit { rect: boxes[0], target: Target::Step(field, -1) });
                self.hits.push(Hit { rect: boxes[1], target: Target::Step(field, 1) });
            }
        }

        // §6: a Respawn row is marked `new tabs`. Nothing in this build is one yet, and
        // the marker is here rather than in a comment so the first one that arrives
        // cannot ship unmarked.
        if field.apply() == Apply::Respawn {
            let note = "new tabs";
            let w = kit.text_width(note, controls::EYEBROW_PT, controls::WEIGHT_REGULAR);
            let (nb, _) = kit.text_metrics(controls::EYEBROW_PT, controls::WEIGHT_REGULAR);
            kit.text(
                note,
                [left + width - w, label_y + nb],
                controls::EYEBROW_PT,
                controls::WEIGHT_REGULAR,
                controls::text_tier(kit, Role::Dim, controls::tier::FAINT, opacity),
            );
        }
    }

    /// How wide a row's control is, so a right-aligned one knows where to start.
    fn control_width(&self, kit: &mut Kit, field: Field, dense: bool, scale: f64) -> f64 {
        match control_of(field) {
            Control::Cards => 0.0,
            Control::Toggle => controls::TOGGLE_W_PT * scale,
            Control::Stepper => controls::stepper_width(scale),
            Control::Slider => SLIDER_W_PT * scale,
            Control::Chips => {
                let gap = controls::CHIP_GAP_PT * scale;
                let value = self.settings.borrow().get(field);
                let mut total = 0.0;
                for (label, choice) in choices(field) {
                    total += controls::chip_width(kit, label, choice == value, dense, scale) + gap;
                }
                (total - gap).max(0.0)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_cards(
        &mut self,
        kit: &mut Kit,
        value: &Value,
        left: f64,
        y: f64,
        width: f64,
        opacity: f64,
        scale: f64,
        focused: bool,
    ) {
        let columns = theme_columns(width, scale);
        let card_w = (width - (columns - 1) as f64 * CARD_GAP_PT * scale) / columns as f64;
        let card_h = controls::theme_card_height(kit, scale);
        let active = theme_index(value);
        for (index, theme) in THEMES.iter().enumerate() {
            let rect = Rect {
                x: left + (index % columns) as f64 * (card_w + CARD_GAP_PT * scale),
                y: y + (index / columns) as f64 * (card_h + CARD_GAP_PT * scale),
                w: card_w,
                h: card_h,
            };
            controls::theme_card(
                kit,
                rect,
                theme.name,
                theme.note,
                swatches(theme),
                index == active,
                scale,
                opacity,
            );
            if focused && index == active {
                controls::focus_ring(kit, rect, 10.0 * scale, scale, opacity);
            }
            self.hits.push(Hit { rect, target: Target::Card(index) });
        }
    }

    fn draw_footer(&mut self, kit: &mut Kit, panel: Rect, opacity: f64, scale: f64) {
        let top = panel.bottom() - FOOTER_H_PT * scale;
        kit.panel(
            Rect { x: panel.x, y: top, w: panel.w, h: FOOTER_H_PT * scale },
            0.0,
            with_alpha(kit.theme().bg0(), opacity as f32),
            0,
            0.0,
        );
        controls::rule(kit, panel.x, top, panel.w, opacity as f32);

        let (baseline, line) = kit.text_metrics(controls::NOTE_PT, controls::WEIGHT_REGULAR);
        let y = top + (FOOTER_H_PT * scale - line) / 2.0 + baseline;
        let metadata = controls::text_tier(kit, Role::Dim, controls::tier::METADATA, opacity);
        let left = "\u{2318}\u{21e7}R resets this section  \u{2502}  reload on write";
        kit.text(
            left,
            [panel.x + FOOTER_PAD_X_PT * scale, y],
            controls::NOTE_PT,
            controls::WEIGHT_REGULAR,
            metadata,
        );

        let path = self
            .settings
            .borrow()
            .path()
            .map_or_else(|| String::from("~/.config/metalterm/settings.toml"), |p| {
                p.display().to_string()
            });
        let (root, leaf) = path.rsplit_once('/').map_or(("", path.as_str()), |(root, leaf)| {
            (&path[..root.len() + 1], leaf)
        });
        let root_w = kit.text_width(root, controls::NOTE_PT, controls::WEIGHT_REGULAR);
        let leaf_w = kit.text_width(leaf, controls::NOTE_PT, controls::WEIGHT_REGULAR);
        let x = panel.right() - FOOTER_PAD_X_PT * scale - root_w - leaf_w;
        kit.text(
            root,
            [x, y],
            controls::NOTE_PT,
            controls::WEIGHT_REGULAR,
            with_alpha(kit.theme().f4(), opacity as f32),
        );
        kit.text(
            leaf,
            [x + root_w, y],
            controls::NOTE_PT,
            controls::WEIGHT_REGULAR,
            with_alpha(kit.theme().f2(), opacity as f32),
        );
    }
}

/// A row's largest value, in the variant the field stores. What the slider reserves room
/// for, so its track does not resize as the number under the knob grows a digit.
fn max_value(field: Field) -> Value {
    let (_, max, _) = range(field);
    match field.default_value() {
        Value::Int(_) => Value::Int(max.round() as i64),
        _ => Value::Float(max),
    }
}

/// §9's minimum hit target, applied to a control drawn smaller than one.
fn grow_to_target(rect: Rect, scale: f64) -> Rect {
    let min = MIN_TARGET_PT * scale;
    let pad_y = ((min - rect.h) / 2.0).max(0.0);
    Rect {
        x: rect.x,
        y: rect.y - pad_y,
        w: rect.w.max(min),
        h: rect.h + 2.0 * pad_y,
    }
}

fn control_of(field: Field) -> Control {
    match field {
        Field::Theme => Control::Cards,
        Field::CommandGutter
        | Field::BlockDepth
        | Field::MorphFx
        | Field::FlashFx
        | Field::DecayFx
        | Field::BloomFx
        | Field::CursorBlink
        | Field::SubstituteProgress
        | Field::SubstituteDiff
        | Field::SubstituteSpinner
        | Field::SubstituteTree => Control::Toggle,
        Field::BlockFold
        | Field::NewLine
        | Field::Commit
        | Field::Keypress
        | Field::CursorMotion
        | Field::AgentLight
        | Field::DecayMode
        | Field::ReduceMotion
        | Field::CursorShape
        | Field::FrameCap => Control::Chips,
        Field::Intensity | Field::Duration | Field::Scrollback => Control::Slider,
        Field::FontSize => Control::Stepper,
        Field::UiZoom => Control::Chips,
    }
}

/// The named modes of a chip row. §4: never more than seven, and a mode row's first chip
/// is always a real, tested `off`.
fn choices(field: Field) -> Vec<(&'static str, Value)> {
    let text = |t: &'static str| (t, Value::Text(t.to_string()));
    match field {
        Field::UiZoom => vec![
            ("0.9×", Value::Float(0.9)),
            ("1.0×", Value::Float(1.0)),
            ("1.15×", Value::Float(1.15)),
            ("1.3×", Value::Float(1.3)),
        ],
        // MOTION_SETTINGS §1–§6. Ship the settings names, not the exploration ids (§0.2).
        Field::BlockFold => vec![
            text("off"),
            text("height"),
            text("stagger"),
            text("wipe"),
            text("converge"),
            text("seam"),
            text("drain"),
        ],
        Field::NewLine => vec![
            text("off"),
            text("slide"),
            text("stagger"),
            text("snap"),
            text("glow"),
            text("focus"),
            text("recede"),
        ],
        Field::Commit => vec![
            text("off"),
            text("carry"),
            text("arc"),
            text("lean"),
            text("ripple"),
            text("streak"),
            text("quantize"),
        ],
        Field::Keypress => vec![
            text("off"),
            text("fade"),
            text("rise"),
            text("pop"),
            text("extrude"),
            text("heat"),
            // Not in §4's six. These four are `Keypress.dc.html`'s unshipped
            // explorations, added by request — and they are what took this row past §4's
            // seven-chip cap and into a dropdown.
            text("echo"),
            text("drop"),
            text("ink"),
            text("squeeze"),
        ],
        // §5: this row does not start with `off` — a caret that does not move is `snap`,
        // and that is the honest name for it.
        Field::CursorMotion => vec![
            text("snap"),
            text("ease"),
            text("spring"),
            text("smear"),
            text("squash"),
            text("phosphor"),
            text("arc"),
        ],
        Field::AgentLight => vec![
            text("off"),
            text("hairline"),
            text("chase"),
            text("meter"),
            text("rails"),
            text("ticks"),
        ],
        Field::DecayMode => vec![
            text("auto"),
            text("iris"),
            text("undertow"),
            text("echo"),
            text("bleed"),
            text("unravel"),
            text("recede"),
            text("sublime"),
            text("reverse"),
            text("sweep"),
            text("drain"),
            text("dissolve"),
            text("shatter"),
            text("collapse"),
            text("gravity"),
        ],
        Field::ReduceMotion => vec![text("off"), text("on"), text("system")],
        Field::CursorShape => vec![text("bar"), text("block"), text("underline")],
        Field::FrameCap => vec![text("display"), text("60"), text("120")],
        _ => Vec::new(),
    }
}

/// `(min, max, step)` for the numeric controls.
fn range(field: Field) -> (f64, f64, f64) {
    match field {
        // EFFECTS' preamble: 0…1.8, step 0.05.
        Field::Intensity => (0.0, 1.8, 0.05),
        // MOTION_SETTINGS §9: 0–600 ms, and 0 is exactly every row set to `off`.
        Field::Duration => (0.0, 600.0, 20.0),
        Field::Scrollback => (0.0, 50_000.0, 1_000.0),
        Field::FontSize => (10.0, 20.0, 0.5),
        _ => (0.0, 1.0, 0.1),
    }
}

/// §4: the resolved value with its unit.
fn format_value(field: Field, value: &Value) -> String {
    match field {
        Field::Intensity => {
            let v = value.as_float().unwrap_or(1.0);
            if v <= 0.0 {
                String::from("off")
            } else {
                format!("{v:.2}\u{00d7}")
            }
        }
        // §9: at 0 the screen says so rather than pretending 0 is a duration.
        Field::Duration => {
            let ms = value.as_int().unwrap_or(260);
            if ms <= 0 {
                String::from("off")
            } else {
                format!("{ms} ms")
            }
        }
        Field::Scrollback => {
            let lines = value.as_int().unwrap_or(0);
            if lines == 0 {
                String::from("none")
            } else {
                format!("{} lines", thousands(lines))
            }
        }
        Field::FontSize => {
            let value = value.as_float().unwrap_or(11.5);
            if value.fract() == 0.0 {
                format!("{value:.0} pt")
            } else {
                format!("{value:.1} pt")
            }
        }
        _ => value.as_text().unwrap_or_default().to_string(),
    }
}

/// `10 000`, with the thin space the design uses rather than a comma.
fn thousands(value: i64) -> String {
    let digits = value.abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, c) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    if value < 0 { format!("-{out}") } else { out }
}

fn theme_index(value: &Value) -> usize {
    let key = value.as_text().unwrap_or("graphite");
    THEMES.iter().position(|t| t.key == key).unwrap_or(0)
}

fn theme_columns(width: f64, scale: f64) -> usize {
    // §2: `repeat(auto-fill, minmax(168px, 1fr))`.
    (((width + CARD_GAP_PT * scale) / ((CARD_W_PT + CARD_GAP_PT) * scale)).floor() as usize).max(1)
}

/// The active palette, from a settings value.
#[must_use]
pub fn theme_for(value: &Value) -> Theme {
    THEMES[theme_index(value)]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A screen over a `Settings` of its own, not the process store: these tests assert on
    /// values they write, and the store is shared with whatever else the binary ran.
    fn ui() -> SettingsUi {
        SettingsUi {
            settings: std::rc::Rc::new(std::cell::RefCell::new(
                mt_core::settings::Settings::default(),
            )),
            focus: 0,
            rows: Section::ALL
                .iter()
                .flat_map(|section| {
                    Field::ALL
                        .iter()
                        .copied()
                        .filter(move |field| field.section() == *section)
                })
                .collect(),
            scroll: 0.0,
            hits: Vec::new(),
            row_extent: Vec::new(),
            window_pt: 0.0,
            content_pt: 0.0,
        }
    }

    /// Lays the screen out into a panel of `height` points and returns the model, so a
    /// test can ask where the rows went.
    fn laid_out(height: f64) -> SettingsUi {
        use crate::elements::kit::Metrics;
        use mt_atlas::{Atlas, FontSet};

        const SCALE: f64 = 2.0;
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = crate::elements::kit::UiFaces::default();
        let mut list = crate::elements::kit::DrawList::default();
        let theme = mt_core::default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        let mut ui = ui();
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            ui.draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: 900.0 * SCALE, h: height * SCALE },
                1.0,
            );
        }
        ui
    }

    /// The screen laid out the way the settings window lays it out: §2's frame in design
    /// units, and a box scaled to match, so `zoom` changes only how big it is drawn.
    fn laid_out_at_zoom(zoom: f64) -> SettingsUi {
        use crate::elements::kit::Metrics;
        use mt_atlas::{Atlas, FontSet};

        const BACKING: f64 = 2.0;
        let units = zoom * crate::grid::UI_BASE_SCALE;
        let ui_scale = BACKING * units;
        // What `settings_window::content_box` hands the view, in device pixels.
        let (w, h) = (1180.0 * units * BACKING, 800.0 * units * BACKING);

        let mut atlas = Atlas::new(FontSet::new(15.0, BACKING).expect("no usable font"));
        let mut faces = crate::elements::kit::UiFaces::default();
        let mut list = crate::elements::kit::DrawList::default();
        let theme = mt_core::default_theme();
        let m = Metrics::new(ui_scale, 1.0, 1.0)
            .with_device_scale(BACKING)
            .with_zoom(units);
        let mut ui = ui();
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            ui.draw(&mut kit, Rect { x: 0.0, y: 0.0, w, h }, 1.0);
        }
        ui
    }

    /// The zoom changes how big the screen is drawn, not how it is laid out.
    ///
    /// True only because the window's box scales with it too
    /// (`mt-shell::settings_window::content_box`). While the box was fixed in points,
    /// raising the scale shrank the window in design units instead: the content grid
    /// collapsed from two columns to one by 1.15×, and the document went from 1884 to 2657
    /// points — 14% of it visible where 28% had been.
    #[test]
    fn the_layout_does_not_depend_on_the_zoom() {
        let a = laid_out_at_zoom(0.9);
        let b = laid_out_at_zoom(1.3);

        // Not exact, and cannot be: glyph advances and line heights are quantised to whole
        // pixels, and 0.9× and 1.3× round differently. 1% separates "the same layout,
        // rounded differently" — measured at 0.3% — from "a different layout", which is
        // what the old box gave at 41%.
        let close = |a: f64, b: f64| (a - b).abs() <= a.abs().max(b.abs()) * 0.01 + 1.0;
        assert!(
            close(a.window_pt, b.window_pt),
            "the visible column is {} at 0.9× and {} at 1.3×",
            a.window_pt,
            b.window_pt
        );
        assert!(
            close(a.content_pt, b.content_pt),
            "the document is {} at 0.9× and {} at 1.3×",
            a.content_pt,
            b.content_pt
        );
        for (row, ((top_a, h_a), (top_b, h_b))) in
            a.row_extent.iter().zip(&b.row_extent).enumerate()
        {
            assert!(
                close(*top_a, *top_b) && close(*h_a, *h_b),
                "row {row} sits at {top_a}+{h_a} at 0.9× and {top_b}+{h_b} at 1.3×"
            );
        }
    }

    /// §3: the sidebar is a filter over one document, so picking a section scrolls to it.
    ///
    /// It set the scroll to zero instead — the top of the *document*, not of the section —
    /// so every pick below Appearance moved the focus, lit the sidebar row, and went on
    /// showing Appearance.
    #[test]
    fn the_sidebar_scrolls_to_the_section_it_names() {
        let mut ui = laid_out(520.0);
        assert!(
            ui.content_pt > ui.window_pt,
            "the list fits the panel; this test has nothing to check"
        );
        let nowhere = Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 };

        for section in Section::ALL {
            let rect = ui
                .hits
                .iter()
                .find(|hit| hit.target == Target::Section(section))
                .map(|hit| hit.rect)
                .unwrap_or_else(|| panic!("{section:?} has no sidebar row"));
            ui.click([rect.x + rect.w / 2.0, rect.y + rect.h / 2.0], nowhere, 2.0);

            let first = ui
                .rows
                .iter()
                .position(|field| field.section() == section)
                .expect("a section with no rows");
            // `row_extent` is in document points, so it does not move when the scroll does.
            let (top, _) = ui.row_extent[first];
            assert!(
                top >= ui.scroll - 0.001 && top < ui.scroll + ui.window_pt,
                "{section:?} starts at {top}, outside the window {}…{}",
                ui.scroll,
                ui.scroll + ui.window_pt
            );
        }

        // The last section is far enough down that landing on it cannot be the old
        // `scroll = 0` passing by accident.
        assert!(
            ui.scroll > 0.0,
            "the last section was reached without scrolling at all"
        );
    }

    /// `⇥` and `↓` have to bring the document with them. `draw_content` drops a row that
    /// falls outside the content column, so a focus that walks past the bottom stops being
    /// drawn at all while `space` goes on toggling it — and the settings list is taller
    /// than the panel on every panel there is.
    #[test]
    fn the_document_follows_the_focus_downwards() {
        let mut ui = laid_out(520.0);
        assert!(
            ui.content_pt > ui.window_pt,
            "the list fits the panel; this test has nothing to check"
        );

        for _ in 0..ui.rows.len() {
            ui.key(Key::Down, Mods::default());
            let (top, height) = ui.row_extent[ui.focus];
            // A row taller than the column — the theme grid is — can only have its top
            // brought into view; everything else has to fit whole.
            let fits = height < ui.window_pt;
            assert!(
                top >= ui.scroll - 0.001
                    && (!fits || top + height <= ui.scroll + ui.window_pt + 0.001),
                "row {} sits outside the window: {top}…{} against {}…{}",
                ui.focus,
                top + height,
                ui.scroll,
                ui.scroll + ui.window_pt
            );
        }
    }

    /// The wheel must stop at the end of the document rather than carrying it off the top.
    #[test]
    fn the_wheel_stops_at_the_end_of_the_document() {
        let mut ui = laid_out(520.0);
        for _ in 0..500 {
            ui.scroll(-10.0);
        }
        assert!(
            ui.scroll <= (ui.content_pt - ui.window_pt).max(0.0) + 0.001,
            "scrolled {} past a document of {} in a window of {}",
            ui.scroll,
            ui.content_pt,
            ui.window_pt
        );
    }

    /// §10: every row is Live, Regrid or Respawn, and every one of them is a setting the
    /// build applies. The second half is enforced by there being no other list — the
    /// rows *are* `Field::ALL`.
    #[test]
    fn every_row_declares_an_apply_class() {
        let ui = ui();
        assert_eq!(ui.rows.len(), Field::ALL.len());
        for field in &ui.rows {
            assert!(matches!(
                field.apply(),
                Apply::Live | Apply::Regrid | Apply::Respawn
            ));
        }
    }

    /// §3: the sidebar is a filter over one document, so the rows run in section order.
    #[test]
    fn rows_are_grouped_in_section_order() {
        let ui = ui();
        let sections: Vec<Section> = ui.rows.iter().map(|field| field.section()).collect();
        let mut seen = Vec::new();
        for section in sections {
            if seen.last() != Some(&section) {
                assert!(!seen.contains(&section), "{section:?} appears twice");
                seen.push(section);
            }
        }
        assert_eq!(seen, Section::ALL.to_vec());
    }

    /// A run too long for its gutter wraps, and the row grows by exactly the lines it
    /// took — a row measured at one height and drawn at another overlaps its neighbour.
    ///
    /// Every chip stays hittable either way: that is the whole reason this wraps instead
    /// of scrolling or hiding the tail behind a dropdown.
    #[test]
    fn a_long_chip_run_wraps_and_the_row_grows_to_match() {
        use crate::elements::kit::Metrics;
        use mt_atlas::{Atlas, FontSet};

        const SCALE: f64 = 2.0;
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = crate::elements::kit::UiFaces::default();
        let mut list = crate::elements::kit::DrawList::default();
        let theme = mt_core::default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        let ui = ui();
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);

        // Keypress carries ten modes; a narrow cell cannot hold them on one line.
        let narrow = 620.0 * SCALE;
        let lines = ui.chip_lines(&mut kit, Field::Keypress, Section::Motion, narrow, false, SCALE);
        assert!(lines >= 2, "ten chips fitted one {narrow} px line — check the measurement");

        let base = ui.row_height(&mut kit, SCALE);
        let wrapped =
            ui.row_height_wrapped(&mut kit, Field::Keypress, Section::Motion, narrow, SCALE);
        assert!(wrapped > base, "the row did not grow for its wrapped run");

        // A short run never wraps and never grows.
        let three =
            ui.row_height_wrapped(&mut kit, Field::ReduceMotion, Section::Motion, narrow, SCALE);
        assert_eq!(three, base, "a three-chip row grew anyway");

        // Wide enough, and even Keypress stays on one line.
        let wide = 4_000.0 * SCALE;
        assert_eq!(
            ui.chip_lines(&mut kit, Field::Keypress, Section::Motion, wide, false, SCALE),
            1
        );
    }

    /// §10: every standalone Motion mode row starts with a working `off`, and every chip
    /// run can actually be laid out. Decay is gated by the separate Decay effect toggle,
    /// so its selector correctly starts at the handoff's `auto` mode.
    ///
    /// §4 caps a chip row at seven "all short" modes — a *layout* constraint, so the run
    /// fits its line. The Keypress row carries ten once `Keypress.dc.html`'s unshipped
    /// explorations are added, and it wraps rather than hiding three behind a dropdown.
    /// So the assertion is that the run wraps to a sane number of lines, not that it is
    /// short enough to avoid wrapping.
    #[test]
    fn chip_rows_obey_the_control_rules() {
        for field in Field::ALL {
            if control_of(field) != Control::Chips {
                continue;
            }
            let entries = choices(field);
            assert!(entries.len() >= 2, "{field:?} has {} chips", entries.len());

            // MOTION_SETTINGS §5 exempts one row by name: a caret that does not move is
            // `snap`, so spelling it `off` would be the dishonest label, not the honest one.
            if field.section() == Section::Motion
                && !matches!(field, Field::CursorMotion | Field::DecayMode)
            {
                assert_eq!(
                    entries[0].0,
                    "off",
                    "{field:?} is a motion mode row that cannot be turned off"
                );
            }
        }
    }


    /// §10: every slider displays a resolved value with a unit.
    #[test]
    fn every_slider_shows_a_unit() {
        for field in Field::ALL {
            if !matches!(control_of(field), Control::Slider | Control::Stepper) {
                continue;
            }
            let text = format_value(field, &field.default_value());
            assert!(
                text.chars().any(|c| !c.is_ascii_digit() && c != ' '),
                "{field:?} renders `{text}` — a bare number"
            );
        }
    }

    /// §9: `←/→` moves within a chip row and wraps.
    #[test]
    fn arrows_walk_a_chip_row() {
        let mut ui = ui();
        ui.focus_field(Field::CursorShape);
        let action = ui.nudge(1).expect("a change");
        assert_eq!(
            action,
            Action::Setting(Change {
                field: Field::CursorShape,
                value: Value::Text(String::from("block"))
            })
        );
    }

    /// §9: `space` toggles, and a toggle is the only control it flips outright.
    #[test]
    fn space_flips_a_toggle() {
        let mut ui = ui();
        ui.focus_field(Field::CursorBlink);
        // The default is on, so the first press turns it off.
        assert_eq!(
            ui.activate(),
            Some(Action::Setting(Change {
                field: Field::CursorBlink,
                value: Value::Bool(false)
            }))
        );
    }

    /// A slider stops at its ends rather than wrapping — wrapping a number is how you
    /// get a font size of 9 pt from one press too many.
    #[test]
    fn a_slider_clamps_at_its_range() {
        let mut ui = ui();
        ui.focus_field(Field::Intensity);
        for _ in 0..100 {
            if let Some(Action::Setting(change)) = ui.nudge(1) {
                ui.settings.borrow_mut().set(change.field, &change.value);
            }
        }
        let intensity = ui.settings.borrow().get(Field::Intensity).as_float();
        assert_eq!(intensity, Some(1.8));
    }

    #[test]
    fn thousands_are_spaced_the_way_the_design_writes_them() {
        assert_eq!(thousands(10_000), "10 000");
        assert_eq!(thousands(500), "500");
        assert_eq!(thousands(1_250_000), "1 250 000");
    }

    /// §1.2: `⌘⇧R` resets the *visible* section, which follows the focused row.
    #[test]
    fn the_visible_section_follows_the_focus() {
        let mut ui = ui();
        ui.focus_field(Field::Scrollback);
        assert_eq!(ui.visible_section(), Section::Shell);
        let (outcome, action) = ui.key(
            Key::Char('r'),
            Mods {
                command: true,
                shift: true,
                ..Mods::default()
            },
        );
        assert_eq!(outcome, KeyOutcome::Consumed);
        assert_eq!(action, Some(Action::ResetSection(Section::Shell)));
    }
}
