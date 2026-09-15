//! Pure, retained geometry for the window tab strip.
//!
//! This module deliberately knows neither AppKit nor terminal sessions.  The shell owns
//! stable custom-tab identity and turns its current snapshot into [`TabInput`] values; the
//! renderer, pointer router, and accessibility adapter then all consume this one layout.

/// Header-band height in UI-scaled points. With a 34 pt tab this leaves 11 pt above the
/// capsule: half the original 22 pt air while preserving a generous hit target.
pub const BAND_HEIGHT: f64 = 45.0;
/// Bottom-aligned tab height in UI-scaled points.
pub const TAB_HEIGHT: f64 = 34.0;
/// Horizontal padding on each side of a tab in UI-scaled points.
pub const TAB_PADDING: f64 = 20.0;
/// Space between adjacent tabs in UI-scaled points.
pub const TAB_GAP: f64 = 2.0;
/// Smallest tab width in UI-scaled points.
pub const MIN_TAB_WIDTH: f64 = 96.0;
/// Largest tab width in UI-scaled points.
pub const MAX_TAB_WIDTH: f64 = 260.0;
/// Uniform hit target for each pinned tab action in UI-scaled points.
pub const ACTION_SIZE: f64 = 34.0;
/// Optical gap from the last tab to the action group.
pub const ACTION_LEADING_GAP: f64 = 8.0;
/// Gap between adjacent action buttons.
pub const ACTION_GAP: f64 = 4.0;
/// Smallest remaining draggable area in UI-scaled points.
pub const MIN_DRAG_WIDTH: f64 = 20.0;
/// Width of each overflow fade in UI-scaled points.
pub const FADE_WIDTH: f64 = 26.0;
/// Clearance used when keyboard selection scrolls a tab into view.
pub const VISIBILITY_CLEARANCE: f64 = FADE_WIDTH;

/// A point-space rectangle. Edges are half-open for hit testing, avoiding ambiguity at a
/// shared tab boundary.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    #[must_use]
    pub fn contains(self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    #[must_use]
    pub fn right(self) -> f64 {
        self.x + self.width
    }

    #[must_use]
    pub fn bottom(self) -> f64 {
        self.y + self.height
    }
}

/// Measured text supplied by the caller. Widths are points at the current UI scale; this
/// type intentionally does not hold strings, so rebuilding geometry performs no text work.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TabInput {
    pub label_width: f64,
    pub subtitle_width: f64,
    pub has_dot: bool,
    /// Stable space for an on-demand trailing control. It contributes to tab width even
    /// while the control is invisible, so hover never reflows or truncates the label.
    pub trailing_reserved_width: f64,
}

/// Window measurements and strip reservations supplied by the shell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutInput {
    pub window_width: f64,
    pub ui_scale: f64,
    pub backing_scale: f64,
    /// Space reserved before the strip, e.g. for traffic lights.
    pub leading_reserved_width: f64,
    /// Space reserved after the drag region, e.g. for window-level controls.
    pub trailing_reserved_width: f64,
}

impl Default for LayoutInput {
    fn default() -> Self {
        Self {
            window_width: 800.0,
            ui_scale: 1.0,
            backing_scale: 2.0,
            leading_reserved_width: 0.0,
            trailing_reserved_width: 0.0,
        }
    }
}

/// How an individual tab's available width was apportioned.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TabPresentation {
    pub subtitle_visible: bool,
    pub label_clipped: bool,
    pub label_available_width: f64,
}

/// Precomputed geometry for one tab. `content_x` is stable across scrolling; `rect` is the
/// exact draw/hit/accessibility rectangle for the current scroll offset.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TabGeometry {
    pub content_x: f64,
    pub rect: Rect,
    pub presentation: TabPresentation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabHit {
    Tab(usize),
    Plus,
    Overview,
    DragRegion,
    None,
}

