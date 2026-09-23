use super::*;

/// The terminal header's entry point to the application-wide Settings window.
///
/// Its ink intentionally uses the Settings window's `saved on change` tier: both are
/// `fg` at 34% alpha. Keeping the fraction here, next to the glyph that needs it,
/// prevents a future chrome retheme from quietly making the two affordances disagree.
pub(super) const SETTINGS_BUTTON_INK_ALPHA: f32 = 0.34;
const SETTINGS_BUTTON_HOVER_INK_ALPHA: f32 = 0.72;
/// Short enough to feel immediate, but long enough to soften a pointer crossing the edge.
const SETTINGS_BUTTON_HOVER_FADE_SECONDS: f64 = 0.250;
const SETTINGS_BUTTON_GLYPH: &str = "\u{2699}";
/// `⚙`'s visible outline occupies only about 60% of its typographic em square. At 24 pt
/// that outline, rather than the font's invisible side bearing, matches the 14 pt traffic
/// lights on the other side of the header.
const SETTINGS_BUTTON_SIZE_PT: f64 = 24.0;
const SETTINGS_BUTTON_HIT_PT: f64 = 28.0;
const SETTINGS_BUTTON_RIGHT_INSET_PT: f64 = 12.0;
// const SETTINGS_UPDATE_BADGE_DIAMETER_PT: f64 = 5.0;
const SETTINGS_UPDATE_BADGE_DIAMETER_PT: f64 = 6.0;
/// Device pixels: a precise 1–2 px visual gap, independent of backing scale.
const SETTINGS_UPDATE_BADGE_GAP_PX: f64 = 1.5;
/// Optical correction for the gear's uneven outer teeth: its ink bounds extend farther
/// right and higher than the visual mass, so the badge needs a small inward nudge.
// const SETTINGS_UPDATE_BADGE_OPTICAL_OFFSET_PX: [f64; 2] = [-8.0, 2.0];
const SETTINGS_UPDATE_BADGE_OPTICAL_OFFSET_PX: [f64; 2] = [-10.0, 2.0];

/// Geometry shared by the header's drawing and its hit test.
///
/// Coordinates are device pixels from the window's top-left, as are all chrome
/// primitives. The visible gear remains 12 pt from the right edge while the target is
/// enlarged to the platform's conventional 28 pt control size.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SettingsButtonGeometry {
    icon: [f64; 4],
    hit: [f64; 4],
}

impl SettingsButtonGeometry {
    fn contains(self, point: [f64; 2]) -> bool {
        let [x, y, width, height] = self.hit;
        point[0] >= x && point[0] < x + width && point[1] >= y && point[1] < y + height
    }
}

fn settings_button_geometry(
    viewport_width: f64,
    header_height: f64,
    backing_scale: f64,
) -> Option<SettingsButtonGeometry> {
    if viewport_width <= 0.0 || header_height <= 0.0 || backing_scale <= 0.0 {
        return None;
    }
    let icon_size = SETTINGS_BUTTON_SIZE_PT * backing_scale;
    let hit_size = SETTINGS_BUTTON_HIT_PT * backing_scale;
    let icon_x =
        (viewport_width - SETTINGS_BUTTON_RIGHT_INSET_PT * backing_scale - icon_size).max(0.0);
    let icon_y = ((header_height - icon_size) / 2.0).max(0.0);
    let hit_x =
        (icon_x - (hit_size - icon_size) / 2.0).clamp(0.0, (viewport_width - hit_size).max(0.0));
    let hit_y =
        (icon_y - (hit_size - icon_size) / 2.0).clamp(0.0, (header_height - hit_size).max(0.0));
    Some(SettingsButtonGeometry {
        icon: [icon_x, icon_y, icon_size, icon_size],
        hit: [hit_x, hit_y, hit_size, hit_size],
    })
}

fn settings_button_alpha(from: f32, hovered: bool, start: Option<f64>, now: f64) -> f32 {
    let target = if hovered {
        SETTINGS_BUTTON_HOVER_INK_ALPHA
    } else {
        SETTINGS_BUTTON_INK_ALPHA
    };
    let progress = start.map_or(1.0, |start| {
        crate::motion::ease_in_out_cubic(
            ((now - start) / SETTINGS_BUTTON_HOVER_FADE_SECONDS).clamp(0.0, 1.0),
        ) as f32
    });
    from + (target - from) * progress
}