/// A drop slot between tabs. `index` is the index at which the dragged tab is inserted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Insertion {
    pub index: usize,
    pub x: f64,
}

/// Stable viewport position for the first tab intersecting the strip. The shell pairs
/// `index` with its `TabId` before a model update; `offset` keeps that tab's leading edge
/// at the same point even when an earlier title changes width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollAnchor {
    pub index: usize,
    pub offset: f64,
}

/// Retained, allocation-free-after-rebuild tab strip geometry.
#[derive(Debug, Default)]
pub struct TabLayout {
    band_rect: Rect,
    strip_rect: Rect,
    plus_rect: Rect,
    overview_rect: Rect,
    drag_rect: Rect,
    left_fade: Rect,
    right_fade: Rect,
    hairline_y: f64,
    scale: f64,
    ui_scale: f64,
    tab_height: f64,
    scroll_offset: f64,
    max_scroll: f64,
    content_width: f64,
    tabs: Vec<TabGeometry>,
}

impl TabLayout {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Rebuilds all retained tab rectangles. Capacity is retained between calls.
    pub fn rebuild(&mut self, input: LayoutInput, tabs: &[TabInput], scroll_offset: f64) {
        let u = positive_or(input.ui_scale, 1.0);
        self.ui_scale = u;
        self.scale = positive_or(input.backing_scale, 1.0);
        let width = non_negative(input.window_width);
        let leading = non_negative(input.leading_reserved_width).min(width);
        let trailing = non_negative(input.trailing_reserved_width).min((width - leading).max(0.0));
        let band_height = device_round(BAND_HEIGHT * u, self.scale);
        self.tab_height = device_round(TAB_HEIGHT * u, self.scale).min(band_height);
        self.band_rect = Rect {
            x: 0.0,
            y: 0.0,
            width,
            height: band_height,
        };

        self.tabs.clear();
        // `Vec::reserve` takes an *additional relative to len* request. The vector is
        // empty after `clear`, so reserve the complete rebuild population: subtracting
        // capacity here can reserve too little and grow again in the push loop.
        self.tabs.reserve(tabs.len());
        let mut x = 0.0;
        for tab in tabs {
            let (width, presentation) = tab_width(*tab, u, self.scale);
            self.tabs.push(TabGeometry {
                content_x: x,
                rect: Rect {
                    x: 0.0,
                    y: self.strip_rect.y,
                    width,
                    height: self.tab_height,
                },
                presentation,
            });
            x += width + TAB_GAP * u;
        }
        self.content_width = if tabs.is_empty() {
            0.0
        } else {
            x - TAB_GAP * u
        };

        let plus_width = device_round(ACTION_SIZE * u, self.scale);
        let overview_width = device_round(ACTION_SIZE * u, self.scale);
        let min_drag = device_round(MIN_DRAG_WIDTH * u, self.scale);
        let leading_control_gap = device_round(ACTION_LEADING_GAP * u, self.scale);
        let action_gap = device_round(ACTION_GAP * u, self.scale);
        let max_strip = width * 0.76;
        let remaining_without_overview =
            (width - leading - trailing - leading_control_gap - plus_width - min_drag).max(0.0);
        let initially_overflows = self.content_width > max_strip.min(remaining_without_overview);
        let overview_reserved = if initially_overflows {
            overview_width + action_gap
        } else {
            0.0
        };
        let remaining = (remaining_without_overview - overview_reserved).max(0.0);
        // The plus sits adjacent to the actual tabs until overflow starts; it never
        // floats at the far edge of an otherwise empty 76%-wide strip.
        let strip_width = self.content_width.min(max_strip.min(remaining));
        self.strip_rect = Rect {
            x: leading,
            y: band_height - self.tab_height,
            width: strip_width,
            height: self.tab_height,
        };
        self.plus_rect = Rect {
            x: self.strip_rect.right() + leading_control_gap,
            y: self.strip_rect.y,
            width: plus_width,
            height: self.tab_height,
        };
        self.overview_rect = Rect {
            x: self.plus_rect.right() + if initially_overflows { action_gap } else { 0.0 },
            y: self.strip_rect.y,
            width: if initially_overflows {
                overview_width
            } else {
                0.0
            },
            height: if initially_overflows {
                self.tab_height
            } else {
                0.0
            },
        };
        self.drag_rect = Rect {
            x: self.overview_rect.right(),
            y: 0.0,
            width: (width - trailing - self.overview_rect.right()).max(0.0),
            height: band_height,
        };
        self.hairline_y = band_height - 1.0 / self.scale;
        self.max_scroll = if self.content_width > strip_width {
            self.content_width - strip_width
        } else {
            0.0
        };
        self.scroll_offset = scroll_offset.clamp(0.0, self.max_scroll);
        let fade = if self.max_scroll > 0.0 {
            (FADE_WIDTH * u).min(strip_width / 2.0)
        } else {
            0.0
        };
        self.left_fade = Rect {
            x: self.strip_rect.x,
            y: self.strip_rect.y,
            width: if self.scroll_offset > 0.0 { fade } else { 0.0 },
            height: self.tab_height,
        };
        self.right_fade = Rect {
            x: self.strip_rect.right() - fade,
            y: self.strip_rect.y,
            width: if self.scroll_offset < self.max_scroll {
                fade
            } else {
                0.0
            },
            height: self.tab_height,
        };
        self.refresh_rects();
    }

    #[must_use]
    pub fn band_rect(&self) -> Rect {
        self.band_rect
    }
    #[must_use]
    pub fn strip_rect(&self) -> Rect {
        self.strip_rect
    }
    #[must_use]
    pub fn plus_rect(&self) -> Rect {
        self.plus_rect
    }
    #[must_use]
    pub fn overview_rect(&self) -> Rect {
        self.overview_rect
    }
    #[must_use]
    pub fn drag_rect(&self) -> Rect {
        self.drag_rect
    }
    #[must_use]
    pub fn left_fade(&self) -> Rect {
        self.left_fade
    }
    #[must_use]
    pub fn right_fade(&self) -> Rect {
        self.right_fade
    }
    #[must_use]
    pub fn hairline_y(&self) -> f64 {
        self.hairline_y
    }
    #[must_use]
    pub fn scroll_offset(&self) -> f64 {
        self.scroll_offset
    }
    #[must_use]
    pub fn max_scroll(&self) -> f64 {
        self.max_scroll
    }
    #[must_use]
    pub fn content_width(&self) -> f64 {
        self.content_width
    }
    #[must_use]
    pub fn has_overflow(&self) -> bool {
        self.content_width > self.strip_rect.width
    }
    #[must_use]
    pub fn tabs(&self) -> &[TabGeometry] {
        &self.tabs
    }

    /// Changes scroll in place and updates existing rectangles without allocation.
    pub fn set_scroll_offset(&mut self, offset: f64) -> bool {
        let next = non_negative(offset).min(self.max_scroll);
        if next == self.scroll_offset {
            return false;
        }
        self.scroll_offset = next;
        self.refresh_rects();
        true
    }

    /// Scrolls the requested tab minimally into the unfaded interior of the strip.
    pub fn scroll_to_visible(&mut self, index: usize) -> bool {
        let Some(tab) = self.tabs.get(index).copied() else {
            return false;
        };
        let clearance = VISIBILITY_CLEARANCE * self.ui_scale;
        let left = self.strip_rect.x + clearance;
        let right = self.strip_rect.right() - clearance;
        let tab_left = self.strip_rect.x + tab.content_x - self.scroll_offset;
        let tab_right = tab_left + tab.rect.width;
        let target = if tab.rect.width >= (right - left).max(0.0) {
            // A tab wider than the unfaded viewport cannot satisfy both edges. Pin its
            // leading edge deterministically instead of alternating left/right on every
            // layout pass.
            self.scroll_offset + (tab_left - left)
        } else if tab_left < left {
            self.scroll_offset - (left - tab_left)
        } else if tab_right > right {
            self.scroll_offset + (tab_right - right)
        } else {
            return false;
        };
        self.set_scroll_offset(target)
    }