fn settings_update_badge_geometry(glyph: [f64; 4], backing_scale: f64) -> [f64; 4] {
    let diameter = SETTINGS_UPDATE_BADGE_DIAMETER_PT * backing_scale;
    let [x, y, width, _] = glyph;
    let [optical_x, optical_y] = SETTINGS_UPDATE_BADGE_OPTICAL_OFFSET_PX;
    [
        // The real ink bounds avoid both the wide text bearing and the gear itself.
        x + width + SETTINGS_UPDATE_BADGE_GAP_PX + optical_x,
        (y - diameter * 0.25 + optical_y).max(0.0),
        diameter,
        diameter,
    ]
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod settings_button_tests {
    use super::*;

    #[test]
    fn the_header_gear_is_right_aligned_and_its_target_contains_it() {
        let geometry = settings_button_geometry(1200.0, 67.2, 2.0).expect("visible header");
        assert_eq!(geometry.icon[0], 1128.0);
        assert!((geometry.icon[1] - 9.6).abs() < 1e-9);
        assert_eq!(geometry.icon[2..], [48.0, 48.0]);
        assert_eq!(geometry.hit[0], 1124.0);
        assert!((geometry.hit[1] - 5.6).abs() < 1e-9);
        assert_eq!(geometry.hit[2..], [56.0, 56.0]);
        assert!(geometry.contains([1163.0, 33.6]));
        assert!(!geometry.contains([1123.9, 33.6]));
    }

    #[test]
    fn the_header_gear_fade_reaches_each_hover_target() {
        assert_eq!(
            settings_button_alpha(SETTINGS_BUTTON_INK_ALPHA, true, Some(1.0), 1.0),
            SETTINGS_BUTTON_INK_ALPHA,
        );
        assert!(
            (settings_button_alpha(SETTINGS_BUTTON_INK_ALPHA, true, Some(1.0), 1.125) - 0.53).abs()
                < 1e-6
        );
        assert_eq!(
            settings_button_alpha(SETTINGS_BUTTON_INK_ALPHA, true, Some(1.0), 1.25),
            SETTINGS_BUTTON_HOVER_INK_ALPHA,
        );
        assert_eq!(
            settings_button_alpha(SETTINGS_BUTTON_HOVER_INK_ALPHA, false, Some(1.0), 1.25),
            SETTINGS_BUTTON_INK_ALPHA,
        );
    }

    #[test]
    fn the_update_badge_sits_on_the_gears_upper_right_edge() {
        let badge = settings_update_badge_geometry([100.0, 24.0, 32.0, 32.0], 2.0);
        assert_eq!(badge[0], 123.5);
        assert!((badge[1] - 23.0).abs() < 1e-9);
        assert_eq!(badge[2..], [12.0, 12.0]);
    }
}

impl Renderer {
    /// The app-owned top strip where header controls live. AppKit may reserve a taller
    /// `contentLayoutRect` for native tabs, but that extension belongs to terminal
    /// content avoidance, not to the controls already positioned above the tab strip.
    fn header_control_height(&self) -> f64 {
        let own = crate::grid::CHROME_TOP_POINTS * self.layout.ui_scale * self.layout.scale;
        own.min(self.layout.chrome_top)
    }

    /// Rebuilds the overlay's geometry, but only when it has actually changed.
    ///
    /// The generation is bumped on the rebuild, not on the call: a panel sitting open
    /// with a settled selection leaves every slot holding the generation it already has,
    /// and [`InstanceRing::sync`](crate::text) returns without writing a byte.
    pub(super) fn rebuild_overlay_layer(&mut self, now: f64) {
        let overlay_revision = self.overlay.revision();
        if overlay_revision == self.cached_overlay_revision && !self.chrome_dirty {
            return;
        }
        self.cached_overlay_revision = overlay_revision;
        // Bumped, not assigned from `overlay_revision`: the status bar and input dock
        // rebuild `self.top` on their own triggers the overlay's revision knows nothing
        // about, and `InstanceRing::sync`'s per-slot generation check needs a value that
        // actually changes on every real rebuild to know a re-upload is due.
        self.top_generation = self.top_generation.wrapping_add(1);
        self.top.clear();

        let atlas = Rc::clone(&self.atlas_handle.atlas);
        let mut atlas = atlas.borrow_mut();

        // The status bar, header rule, and dock are chrome, not overlay content — they
        // draw on every rebuild regardless of whether a panel is open, so they sit
        // outside the `is_visible` check below that gates the overlay's own geometry.
        self.draw_header_rule(&mut atlas);
        self.draw_status_bar(&mut atlas);
        // Classic header/status fills are deliberately first and contiguous. The frame
        // encoder can apply destination-alpha-preserving blending to exactly this prefix
        // without a second list, upload, or allocation. Material themes paint both bands
        // in pass 0, so their prefix is empty.
        self.chrome_bar_shape_count = self.top.shapes.len();
        self.draw_settings_button(&mut atlas);
        self.draw_input_dock(&mut atlas, now);
        self.draw_preedit(&mut atlas);
        self.draw_rail(&mut atlas);
        self.draw_bell_flash(now);
        self.chrome_dirty = false;

        if self.overlay.is_visible() {
            // Four disjoint fields, borrowed at once — no `mem::take` dance, which here
            // would have meant building a whole second `Overlay` (and re-reading the
            // settings file) on every rebuild.
            self.overlay.build(
                &mut atlas,
                &mut self.ui_faces,
                &mut self.top,
                &self.theme,
                self.layout.viewport,
                self.layout.scale,
                self.layout.ui_scale,
                now,
                self.clock.time_ms(),
            );
        }
    }

    /// The header band. Draws into `self.top`, the same arbitrary-x chrome layer the
    /// overlay uses, so it needs no second GPU sync path.
    /// The divider under the header band.
    ///
    /// The blueprint lifts the titlebar one surface step above the feed (`--bgUp`) and
    /// closes it with the shared `--line` hairline.
    ///
    /// The design's chrome table gives every rule in this window as
    /// `rgba(255,255,255,.06)`, so this is the same `Kit::rule` the status bar's top
    /// border and the dock's use.
    pub(super) fn draw_header_rule(&mut self, atlas: &mut mt_atlas::Atlas) {
        let scale = self.layout.scale;
        let y = self.layout.chrome_top.round();
        if y <= 0.0 {
            return;
        }
        let width = self.layout.viewport[0];
        let m = self.dock_metrics();
        let mut kit = Kit::new(atlas, &mut self.ui_faces, &mut self.top, &self.theme, m);
        // Over a material this band and its hairline are painted by pass 0,
        // in sRGB, where the alpha means what the design says it means. Drawing them
        // here as well would put a second, linear-blended copy on top.
        if self.theme.material.is_some() {
            return;
        }
        kit.push_shape(crate::shape::ShapeInstance {
            origin: [0.0, 0.0],
            size: [width as f32, y as f32],
            radius: 0.0,
            stroke_w: 0.0,
            fill: self.theme.bg_up(),
            stroke_col: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
        let fill = crate::elements::kit::rule(kit.theme(), 1.0);
        kit.push_shape(crate::shape::ShapeInstance {
            origin: [0.0, y as f32],
            size: [width as f32, (0.5 * scale).max(1.0) as f32],
            radius: 0.0,
            stroke_w: 0.0,
            fill,
            stroke_col: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
    }

    /// Draws the settings gear over the header in the same subdued ink as the Settings
    /// screen's `saved on change` note.
    fn draw_settings_button(&mut self, atlas: &mut mt_atlas::Atlas) {
        if !self.header_controls_visible {
            return;
        }
        let Some(geometry) = settings_button_geometry(
            self.layout.viewport[0],
            self.header_control_height(),
            self.layout.scale,
        ) else {
            return;
        };
        let ink = Role::Fg.at(
            &self.theme,
            self.settings_button_ink_alpha(self.clock.now()),
        );
        let badge_visible = self.settings_update_available;
        let badge_scale = self.layout.scale;
        let badge_color = mt_core::UPDATE_BADGE;
        let m = self.dock_metrics();
        let mut kit = Kit::new(atlas, &mut self.ui_faces, &mut self.top, &self.theme, m);
        let (baseline, line_height) = kit.text_metrics(
            SETTINGS_BUTTON_SIZE_PT,
            crate::elements::kit::WEIGHT_REGULAR,
        );
        let glyph_width = kit.text_width(
            SETTINGS_BUTTON_GLYPH,
            SETTINGS_BUTTON_SIZE_PT,
            crate::elements::kit::WEIGHT_REGULAR,
        );
        let [x, y, width, height] = geometry.icon;
        let glyph_pen_x = x + (width - glyph_width) / 2.0;
        let glyph_pen_y = y + (height - line_height) / 2.0 + baseline;
        let glyph_bounds = kit.text_glyph_bounds(
            '\u{2699}',
            [glyph_pen_x, glyph_pen_y],
            SETTINGS_BUTTON_SIZE_PT,
            crate::elements::kit::WEIGHT_REGULAR,
        );
        kit.text(
            SETTINGS_BUTTON_GLYPH,
            [glyph_pen_x, glyph_pen_y],
            SETTINGS_BUTTON_SIZE_PT,
            crate::elements::kit::WEIGHT_REGULAR,
            ink,
        );
        if let (Some(glyph), true) = (glyph_bounds, badge_visible) {
            let [x, y, width, height] = settings_update_badge_geometry(glyph, badge_scale);
            kit.push_shape(crate::shape::ShapeInstance {
                origin: [x as f32, y as f32],
                size: [width as f32, height as f32],
                radius: (width / 2.0) as f32,
                stroke_w: 0.0,
                fill: badge_color,
                stroke_col: 0,
                birth_ms: 0,
                anim: 0,
                square_corners: 0,
            });
        }
    }

    /// Whether a device-pixel point lands in the Settings gear's enlarged hit target.
    pub fn settings_button_hit_test(&self, point: [f64; 2]) -> bool {
        if !self.header_controls_visible {
            return false;
        }
        settings_button_geometry(
            self.layout.viewport[0],
            self.header_control_height(),
            self.layout.scale,
        )
        .is_some_and(|geometry| geometry.contains(point))
    }

    /// Exposes header-control ownership to the AppKit lifecycle probe without deriving
    /// it from a sampled pixel or duplicating renderer state in the view.
    #[doc(hidden)]
    pub fn header_controls_visible(&self) -> bool {
        self.header_controls_visible
    }

    /// Sets the header gear's hover target and arms the finite 170 ms fade.
    pub fn set_settings_button_hovered(&mut self, hovered: bool, now: f64) {
        if self.settings_button_hovered == hovered {
            return;
        }
        // A re-entry can happen before the previous fade lands. Starting from the value
        // currently on screen, rather than either endpoint, keeps that reversal smooth.
        self.settings_button_hover_from = self.settings_button_ink_alpha(now);
        self.settings_button_hovered = hovered;
        self.settings_button_hover_start = self.motion_enabled.then_some(now);
        self.chrome_dirty = true;
        self.pacer.wake_once(now);
        if self.motion_enabled {
            self.pacer
                .note_animation(now, SETTINGS_BUTTON_HOVER_FADE_SECONDS);
        }
    }

    /// Applies Sparkle's last update-check result to the header without keeping a frame
    /// loop alive. The caller wakes exactly one frame so an unfocused terminal updates too.
    pub fn set_settings_update_available(&mut self, available: bool, now: f64) {
        if self.settings_update_available == available {
            return;
        }
        self.settings_update_available = available;
        self.chrome_dirty = true;
        self.pacer.wake_once(now);
    }

    fn settings_button_ink_alpha(&self, now: f64) -> f32 {
        settings_button_alpha(
            self.settings_button_hover_from,
            self.settings_button_hovered,
            self.settings_button_hover_start,
            now,
        )
    }

    /// Rebuilds chrome only while the finite hover fade is alive, including its final
    /// endpoint frame. The display link then goes back to its normal idle pacing.
    pub(super) fn advance_settings_button_hover_fade(&mut self, now: f64) {
        let Some(start) = self.settings_button_hover_start else {
            return;
        };
        self.chrome_dirty = true;
        if now - start >= SETTINGS_BUTTON_HOVER_FADE_SECONDS {
            self.settings_button_hover_start = None;
        }
    }

    /// Shared by [`Self::draw_rail`] (paint) and [`Self::rail_hit_rect`]/
    /// [`Self::rail_drag_to`] (hit-test and drag) — one formula, so a click always lands
    /// on the pixel the frame before it actually painted.
    pub(super) fn rail_geometry(&self) -> Option<RailGeometry> {
        let scale = self.layout.scale * self.layout.ui_scale;
        let viewport = self.layout.viewport;
        let rows = f64::from(self.layout.rows);

        // The same two numbers the design note asks for: first visible row and total
        // rows. `applied_scroll_lines` is whole lines of history revealed above the
        // live screen; `scroll_shift` is the sub-line pixel remainder that same frame
        // is drawn at (RowInfo.y's own float, per `crate::scroll`'s header comment) —
        // reading both is what keeps the thumb tracking the actual picture pixel for
        // pixel instead of snapping once a row. `.max(1.0)` on `cell_h` only guards a
        // layout not yet measured; it is never that small in practice.
        let cell_h = self.layout.cell_h.max(1.0);
        let continuous_scroll = self.applied_scroll_lines as f64 + self.scroll_shift / cell_h;
        let total = (self.scrollback_lines() + rows).max(1.0);
        let view_first = (total - rows - continuous_scroll).max(0.0);
        // The thumb's actual travel range is the scrollable depth (`total - rows`), not
        // the whole buffer: normalizing by `total` left the thumb short of the track's
        // own bottom edge by however many lines make up one screen, which reads as a
        // gap under it at rest.
        let scroll_range = (total - rows).max(0.0);

        let width = (3.0 * scale).max(1.0);
        let inset = 6.0 * scale;
        let top = self.layout.chrome_top + inset;
        let height =
            (viewport[1] - self.layout.chrome_top - self.layout.chrome_bottom - 2.0 * inset)
                .max(0.0);
        if height <= 0.0 {
            return None;
        }

        // Floored at ~24 px or two rows, whichever is larger, or a ten-thousand-line
        // scrollback would shrink it to an unclickable sliver.
        let floor = (24.0 * scale).max(2.0 * cell_h);
        let thumb_h = (height * rows / total).max(floor).min(height);
        let fraction = if scroll_range > 0.0 {
            (view_first / scroll_range).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let thumb_y = top + (height - thumb_h) * fraction;

        Some(RailGeometry {
            x: viewport[0] - inset - width,
            width,
            top,
            height,
            thumb_h,
            thumb_y,
            scroll_range,
        })
    }

    /// The auto-hiding scroll rail — "Scroll Indicator.dc.html" 12a, the picked
    /// direction over the removed `scroll` catalogue entry's gutter+track+marks: a 3 pt
    /// hairline thumb, nothing else, visible only while [`crate::rail::Rail`]'s fade
    /// says so.
    ///
    /// Position and length are read fresh every call and never eased — the design note
    /// is explicit ("never animate the thumb's length"); only `rail.opacity()` is.
    pub(super) fn draw_rail(&mut self, atlas: &mut mt_atlas::Atlas) {
        if self.alt_screen() {
            return;
        }
        let opacity = self.rail.opacity();
        if opacity <= 0.0 {
            return;
        }
        let Some(g) = self.rail_geometry() else {
            return;
        };

        let color =
            crate::elements::kit::with_alpha(Role::Accent.color(&self.theme), opacity as f32);
        let m = self.dock_metrics();
        let mut kit = Kit::new(atlas, &mut self.ui_faces, &mut self.top, &self.theme, m);
        kit.push_shape(crate::shape::ShapeInstance {
            origin: [g.x as f32, g.thumb_y as f32],
            size: [g.width as f32, g.thumb_h as f32],
            radius: (g.width / 2.0) as f32,
            stroke_w: 0.0,
            fill: color,
            stroke_col: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
    }

    /// Device-pixel `(x, y, w, h)` hit rect for the rail's thumb, padded 6 pt on every
    /// side — a 3 pt-wide hairline is not a real target otherwise. `None` only for
    /// alt-screen, where there is no rail at all.
    ///
    /// Deliberately **not** gated on `rail.opacity() > 0.0`: the rail auto-hides ~0.9 s
    /// after the last scroll (`rail::HIDE_AFTER`), so a hit-test that required current
    /// visibility would make the thumb ungrabbable outside that window — which is most
    /// of the time. A click here is itself the reveal; `rail_begin_drag` pins opacity
    /// at 1 for the duration, so grabbing a hidden rail is exactly how it says "here".
    pub fn rail_hit_rect(&self) -> Option<(f64, f64, f64, f64)> {
        if self.alt_screen() {
            return None;
        }
        let g = self.rail_geometry()?;
        let pad = 6.0 * self.layout.scale * self.layout.ui_scale;
        Some((
            g.x - pad,
            g.thumb_y - pad,
            g.width + 2.0 * pad,
            g.thumb_h + 2.0 * pad,
        ))
    }

    /// Whether a device-pixel point falls inside [`Self::rail_hit_rect`].
    pub fn rail_hit_test(&self, point: [f64; 2]) -> bool {
        self.rail_hit_rect().is_some_and(|(x, y, w, h)| {
            point[0] >= x && point[0] < x + w && point[1] >= y && point[1] < y + h
        })
    }

    /// The thumb's own device-pixel `(x, y, w, h)` — unpadded, unlike
    /// [`Self::rail_hit_rect`]. For resolving exactly where within the thumb a
    /// successful hit-test landed, so a drag can preserve that offset.
    pub fn rail_thumb_rect(&self) -> Option<(f64, f64, f64, f64)> {
        if self.alt_screen() {
            return None;
        }
        let g = self.rail_geometry()?;
        Some((g.x, g.thumb_y, g.width, g.thumb_h))
    }

    /// Starts a thumb drag: pins the rail visible regardless of the hide timer.
    ///
    /// Without this, holding the pointer still mid-drag — or dragging into either
    /// clamped end, where `scroll_drag` sees a sub-epsilon delta and never calls
    /// `rail.note_scroll` — lets the rail fade out from under a cursor that is still
    /// holding the mouse button down on it.
    pub fn rail_begin_drag(&mut self, now: f64) {
        self.rail.set_dragging(true, now);
        self.pacer.note_activity(now);
        self.chrome_dirty = true;
    }

    /// Ends a thumb drag. The hide timer restarts from `now` rather than the rail
    /// vanishing on the spot — releasing the mouse is itself still a gesture.
    pub fn rail_end_drag(&mut self, now: f64) {
        self.rail.set_dragging(false, now);
        self.pacer.note_activity(now);
        self.chrome_dirty = true;
    }

    /// Drags the thumb's top edge to `desired_top` (device pixels) — the caller has
    /// already resolved the pointer's offset within the thumb, so the grab point does
    /// not jump under the cursor the way a naive "thumb follows the pointer" would.
    ///
    /// Goes through [`Self::scroll_drag`] rather than a direct jump: same dead-zone
    /// clamp, same `chrome_dirty` wiring a trackpad gesture gets, because a thumb drag
    /// *is* a trackpad gesture with an inverted mapping. Returns whether the viewport
    /// actually moved — opacity no longer depends on this call actually moving anything
    /// (see [`Self::rail_begin_drag`]), so a caller does not need to treat `false`
    /// specially.
    pub fn rail_drag_to(&mut self, desired_top: f64, now: f64) -> bool {
        let Some(g) = self.rail_geometry() else {
            return false;
        };
        let travel = (g.height - g.thumb_h).max(1.0);
        let fraction = ((desired_top - g.top) / travel).clamp(0.0, 1.0);
        // Inverse of `rail_geometry`'s own `view_first = fraction * scroll_range` and
        // `continuous_scroll = scroll_range - view_first`.
        let target_scroll = g.scroll_range * (1.0 - fraction);
        let cell_h = self.layout.cell_h.max(1.0);
        let current_scroll = self.applied_scroll_lines as f64 + self.scroll_shift / cell_h;
        self.scroll_drag(target_scroll - current_scroll, now)
    }

    pub(super) fn draw_status_bar(&mut self, atlas: &mut mt_atlas::Atlas) {
        if self.alt_screen() {
            return;
        }
        let (top, height) = self.layout.status_bar_band();
        let rect = crate::elements::kit::Rect {
            x: 0.0,
            y: top,
            w: self.layout.viewport[0],
            h: height,
        };
        let (path, virtual_env) = status_context(&self.status_bar_cwd);
        let model = crate::elements::statusbar::SessionStatus {
            virtual_env,
            path,
            branch: &self.git_status.branch,
            added: self.git_status.added,
            modified: self.git_status.modified,
            untracked: self.git_status.untracked,
            ahead: self.git_status.ahead,
            stashes: self.git_status.stashes,
        };
        let m = crate::elements::kit::Metrics::new(
            self.layout.scale * self.layout.ui_scale,
            6.0 * self.layout.scale,
            16.0 * self.layout.scale,
        )
        .with_device_scale(self.layout.scale)
        .with_zoom(self.layout.ui_scale);
        let motion = crate::elements::statusbar::StatusMotion {
            enabled: self.motion_enabled,
            path: self.motion.status_path,
            counters: self.motion.status_counters,
            reflow: self.motion.status_reflow,
            scale: self.motion.scale,
            now_ms: self.clock.time_ms(),
        };
        let mut kit = Kit::new(atlas, &mut self.ui_faces, &mut self.top, &self.theme, m);
        crate::elements::statusbar::draw(
            &mut kit,
            rect,
            &model,
            &mut self.status_bar_cache,
            motion,
        );
    }

    /// `R9h-01`'s `visual` bell: one quad, stroked, around the whole window.
    ///
    /// **One instance and no fill.** `ShapeInstance` already draws a stroke band inside its
    /// own rectangle (`shape.metal`'s `strokeA` term), so an edge flash is a window-sized
    /// rect with a transparent `fill` and the accent in `stroke_col` — no second shape, no
    /// new geometry, and nothing at all in the ring while no bell is ringing.
    ///
    /// Pushed **last** into `self.top`, so it sits over the status bar and the dock: it is
    /// the window that is flashing, not the feed.
    pub(super) fn draw_bell_flash(&mut self, now: f64) {
        let Some(started) = self.bell_flash_started else {
            return;
        };
        let Some(alpha) = bell_flash_alpha(now - started) else {
            return;
        };
        let band = (BELL_FLASH_BAND_PT * self.layout.scale).max(1.0);
        self.top.shapes.push(ShapeInstance {
            // Inset by half the band so the whole width lands inside the drawable: the
            // stroke straddles the rectangle's own boundary.
            origin: [(band * 0.5) as f32, (band * 0.5) as f32],
            size: [
                (self.layout.viewport[0] - band).max(0.0) as f32,
                (self.layout.viewport[1] - band).max(0.0) as f32,
            ],
            radius: 0.0,
            stroke_w: band as f32,
            // Transparent: `base.a` is 0, so the fill term contributes nothing and only
            // the band is painted.
            fill: 0,
            stroke_col: crate::elements::kit::with_alpha(
                Role::Accent.color(&self.theme),
                alpha as f32,
            ),
            birth_ms: 0,
            // The ramp is on the CPU — see `Renderer::bell_flash_started` for why.
            anim: 0,
            square_corners: crate::shape::corners::ALL,
        });
    }

    /// Draws uncommitted IME text at the same caret rectangle AppKit uses for its
    /// candidate window. This is deliberately chrome-layer geometry: committing it is
    /// the only operation allowed to mutate terminal input or cursor coordinates.
    pub(super) fn draw_preedit(&mut self, atlas: &mut mt_atlas::Atlas) {
        if self.preedit.is_empty() {
            return;
        }
        let caret = self.input_method_rect();
        let metrics = Metrics::new(self.layout.scale, self.layout.cell_w, self.layout.cell_h)
            .with_device_scale(self.layout.scale);
        let baseline = caret[1] + self.layout.baseline;
        let width = {
            let mut kit = Kit::new(
                atlas,
                &mut self.ui_faces,
                &mut self.top,
                &self.theme,
                metrics,
            );
            kit.body(
                &self.preedit,
                [caret[0], baseline],
                Role::Fg.color(&self.theme),
            )
        };
        if width > 0.0 {
            self.top.shapes.push(ShapeInstance {
                origin: [
                    caret[0] as f32,
                    (caret[1] + caret[3] - self.layout.rule_thickness) as f32,
                ],
                size: [width as f32, self.layout.rule_thickness.max(1.0) as f32],
                radius: 0.0,
                stroke_w: 0.0,
                fill: Role::Accent.color(&self.theme),
                stroke_col: 0,
                birth_ms: 0,
                anim: 0,
                square_corners: 1,
            });
        }
    }

    /// Keeps the dead-session footer text in step with the session, and does
    /// nothing at all the rest of the time.
    ///
    /// Alive: one `is_some_and` over a `bool` field and one `Option::is_some`, both on
    /// values already in cache, and no allocation — this is the cost the footer imposes
    /// on every ordinary frame for the whole life of a session.
    ///
    /// It runs at all rather than being a one-shot on the transition because the two
    /// facts arrive apart: `child_exited` latches on the reader's EOF, which usually
    /// beats `waitpid`, so the status turns up a pump or two later and the strings have
    /// to be rebuilt around it. That is at most twice per session.
    pub(super) fn sync_exit_footer(&mut self, now: f64) {
        if !self.session_dead() {
            // Not an `else`: this is also how a restarted session drops the footer, and
            // it must run before anything can read a stale one.
            if self.exit_footer.is_some() {
                self.exit_footer = None;
                self.chrome_dirty = true;
            }
            return;
        }
        let status = self.session.as_ref().and_then(mt_core::Session::child_exit);
        if self
            .exit_footer
            .as_ref()
            .is_some_and(|f| f.status == status)
        {
            return;
        }
        let shell = shell_name();
        let (lead, failure) = crate::elements::exit_footer::label(
            crate::elements::exit_footer::shell_leaf(&shell),
            status,
        );
        self.exit_footer = Some(ExitFooterText {
            lead,
            failure,
            status,
        });
        self.chrome_dirty = true;
        // The child dying is the last thing that will ever happen in this window, and
        // nothing else will wake the pacer afterwards — without this the footer would
        // wait for a mouse move to be drawn.
        self.pacer.note_activity(now);
    }

    /// The dead-session footer. Draws into the band the dock has vacated, from strings
    /// `sync_exit_footer` built when the child went: no formatting and no allocation
    /// here, however often `chrome_dirty` brings the layer round.
    pub(super) fn draw_exit_footer(&mut self, atlas: &mut mt_atlas::Atlas) {
        // Computed before the borrows below take `self`'s fields apart, exactly as
        // `draw_input_dock` does with the same two.
        let (top, height) = self.layout.card_band();
        let m = self.dock_metrics();
        let Some(footer) = &self.exit_footer else {
            return;
        };
        let rect = crate::elements::kit::Rect {
            x: 0.0,
            y: top,
            w: self.layout.viewport[0],
            h: height,
        };
        let mut kit = Kit::new(atlas, &mut self.ui_faces, &mut self.top, &self.theme, m);
        crate::elements::exit_footer::draw(
            &mut kit,
            rect,
            &crate::elements::exit_footer::ExitFooter {
                lead: &footer.lead,
                failure: &footer.failure,
            },
        );
    }

    /// The input dock. Draws into `self.top`, same as `draw_status_bar` and the overlay
    /// panels — the arbitrary-x chrome layer needs no second GPU sync path per element.
    pub(super) fn draw_input_dock(&mut self, atlas: &mut mt_atlas::Atlas, now: f64) {
        // Spawn failure has no PTY that can paint an explanation. Reuse the dead-session
        // footer band so the themed frame stays intact and the tab gives a concrete,
        // readable recovery action instead of presenting a false empty terminal.
        if let Some(error) = self.startup_error.as_deref() {
            self.dock_geometry = None;
            self.dock_selection = None;
            let (top, height) = self.layout.card_band();
            let rect = crate::elements::kit::Rect {
                x: 0.0,
                y: top,
                w: self.layout.viewport[0],
                h: height,
            };
            let m = self.dock_metrics();
            let mut kit = Kit::new(atlas, &mut self.ui_faces, &mut self.top, &self.theme, m);
            crate::elements::exit_footer::draw(
                &mut kit,
                rect,
                &crate::elements::exit_footer::ExitFooter {
                    lead: "",
                    failure: error,
                },
            );
            return;
        }
        // The dead-session footer takes the band the moment the dock's meaning expires. Checked
        // before `dock_is_input`, not after: the shell's last reported edit line outlives
        // the shell, so the dock would happily go on drawing a chevron and a caret
        // inviting input into a process that is not there.
        if self.exit_footer.is_some() {
            // No geometry, so the shared caret has nothing to travel to — the same reason
            // the branch below clears it.
            self.dock_geometry = None;
            self.dock_selection = None;
            self.draw_exit_footer(atlas);
            return;
        }
        // `Pending` is a real input surface backed by bounded typeahead: draw the exact
        // empty dock before the PTY exists — chevron, §6's hint and caret, at the geometry
        // they will keep — so the shell's first report changes *content* and nothing else,
        // which `the_first_edit_line_report_changes_nothing_in_an_empty_dock` asserts. Not
        // drawn at all when it is not the input surface: `nvim` gets the window and the
        // cursor, and that band has gone back to the grid. A real report always wins, in
        // direct-model tests and before `poll_session` records the transition. Three readers
        // keep the flag: §6's hint (`Dock::screen_in_use`), Decay, and C2, which it exempts
        // only where rows that owned input outlive that ownership.
        let pending = self.dock_startup.pending() && !self.dock_is_input();
        let screen_in_use = self.startup_screen_in_use(pending);
        if !self.dock_surface_visible() {
            self.dock_geometry = None;
            self.dock_selection = None;
            return;
        }
        // C2. The dock is about to draw the edit line; `pin_input_card` was supposed to
        // have hidden the shell's own echo of it. It only does that inside a row rebuild,
        // so if the buffer was built while the dock did not own input, both copies are on
        // screen. Behind `debug_assertions`, which is every `cargo test` — the counters
        // themselves are always compiled, the assertions over them are not.
        debug_assert!(
            pending || !self.rows_are_stale(),
            "the dock is drawing the edit line over rows built without it, so the shell's \
             echo is still visible underneath — see C2 and af4e1af"
        );
        // Computed before the borrows below, which take `self`'s fields apart.
        let (top, height) = self.layout.card_band();
        let rect = crate::elements::kit::Rect {
            x: 0.0,
            y: top,
            w: self.layout.viewport[0],
            h: height,
        };
        let m = self.dock_metrics();

        let (command, shell_cursor, shell_suggestion) =
            self.session.as_ref().map_or(("", 0, ""), dock_command);
        // A selection's active boundary is the editor caret. Window the command around
        // that boundary as well, or a reversed drag on a long input can move the caret
        // outside the slice the dock actually draws. The shell cursor remains separate:
        // it is synchronized once on mouse-up and remains the authority for PTY editing.
        let selection_head = self.dock_selection_head();
        let cursor = selection_head.unwrap_or(shell_cursor);
        // Echo and completion belong to the shell cursor. Showing either at the local
        // selection head would attach shell-owned decoration to a position it never
        // reported, so active selection suppresses both until it is dismissed.
        let suggestion = selection_head.map_or_else(
            || dock_suggestion(shell_suggestion, self.native_suggestion),
            |_| "",
        );
        let echo = selection_head.is_none().then_some(self.dock_echo).flatten();
        let selection = self.dock_selection.map(DockSelection::ordered);
        let now_ms = self.clock.time_ms();

        let mut kit = Kit::new(atlas, &mut self.ui_faces, &mut self.top, &self.theme, m);
        let geometry = crate::elements::dock::draw(
            &mut kit,
            rect,
            &crate::elements::dock::Dock {
                screen_in_use,
                command,
                cursor,
                suggestion,
                now_ms: self.dock_keypress_birth_ms,
                echo,
                typed: &self.dock_typed,
                selection,
            },
        );
        self.dock_geometry = Some(geometry);
        self.dock_caret_birth_ms = now_ms;
        if !pending {
            self.spawn_input_decay(atlas, &geometry, now_ms, now);
        }
    }

    /// Hands the dock's band, or the window's padding, to the program — or takes them
    /// back — as the session state moves.
    ///
    /// The band is 48 pt of the window. Holding it back while `nvim` is up would leave a
    /// dead strip along the bottom and give the program two fewer rows than the window
    /// can show, for a surface that is not on screen — so the grid reclaims it, and the
    /// child is told, exactly as a window resize tells it. The padding goes the same way,
    /// on its own axis.
    ///
    /// The comparison is against the mode the layout was built with rather than a cached
    /// flag beside it, and rather than measuring the reserved bands back out: two
    /// independent axes leave no signature one distance can carry.
    /// Returns whether the buffer was **rewrapped** — the columns changed, so the same
    /// content came back as a different number of lines. That is a different kind of
    /// movement from output arriving, and §2's lift must not try to slide it.
    ///
    /// Reserving or reclaiming the dock's band changes only the row count, and this
    /// happens on **every command**: the band is held while the dock owns input and given
    /// back while a program runs. A rows-only change does move content — fewer rows means
    /// the bottom anchor gives some up — and that motion is the lift's to smooth.
    ///
    /// Entering or leaving the alternate screen changes the columns as well, so it is a
    /// rewrap and takes no lift. Nothing animates it, and that is the right answer: a
    /// full-screen program taking the window over replaces every cell on it, and sliding
    /// the buffer it is replacing would animate a relationship that does not exist.
    pub(super) fn sync_chrome(&mut self) -> bool {
        let wanted = self.chrome_wanted();
        if wanted == self.layout.chrome {
            return false;
        }
        let viewport = self.layout.viewport;
        let layout = GridLayout::session_with_header_insets(
            &self.atlas(),
            viewport[0],
            viewport[1],
            wanted,
            self.ui_zoom,
            self.header_visible,
            self.header_insets(),
        );
        let rewrapped = layout.cols != self.layout.cols;
        write_column_buckets(&layout, &mut self.column_buckets);
        self.layout = layout;
        self.mark_dirty();
        self.chrome_dirty = true;
        let size = self.win_size();
        // Not one geometry change: `chrome_wanted` flips whenever the dock band changes
        // hands — which is every command — and on every alternate-screen transition, so
        // this runs mid-drag. Forcing the full pass here rewrapped the whole scrollback on
        // the `setFrameSize:` path and sent a primary child the SIGWINCH the drag exists
        // to withhold. Same policy as `flush_pty_resize`; the layout just changed, so
        // `stale` is true by construction.
        let live = self.live_resizing;
        let alternate = self
            .session
            .as_ref()
            .is_some_and(|session| session.is_alternate_screen());
        let notify = should_notify_child(live, self.pty_resize_pending, true, alternate);
        self.resize_session(size, live, notify);
        // A live pass was bounded, so mouse-up still owes the unbounded one. Without this
        // the grid already matches by then and `should_resize_pty` declines it for good.
        self.pty_resize_pending = self.pty_resize_pending || live;
        rewrapped
    }

    /// The dock's caret as a cell, for the shared `Cursor` to travel to.
    ///
    /// The column is the caret's offset in the dock's own character cells, which
    /// `elements::dock::window` has already worked out; the row is the dock's row, which
    /// is off the end of the grid and is what keeps the two caret positions from being
    /// confused for one another.
    pub(super) fn dock_caret_cell(&self) -> Option<(u16, u16)> {
        let geometry = self.dock_geometry?;
        let col = (geometry.caret_cells.round().max(0.0) as u32).min(u32::from(u16::MAX));
        Some((col as u16, self.layout.rows))
    }

    /// Whether the dock is the input surface right now — see [`dock_owns_input`].
    ///
    /// The renderer's own view of it, so the four places that need the answer cannot
    /// each derive it slightly differently again.
    /// The caret's shape. A program's `DECSCUSR` wins over the user's setting, and
    /// `None` means it has no opinion — which is why the model stores an `Option`.
    pub(super) fn resolved_cursor_shape(&self) -> CursorShape {
        self.session
            .as_ref()
            .and_then(|s| s.cursor_shape())
            .map_or(self.cursor_shape, |asked| match asked {
                mt_core::CursorShape::Block => CursorShape::Block,
                mt_core::CursorShape::Underline => CursorShape::Underline,
                mt_core::CursorShape::Bar => CursorShape::Bar,
            })
    }

    /// The caret's blink. Same override rule as [`Self::resolved_cursor_shape`]: a
    /// program's `DECSCUSR` wins over the user's Typography setting, and `None` means
    /// it has no opinion.
    pub(super) fn resolved_cursor_blink(&self) -> bool {
        self.session
            .as_ref()
            .and_then(|s| s.cursor_blink())
            .unwrap_or(self.cursor_blink)
    }

    /// The model's raw `cursor_blink`, unmerged with the user's own setting — so a
    /// test can tell "DECSCUSR asked for solid" apart from "nothing has asked".
    #[doc(hidden)]
    pub fn cursor_blink_for_test(&self) -> Option<bool> {
        self.session.as_ref().and_then(|s| s.cursor_blink())
    }

    pub(super) fn dock_is_input(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| dock_owns_input(s, s.semantic_phase()))
    }

    /// Whether AppKit should treat the dock band as a live editable text surface.
    #[must_use]
    pub fn input_dock_active(&self) -> bool {
        self.dock_is_input()
    }

    /// Whether the Input Dock's current state has shell- or terminal-owned ghost text.
    /// The opt-in end-to-end driver samples this only between presented input events.
    #[doc(hidden)]
    pub fn input_dock_has_suggestion_for_test(&self) -> bool {
        if !self.dock_is_input() {
            return false;
        }
        let shell = self
            .session
            .as_ref()
            .map_or("", |session| dock_command(session).2);
        !dock_suggestion(shell, self.native_suggestion).is_empty()
    }

    /// Whether the visual dock surface, including its one shared caret, is on screen.
    /// This is broader than [`Self::dock_is_input`] only during predicted zsh startup;
    /// row hiding, selection and terminal ownership continue to use the narrower truth.
    pub(super) fn dock_surface_visible(&self) -> bool {
        self.layout.chrome.dock && (self.dock_startup.pending() || self.dock_is_input())
    }

    /// Whether a full-screen program owns the screen right now.
    ///
    /// Deliberately not folded into [`dock_owns_input`]: that predicate is false during
    /// every ordinary command's output as well, and the padding must not follow it.
    pub(super) fn alt_screen(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.is_alternate_screen())
    }

    /// Whether the child is gone. By design the window stays, the buffer
    /// stays, and a dim footer says so.
    pub(super) fn session_dead(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.child_exited)
    }

    /// Whether the caret is present but not where typing goes — drawn at `--d3` instead of
    /// the accent, and not blinking.
    ///
    /// Two ways to be in that state and they are the same state: a modal surface holds
    /// keyboard focus over this pane, or another pane of the split holds it. The second is
    /// what a split needed: every pane draws a caret, and three accented blinking carets
    /// say typing goes to all three.
    pub(super) fn caret_is_parked(&self) -> bool {
        self.overlay.is_visible() || !self.pane_focused
    }

    /// Tells this pane whether it holds the window's keyboard focus, and answers whether
    /// that was news.
    ///
    /// The caller wakes the pacer on `true` and nothing on `false`: the caret changes over
    /// cells that are already uploaded, so no other part of the frame would ask for the
    /// repaint that shows it — and a pane told what it already knew must not buy a frame,
    /// or an unfocused split holds frames open for a caret that is not even blinking.
    ///
    /// `true` by default. A window that was never split never calls this, and looks
    /// exactly as it did before it existed.
    pub fn set_pane_focused(&mut self, focused: bool, now: f64) -> bool {
        if self.pane_focused == focused {
            return false;
        }
        // Read before the flip: this is where the wash *is*, which is where the fade has
        // to start from. Snapping to the depth it was heading for is what makes a held
        // `⌘]` strobe.
        self.focus_fade_from = self.wash_alpha(now);
        self.pane_focused = focused;
        // Under Reduce Motion the cue arrives whole. It carries
        // information — which pane takes the keys — so it is never dropped, only the
        // travel is.
        self.focus_fade_start = self.motion_enabled.then_some(now);
        // `wake_once` rather than `note_activity`: the pane that just lost focus is
        // typically the one about to sit in `Suspended`, which `note_activity` does not
        // buy a frame out of.
        self.pacer.wake_once(now);
        // And `wake_once` buys one frame, which is one of the twelve the fade needs.
        // `note_animation` is what holds the pane Active for the rest of them.
        //
        // Belt and braces today: `wake_once` also sets `last_activity`, and the pacer
        // stays Active for `IDLE_AFTER` = 400 ms after that, which already covers a
        // 200 ms fade. This is the declaration that keeps the fade whole if either
        // constant moves — the length of an animation is not the idle timeout's job to
        // know.
        if self.motion_enabled {
            self.pacer.note_animation(now, FOCUS_FADE_SECONDS);
        }
        true
    }

    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn unfocused_wash_alpha_for_test(&self, now: f64) -> f32 {
        self.wash_alpha(now)
    }

    /// How deep the wash is right now: [`UNFOCUSED_WASH`] on a settled unfocused pane,
    /// `0.0` on a settled focused one, and the eased point between them while the
    /// keyboard is changing hands.
    pub(super) fn wash_alpha(&self, now: f64) -> f32 {
        let target = if self.pane_focused {
            0.0
        } else {
            UNFOCUSED_WASH
        };
        let p = fade_progress(self.focus_fade_start, now);
        self.focus_fade_from + (target - self.focus_fade_from) * p
    }

    /// The wash an unfocused split wears, or `None` once a focused pane has finished
    /// fading out of one.
    ///
    /// One quad the size of the pane, in the pane's **own** background: the content is
    /// mixed toward the colour it already sits on, so nothing shifts hue and a light
    /// theme is lightened rather than blackened. Normally both a flat theme and a
    /// material land in the drawable premultiplied by `window_opacity`, so the fill is
    /// premultiplied the same way. With opaque bars, however, the body and status band
    /// have different destination alphas; that state uses the destination-alpha-scaled
    /// pipeline and supplies straight RGB instead.
    ///
    /// The alpha the fill carries never reaches the drawable: `Blend::KeepAlpha` keeps
    /// the destination's, which is what stops a translucent window's unfocused pane from
    /// turning solid.
    #[cfg(test)]
    pub(super) fn unfocused_wash(&self, viewport: [f32; 2], now: f64) -> Option<CursorQuad> {
        self.unfocused_wash_for_frame(viewport, now)
            .map(|(quad, _)| quad)
    }

    /// Builds the wash and resolves its blend mode only after confirming this pane owes
    /// the draw. The focused single-pane hot path therefore never inspects screen mode.
    pub(super) fn unfocused_wash_for_frame(
        &self,
        viewport: [f32; 2],
        now: f64,
    ) -> Option<(CursorQuad, bool)> {
        // Depth, not focus: the pane that just *took* the keyboard still owes 200 ms of
        // fading out, and both panes stop paying for the pass the moment it lands. A
        // settled focused pane reaches exactly 0.0 — `from + (0 - from) * 1.0` — so this
        // needs no epsilon.
        let alpha = self.wash_alpha(now);
        if alpha <= 0.0 {
            return None;
        }
        let scale_to_destination_alpha = self.unfocused_wash_scales_to_destination_alpha();
        let bg = self.clear_srgb;
        let a = if scale_to_destination_alpha {
            1.0
        } else {
            self.window_opacity as f32
        };
        let header = self.layout.chrome_top.round() as f32;
        let height = (viewport[1] - header).max(0.0);
        if height <= 0.0 {
            return None;
        }
        let quad = CursorQuad {
            origin: [0.0, header],
            size: [viewport[0], height],
            color: [
                srgb_to_linear(bg[0]) as f32 * a,
                srgb_to_linear(bg[1]) as f32 * a,
                srgb_to_linear(bg[2]) as f32 * a,
                alpha,
            ],
        };
        Some((quad, scale_to_destination_alpha))
    }

    /// Whether the unfocused wash crosses regions with different destination alpha.
    /// Alternate-screen sessions have no status bar, so their pane is uniform even
    /// when `Transparent bars` is off and stays on the original pipeline.
    #[inline]
    pub(super) fn unfocused_wash_scales_to_destination_alpha(&self) -> bool {
        !self.transparent_bars && self.window_opacity < 1.0 && !self.alt_screen()
    }

    /// Leading classic chrome shapes that need destination-alpha-preserving blending.
    /// Opaque windows and opaque bars stay on the original single-draw path.
    pub(super) fn translucent_classic_bar_shapes(&self) -> usize {
        if self.theme.material.is_none() && self.chrome_alpha() < 1.0 {
            self.chrome_bar_shape_count
        } else {
            0
        }
    }

    /// The chrome the current session state calls for.
    ///
    /// The shell keeps the band across ordinary commands. Only a program that owns raw
    /// input on the primary screen — observed by the termios probe, or predicted before
    /// Return once its name has been learned — gets those rows back, so an inline agent
    /// starts at its final geometry without making `ls`, `git`, or other commands
    /// regrid. A session whose shell reports no edit line has no dock to reserve for.
    ///
    /// A dead session is the one case that reserves the band without a dock to put in it:
    /// §1's footer draws there, and a band handed back to the grid is one the footer would
    /// overdraw rows in. Reserving it also means the geometry does not move when the child
    /// dies — no regrid, no rewrap of the buffer §1 is keeping.
    pub(super) fn chrome_wanted(&self) -> Chrome {
        let alt = self.alt_screen();
        // Reserved for a dock that *will* exist, not only for one that already does.
        // `dock_can_render` reads `edit_line`, which is `None` for the first tens of
        // milliseconds of every zsh session — so keying the reservation off it alone
        // meant the band appeared the moment the shell's first report landed, and
        // flipping it regrids and sends `SIGWINCH`. Measured: 27 rows before, 25 after,
        // and the dock visibly jumping at every startup. Whether a report is coming is
        // known at spawn, so ask that instead.
        let has_dock =
            self.dock_startup.reserves_dock() || self.session.as_ref().is_some_and(dock_can_render);
        Chrome {
            dock: (has_dock && !self.inline_agent_dock.releases_dock() && !alt)
                || self.session_dead(),
            alt,
        }
    }

    /// Where §4's chrome bands sit, in points, for pass 0 to composite.
    ///
    /// These are drawn by the substrate rather than as blended quads because the blend
    /// unit works in linear light and the handoff's alphas were authored in sRGB — see
    /// `chromeOver` in `substrate.metal`. The Rust side's job is only to say where.
    pub(super) fn chrome_bands(&self) -> crate::substrate::ChromeBands {
        let scale = self.layout.scale;
        let to_pt = |v: f64| (v / scale) as f32;
        let off = f32::MAX;

        // The status bar gives its band back to the grid on the alternate screen.
        let status_top = if self.alt_screen() {
            off
        } else {
            to_pt(self.layout.status_bar_band().0)
        };
        // The dock hairline exists only while the dock is the input surface.
        let dock_rule_y = if self.dock_geometry.is_some() {
            to_pt(self.layout.card_band().0)
        } else {
            off
        };

        crate::substrate::ChromeBands {
            titlebar_height: to_pt(self.layout.chrome_top.round()),
            dock_rule_y,
            status_top,
            // 0.5 pt, floored at one device pixel — the same rule every other hairline
            // in this window is snapped with.
            hairline: to_pt((0.5 * scale).max(1.0)),
        }
    }

    pub(super) fn dock_metrics(&self) -> crate::elements::kit::Metrics {
        // T supplies the real grid cell; U enters only through geometry scale. The body
        // face itself is therefore never zoomed with the surrounding chrome.
        crate::elements::kit::Metrics::new(
            self.layout.scale * self.layout.ui_scale,
            self.layout.cell_w,
            self.layout.cell_h,
        )
        .with_device_scale(self.layout.scale)
    }
}