    #[must_use]
    pub fn scroll_anchor(&self) -> Option<ScrollAnchor> {
        let strip = self.strip_rect;
        let (index, tab) = self
            .tabs
            .iter()
            .enumerate()
            .find(|(_, tab)| tab.rect.right() > strip.x)?;
        Some(ScrollAnchor {
            index,
            offset: tab.rect.x - strip.x,
        })
    }

    /// Restores a captured stable tab to its previous viewport-relative leading edge.
    pub fn restore_scroll_anchor(&mut self, index: usize, offset: f64) -> bool {
        let Some(tab) = self.tabs.get(index) else {
            return false;
        };
        self.set_scroll_offset(tab.content_x - offset)
    }

    #[must_use]
    pub fn hit_test(&self, x: f64, y: f64) -> TabHit {
        if self.plus_rect.contains(x, y) {
            return TabHit::Plus;
        }
        if self.overview_rect.contains(x, y) {
            return TabHit::Overview;
        }
        for (index, tab) in self.tabs.iter().enumerate() {
            if tab.rect.contains(x, y) && self.strip_rect.contains(x, y) {
                return TabHit::Tab(index);
            }
        }
        if self.drag_rect.contains(x, y) {
            TabHit::DragRegion
        } else {
            TabHit::None
        }
    }

    /// Finds the nearest insertion slot in the visible strip. The pinned plus button and
    /// fades are not drop targets.
    #[must_use]
    pub fn insertion_at(&self, x: f64, y: f64) -> Option<Insertion> {
        if !self.strip_rect.contains(x, y)
            || self.left_fade.contains(x, y)
            || self.right_fade.contains(x, y)
        {
            return None;
        }
        for (index, tab) in self.tabs.iter().enumerate() {
            let midpoint = tab.rect.x + tab.rect.width / 2.0;
            if x < midpoint {
                return Some(Insertion {
                    index,
                    x: tab.rect.x,
                });
            }
        }
        Some(Insertion {
            index: self.tabs.len(),
            x: self.strip_rect.right(),
        })
    }

    fn refresh_rects(&mut self) {
        for tab in &mut self.tabs {
            tab.rect.x = self.strip_rect.x + tab.content_x - self.scroll_offset;
            tab.rect.y = self.strip_rect.y;
            tab.rect.height = self.tab_height;
        }
        let fade = if self.max_scroll > 0.0 {
            (FADE_WIDTH * self.ui_scale).min(self.strip_rect.width / 2.0)
        } else {
            0.0
        };
        self.left_fade.x = self.strip_rect.x;
        self.left_fade.width = if self.scroll_offset > 0.0 { fade } else { 0.0 };
        self.right_fade.x = self.strip_rect.right() - fade;
        self.right_fade.width = if self.scroll_offset < self.max_scroll {
            fade
        } else {
            0.0
        };
    }
}

fn tab_width(tab: TabInput, u: f64, scale: f64) -> (f64, TabPresentation) {
    const DOT_WIDTH: f64 = 5.0;
    const DOT_GAP: f64 = 10.0;
    const SUBTITLE_GAP: f64 = 10.0;
    let label = non_negative(tab.label_width);
    let subtitle = non_negative(tab.subtitle_width);
    let dot = if tab.has_dot {
        (DOT_WIDTH + DOT_GAP) * u
    } else {
        0.0
    };
    let trailing = non_negative(tab.trailing_reserved_width);
    let padding = 2.0 * TAB_PADDING * u;
    let subtitle_total = if subtitle > 0.0 {
        subtitle + SUBTITLE_GAP * u
    } else {
        0.0
    };
    let wanted = label + subtitle_total + dot + trailing + padding;
    let width = device_round(wanted.clamp(MIN_TAB_WIDTH * u, MAX_TAB_WIDTH * u), scale);
    let available = (width - padding - dot - trailing).max(0.0);
    // Subtitle is all-or-nothing. It is removed before reducing the label's available run.
    let subtitle_visible = subtitle > 0.0 && label + subtitle_total <= available;
    let label_available_width = if subtitle_visible {
        available - subtitle_total
    } else {
        available
    };
    (
        width,
        TabPresentation {
            subtitle_visible,
            label_clipped: label > label_available_width,
            label_available_width,
        },
    )
}

fn device_round(points: f64, scale: f64) -> f64 {
    (points * scale).round() / scale
}
fn non_negative(value: f64) -> f64 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}
fn positive_or(value: f64, fallback: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        fallback
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(width: f64, u: f64, scale: f64) -> LayoutInput {
        LayoutInput {
            window_width: width,
            ui_scale: u,
            backing_scale: scale,
            leading_reserved_width: 80.0,
            trailing_reserved_width: 0.0,
        }
    }
    fn tabs(count: usize) -> Vec<TabInput> {
        vec![
            TabInput {
                label_width: 72.0,
                subtitle_width: 0.0,
                has_dot: false,
                trailing_reserved_width: 0.0,
            };
            count
        ]
    }

    #[test]
    fn rounds_band_tab_and_hairline_on_every_supported_scale() {
        for u in [0.9, 1.0, 1.15, 1.3] {
            for backing in [1.0, 2.0] {
                let mut layout = TabLayout::new();
                layout.rebuild(input(900.0, u, backing), &tabs(1), 0.0);
                assert_eq!(
                    layout.band_rect().height * backing,
                    (BAND_HEIGHT * u * backing).round()
                );
                assert_eq!(
                    layout.tabs()[0].rect.height * backing,
                    (TAB_HEIGHT * u * backing).round()
                );
                assert_eq!(
                    (layout.band_rect().bottom() - layout.hairline_y()) * backing,
                    1.0
                );
            }
        }
    }

    #[test]
    fn one_two_twelve_twenty_and_fifty_tabs_retain_expected_overflow() {
        for count in [1, 2, 12, 20, 50] {
            let mut layout = TabLayout::new();
            layout.rebuild(input(800.0, 1.0, 2.0), &tabs(count), 0.0);
            assert_eq!(layout.tabs().len(), count);
            assert!(layout.plus_rect().right() <= 800.0 - MIN_DRAG_WIDTH);
            if count >= 12 {
                assert!(layout.max_scroll() > 0.0);
            } else {
                assert_eq!(layout.max_scroll(), 0.0);
            }
        }
    }

    #[test]
    fn plus_is_pinned_and_fades_never_cover_it() {
        let mut layout = TabLayout::new();
        layout.rebuild(input(800.0, 1.0, 2.0), &tabs(20), 0.0);
        let plus = layout.plus_rect();
        assert_eq!(plus.x, layout.strip_rect().right() + ACTION_LEADING_GAP);
        assert_eq!(plus.y, layout.tabs()[0].rect.y);
        assert_eq!(plus.height, layout.tabs()[0].rect.height);
        assert_eq!(layout.overview_rect().x, plus.right() + ACTION_GAP);
        assert_eq!(layout.overview_rect().width, ACTION_SIZE);
        assert_eq!(layout.overview_rect().height, plus.height);
        assert!(layout.has_overflow());
        assert_eq!(layout.strip_rect().width, 800.0 * 0.76);
        assert!(layout.right_fade().right() <= plus.x);
        assert_eq!(layout.hit_test(plus.x + 1.0, plus.y + 1.0), TabHit::Plus);
        let overview = layout.overview_rect();
        assert_eq!(
            layout.hit_test(overview.x + 1.0, overview.y + 1.0),
            TabHit::Overview
        );
        assert!(layout.insertion_at(plus.x + 1.0, plus.y + 1.0).is_none());
        assert_eq!(layout.left_fade().width, 0.0);
    }

    #[test]
    fn trailing_window_control_keeps_its_hit_target_outside_tabs_and_drag_region() {
        let mut layout = TabLayout::new();
        let mut input = input(400.0, 1.0, 2.0);
        input.trailing_reserved_width = 52.0;
        layout.rebuild(input, &tabs(20), 0.0);
        assert!(layout.plus_rect().right() <= 400.0 - 52.0 - MIN_DRAG_WIDTH);
        assert!(layout.overview_rect().right() <= 400.0 - 52.0 - MIN_DRAG_WIDTH);
        assert!(layout.drag_rect().right() <= 400.0 - 52.0);
    }

    #[test]
    fn plus_follows_short_content_instead_of_the_strip_cap() {
        let mut layout = TabLayout::new();
        layout.rebuild(input(800.0, 1.0, 2.0), &tabs(2), 0.0);
        assert!(!layout.has_overflow());
        assert_eq!(layout.max_scroll(), 0.0);
        assert_eq!(layout.strip_rect().width, layout.content_width());
        assert_eq!(
            layout.plus_rect().x,
            80.0 + layout.content_width() + ACTION_LEADING_GAP
        );
        assert_eq!(layout.left_fade().width, 0.0);
        assert_eq!(layout.right_fade().width, 0.0);
        assert_eq!(layout.overview_rect().width, 0.0);
    }

    #[test]
    fn an_oversized_selected_tab_has_one_stable_visible_alignment() {
        let mut layout = TabLayout::new();
        let mut narrow = input(240.0, 1.3, 2.0);
        narrow.leading_reserved_width = 78.0;
        layout.rebuild(
            narrow,
            &[TabInput {
                label_width: 1_000.0,
                subtitle_width: 0.0,
                has_dot: false,
                trailing_reserved_width: 36.0,
            }],
            50.0,
        );
        let _ = layout.scroll_to_visible(0);
        let settled = layout.scroll_offset();
        assert!(!layout.scroll_to_visible(0));
        assert_eq!(layout.scroll_offset(), settled);
    }

    #[test]
    fn absent_dot_does_not_reserve_width_and_subtitle_drops_before_label_clips() {
        let mut without = TabLayout::new();
        let mut with = TabLayout::new();
        without.rebuild(
            input(500.0, 1.0, 2.0),
            &[TabInput {
                label_width: 80.0,
                subtitle_width: 0.0,
                has_dot: false,
                trailing_reserved_width: 0.0,
            }],
            0.0,
        );
        with.rebuild(
            input(500.0, 1.0, 2.0),
            &[TabInput {
                label_width: 80.0,
                subtitle_width: 0.0,
                has_dot: true,
                trailing_reserved_width: 0.0,
            }],
            0.0,
        );
        assert!(with.tabs()[0].rect.width > without.tabs()[0].rect.width);
        let tab = TabInput {
            label_width: 240.0,
            subtitle_width: 100.0,
            has_dot: false,
            trailing_reserved_width: 0.0,
        };
        without.rebuild(input(500.0, 1.0, 2.0), &[tab], 0.0);
        let presentation = without.tabs()[0].presentation;
        assert!(!presentation.subtitle_visible);
        assert!(presentation.label_clipped);
    }

    #[test]
    fn trailing_hover_control_expands_the_tab_without_taking_label_width() {
        let label = 120.0;
        let mut plain = TabLayout::new();
        let mut with_close = TabLayout::new();
        let base = TabInput {
            label_width: label,
            subtitle_width: 0.0,
            has_dot: false,
            trailing_reserved_width: 0.0,
        };
        plain.rebuild(input(600.0, 1.0, 2.0), &[base], 0.0);
        with_close.rebuild(
            input(600.0, 1.0, 2.0),
            &[TabInput {
                trailing_reserved_width: 28.0,
                ..base
            }],
            0.0,
        );
        assert_eq!(
            with_close.tabs()[0].rect.width - plain.tabs()[0].rect.width,
            28.0
        );
        assert_eq!(
            with_close.tabs()[0].presentation.label_available_width,
            plain.tabs()[0].presentation.label_available_width
        );
        assert!(!with_close.tabs()[0].presentation.label_clipped);
    }

    #[test]
    fn hit_and_insertion_use_exact_current_rectangles() {
        let mut layout = TabLayout::new();
        layout.rebuild(input(800.0, 1.0, 2.0), &tabs(3), 0.0);
        let first = layout.tabs()[0].rect;
        assert_eq!(layout.hit_test(first.x, first.y + 1.0), TabHit::Tab(0));
        let second = layout.tabs()[1].rect;
        assert_eq!(layout.hit_test(second.x, second.y + 1.0), TabHit::Tab(1));
        assert_eq!(
            layout
                .insertion_at(layout.left_fade().right() + 1.0, first.y + 1.0)
                .unwrap()
                .index,
            0
        );
        assert_eq!(
            layout
                .insertion_at(first.right() - 1.0, first.y + 1.0)
                .unwrap()
                .index,
            1
        );
    }

    #[test]
    fn scrolling_is_clamped_and_makes_offscreen_tab_visible() {
        let mut layout = TabLayout::new();
        layout.rebuild(input(800.0, 1.0, 2.0), &tabs(20), -20.0);
        assert_eq!(layout.scroll_offset(), 0.0);
        assert!(layout.scroll_to_visible(19));
        assert!(layout.scroll_offset() > 0.0 && layout.scroll_offset() <= layout.max_scroll());
        let last = layout.tabs()[19].rect;
        assert!(last.right() <= layout.strip_rect().right() + 0.001);
        assert!(layout.left_fade().width > 0.0);
        assert_eq!(layout.right_fade().width, 0.0);
        assert!(layout.set_scroll_offset(f64::INFINITY));
        assert_eq!(layout.scroll_offset(), 0.0);
        assert_eq!(layout.left_fade().width, 0.0);
        assert!(layout.right_fade().width > 0.0);
    }

    #[test]
    fn fifty_tab_overflow_advertises_only_directions_with_hidden_content() {
        let mut layout = TabLayout::new();
        layout.rebuild(input(800.0, 1.0, 2.0), &tabs(50), 0.0);
        assert_eq!(layout.left_fade().width, 0.0);
        assert!(layout.right_fade().width > 0.0);

        assert!(layout.set_scroll_offset(layout.max_scroll() / 2.0));
        assert!(layout.left_fade().width > 0.0);
        assert!(layout.right_fade().width > 0.0);

        assert!(layout.set_scroll_offset(layout.max_scroll()));
        assert!(layout.left_fade().width > 0.0);
        assert_eq!(layout.right_fade().width, 0.0);
    }

    #[test]
    fn title_width_changes_before_the_viewport_preserve_the_visible_anchor() {
        let mut layout = TabLayout::new();
        let mut labels = tabs(50);
        layout.rebuild(input(800.0, 1.0, 2.0), &labels, 0.0);
        assert!(layout.scroll_to_visible(39));
        let anchor = layout.scroll_anchor().expect("visible anchor");

        labels[0].label_width = 240.0;
        let previous_offset = layout.scroll_offset();
        layout.rebuild(input(800.0, 1.0, 2.0), &labels, previous_offset);
        assert!(layout.restore_scroll_anchor(anchor.index, anchor.offset));

        let restored = layout.scroll_anchor().expect("restored anchor");
        assert_eq!(restored.index, anchor.index);
        assert!((restored.offset - anchor.offset).abs() < 0.001);
    }
}
