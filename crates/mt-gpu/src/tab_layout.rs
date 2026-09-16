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
pub const TAB_STATUS_DOT_WIDTH: f64 = 5.0;
pub const TAB_STATUS_DOT_GAP: f64 = 10.0;
/// Space between adjacent tabs in UI-scaled points.
pub const TAB_GAP: f64 = 3.0;
/// Smallest ordinary tab width before horizontal scrolling begins.
pub const MIN_TAB_WIDTH: f64 = 120.0;
/// Preferred width; spare header room stays draggable instead of stretching tabs.
pub const MAX_TAB_WIDTH: f64 = 180.0;
/// Uniform hit target for each pinned tab action in UI-scaled points.
pub const ACTION_SIZE: f64 = 34.0;
/// Gap from the visible tab strip to the New Tab hit target.
pub const TAB_ACTION_GAP: f64 = 4.0;
/// Gap between the New Tab and overflow-chevron hit targets.
pub const ACTION_GAP: f64 = 0.0;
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
    /// Actual host-view height in points. `None` keeps the standard visible-strip band.
    /// The shell supplies this when a clean single-session header uses a shorter band, so
    /// drawing, hit testing, accessibility and drag previews share the view's real bounds.
    pub band_height: Option<f64>,
    /// Space reserved before the strip, e.g. for traffic lights.
    pub leading_reserved_width: f64,
    /// Space reserved after the drag region, e.g. for window-level controls.
    pub trailing_reserved_width: f64,
    /// False for the default one-session clean header. Session state stays outside this
    /// presentation-only layout and can reappear without reconstruction.
    pub show_tabs: bool,
    /// Temporary external width held during a repeated pointer-close series. `None`
    /// selects the ordinary adaptive 180-to-120 policy.
    pub fixed_tab_width: Option<f64>,
}

impl Default for LayoutInput {
    fn default() -> Self {
        Self {
            window_width: 800.0,
            ui_scale: 1.0,
            backing_scale: 2.0,
            band_height: None,
            leading_reserved_width: 0.0,
            trailing_reserved_width: 0.0,
            show_tabs: true,
            fixed_tab_width: None,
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
        let band_height = input
            .band_height
            .filter(|height| height.is_finite() && *height >= 0.0)
            .map_or_else(
                || device_round(BAND_HEIGHT * u, self.scale),
                |height| device_round(height, self.scale),
            );
        self.tab_height = device_round(TAB_HEIGHT * u, self.scale).min(band_height);
        self.band_rect = Rect {
            x: 0.0,
            y: 0.0,
            width,
            height: band_height,
        };

        let show_tabs = input.show_tabs && !tabs.is_empty();
        let plus_width = if show_tabs {
            device_round(ACTION_SIZE * u, self.scale)
        } else {
            0.0
        };
        let tab_action_gap = device_round(TAB_ACTION_GAP * u, self.scale);
        let action_gap = device_round(ACTION_GAP * u, self.scale);
        // Overflow is decided against the viewport with no chevron reservation. This is
        // a single deterministic pixel-space test: the chevron can never make itself
        // necessary, and backing-scale rounding cannot oscillate around the boundary.
        let action_right = (width - trailing).max(leading);
        let actions_without_overview = if show_tabs { plus_width } else { 0.0 };
        let available_without_overview = device_round(
            (action_right - leading - actions_without_overview - tab_action_gap).max(0.0),
            self.scale,
        );
        let minimum_content_px = minimum_tab_content_px(tabs.len(), u, self.scale);
        let available_without_overview_px =
            (available_without_overview * self.scale).round().max(0.0) as i64;
        // Pointer-close may freeze survivor widths so repeated clicks keep targeting the
        // same close button, but overflow must always follow the current tab population.
        // Otherwise the chevron and pinned New Tab control can outlive the overflow they
        // represent until an unrelated pointer or window event ends the close series.
        let overview_visible = show_tabs && minimum_content_px > available_without_overview_px;
        let overview_width = if overview_visible { plus_width } else { 0.0 };
        let action_group_width = actions_without_overview
            + if overview_visible {
                overview_width + action_gap
            } else {
                0.0
            };
        let available = device_round(
            (action_right - leading - action_group_width - tab_action_gap).max(0.0),
            self.scale,
        );
        let visible_tabs = if show_tabs { tabs } else { &[] };

        self.tabs.clear();
        // `Vec::reserve` takes an additional count relative to len. `clear` leaves len=0,
        // so requesting the full population retains capacity across create/close bursts.
        self.tabs.reserve(visible_tabs.len());
        let widths = EqualTabWidths::new(
            visible_tabs.len(),
            available,
            u,
            self.scale,
            input.fixed_tab_width,
        );
        let gap = device_round(TAB_GAP * u, self.scale);
        let mut x = 0.0;
        for (index, tab) in visible_tabs.iter().enumerate() {
            let tab_width = widths.at(index);
            self.tabs.push(TabGeometry {
                content_x: x,
                rect: Rect {
                    x: 0.0,
                    y: band_height - self.tab_height,
                    width: tab_width,
                    height: self.tab_height,
                },
                presentation: tab_presentation(*tab, tab_width, u),
            });
            x += tab_width + gap;
        }
        self.content_width = if visible_tabs.is_empty() {
            0.0
        } else {
            device_round(x - gap, self.scale)
        };
        // Overflow consumes the full viewport. When all tabs fit at their preferred width,
        // collapse the visible strip to its content so New Tab stays four points from the
        // last tab and the remaining interval before Settings stays draggable.
        let strip_width = if !show_tabs {
            0.0
        } else if overview_visible {
            available
        } else {
            self.content_width.min(available)
        };
        self.strip_rect = Rect {
            x: leading,
            y: band_height - self.tab_height,
            width: strip_width,
            height: self.tab_height,
        };
        let pinned_plus_x = (action_right - action_group_width).max(leading);
        let plus_x = if overview_visible {
            pinned_plus_x
        } else {
            self.strip_rect.right() + tab_action_gap
        };
        self.plus_rect = Rect {
            x: plus_x,
            y: self.strip_rect.y,
            width: plus_width,
            height: if show_tabs { self.tab_height } else { 0.0 },
        };
        self.overview_rect = Rect {
            x: self.plus_rect.right() + action_gap,
            y: self.strip_rect.y,
            width: overview_width,
            height: if overview_visible {
                self.tab_height
            } else {
                0.0
            },
        };
        self.drag_rect = Rect {
            x: self.strip_rect.x + self.content_width.min(self.strip_rect.width),
            y: 0.0,
            // Controls are tested first, so this bounding drag interval can cover both
            // free spaces around a sparse action group without stealing either button.
            width: (action_right
                - (self.strip_rect.x + self.content_width.min(self.strip_rect.width)))
            .max(0.0),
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
        self.max_scroll > 0.0
    }
    #[must_use]
    pub fn tabs(&self) -> &[TabGeometry] {
        &self.tabs
    }

    /// Refreshes content presentation inside one stable external tab rectangle.
    /// Title/status changes use this path so neighbours, scroll offset and hit targets
    /// never move merely because an OSC title became longer.
    pub fn update_tab_input(&mut self, index: usize, input: TabInput) -> bool {
        let Some(tab) = self.tabs.get_mut(index) else {
            return false;
        };
        let next = tab_presentation(input, tab.rect.width, self.ui_scale);
        if next == tab.presentation {
            return false;
        }
        tab.presentation = next;
        true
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

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct EqualTabWidths {
    count: usize,
    base_px: i64,
    remainder_px: i64,
    scale: f64,
}

impl EqualTabWidths {
    fn new(count: usize, available: f64, u: f64, scale: f64, fixed_width: Option<f64>) -> Self {
        if count == 0 {
            return Self::default();
        }
        if let Some(width) = fixed_width.filter(|width| width.is_finite() && *width > 0.0) {
            return Self {
                count,
                base_px: (width * scale).round().max(1.0) as i64,
                remainder_px: 0,
                scale,
            };
        }
        let gap_px = (TAB_GAP * u * scale).round() as i64;
        let available_px = (non_negative(available) * scale).floor() as i64;
        let count_px = i64::try_from(count).unwrap_or(i64::MAX);
        let gap_count_px = i64::try_from(count.saturating_sub(1)).unwrap_or(i64::MAX);
        let gaps_px = gap_px.saturating_mul(gap_count_px);
        let budget_px = available_px.saturating_sub(gaps_px).max(0);
        let min_px = (MIN_TAB_WIDTH * u * scale).round().max(1.0) as i64;
        let preferred_px = (MAX_TAB_WIDTH * u * scale).round().max(min_px as f64) as i64;
        let base_px = (budget_px / count_px).clamp(min_px, preferred_px);
        let within_compression_band = budget_px >= min_px.saturating_mul(count_px)
            && budget_px <= preferred_px.saturating_mul(count_px);
        let remainder_px = if within_compression_band {
            budget_px.saturating_sub(base_px.saturating_mul(count_px))
        } else {
            0
        };
        Self {
            count,
            base_px,
            remainder_px,
            scale,
        }
    }

    fn at(self, index: usize) -> f64 {
        if index >= self.count || self.scale <= 0.0 {
            return 0.0;
        }
        let px = self.base_px + i64::from((index as i64) < self.remainder_px);
        px as f64 / self.scale
    }
}

fn tab_presentation(tab: TabInput, width: f64, u: f64) -> TabPresentation {
    const SUBTITLE_GAP: f64 = 10.0;
    let label = non_negative(tab.label_width);
    let subtitle = non_negative(tab.subtitle_width);
    let dot = if tab.has_dot {
        (TAB_STATUS_DOT_WIDTH + TAB_STATUS_DOT_GAP) * u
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
    let available = (width - padding - dot - trailing).max(0.0);
    // Subtitle is all-or-nothing. It is removed before reducing the label's available run.
    let subtitle_visible = subtitle > 0.0 && label + subtitle_total <= available;
    let label_available_width = if subtitle_visible {
        available - subtitle_total
    } else {
        available
    };
    TabPresentation {
        subtitle_visible,
        label_clipped: label > label_available_width,
        label_available_width,
    }
}

fn device_round(points: f64, scale: f64) -> f64 {
    (points * scale).round() / scale
}

fn minimum_tab_content_px(count: usize, u: f64, scale: f64) -> i64 {
    if count == 0 {
        return 0;
    }
    let min_px = (MIN_TAB_WIDTH * u * scale).round().max(1.0) as i64;
    let gap_px = (TAB_GAP * u * scale).round().max(0.0) as i64;
    let count_px = i64::try_from(count).unwrap_or(i64::MAX);
    let gap_count_px = i64::try_from(count.saturating_sub(1)).unwrap_or(i64::MAX);
    min_px
        .saturating_mul(count_px)
        .saturating_add(gap_px.saturating_mul(gap_count_px))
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
            band_height: None,
            leading_reserved_width: 80.0,
            trailing_reserved_width: 0.0,
            show_tabs: true,
            fixed_tab_width: None,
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

    fn input_for_available_tabs(available: f64, u: f64, scale: f64) -> LayoutInput {
        let leading = 80.0 * u;
        let available = available * u;
        // `available` is A0: the viewport before an overflow chevron is reserved.
        let controls = (ACTION_SIZE + TAB_ACTION_GAP) * u;
        LayoutInput {
            window_width: leading + available + controls,
            ui_scale: u,
            backing_scale: scale,
            band_height: None,
            leading_reserved_width: leading,
            trailing_reserved_width: 0.0,
            show_tabs: true,
            fixed_tab_width: None,
        }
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
    fn compact_host_height_bounds_transient_tab_actions_and_hairline() {
        for backing in [1.0, 2.0] {
            let mut compact = input(800.0, 1.0, backing);
            compact.band_height = Some(33.6);
            let mut layout = TabLayout::new();
            layout.rebuild(compact, &tabs(1), 0.0);

            let expected = (33.6 * backing).round() / backing;
            assert_eq!(layout.band_rect().height, expected);
            assert_eq!(layout.tabs()[0].rect.y, 0.0);
            assert_eq!(layout.tabs()[0].rect.height, expected);
            assert_eq!(layout.plus_rect().y, 0.0);
            assert_eq!(layout.plus_rect().height, expected);
            assert!(layout.tabs()[0].rect.bottom() <= expected);
            assert!(layout.plus_rect().bottom() <= expected);
            assert_eq!((expected - layout.hairline_y()) * backing, 1.0);
        }
    }

    #[test]
    fn one_two_twelve_twenty_and_fifty_tabs_retain_expected_overflow() {
        for count in [1, 2, 12, 20, 50] {
            let mut layout = TabLayout::new();
            layout.rebuild(input(800.0, 1.0, 2.0), &tabs(count), 0.0);
            assert_eq!(layout.tabs().len(), count);
            assert!(layout.plus_rect().right() <= 800.0);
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
        assert_eq!(plus.x, 800.0 - ACTION_SIZE * 2.0);
        assert_eq!(plus.y, layout.tabs()[0].rect.y);
        assert_eq!(plus.height, layout.tabs()[0].rect.height);
        assert_eq!(layout.overview_rect().x, plus.right() + ACTION_GAP);
        assert_eq!(layout.overview_rect().width, ACTION_SIZE);
        assert_eq!(layout.overview_rect().height, plus.height);
        assert!(layout.has_overflow());
        assert_eq!(layout.strip_rect().width, 648.0);
        assert_eq!(plus.x - layout.strip_rect().right(), TAB_ACTION_GAP);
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
        assert_eq!(layout.plus_rect().right(), layout.overview_rect().x);
        assert_eq!(layout.overview_rect().right(), 400.0 - 52.0);
        assert!(layout.drag_rect().right() <= 400.0 - 52.0);
    }

    #[test]
    fn sparse_tabs_keep_new_tab_adjacent_and_leave_trailing_drag_space() {
        let mut layout = TabLayout::new();
        layout.rebuild(input(800.0, 1.0, 2.0), &tabs(2), 0.0);
        assert!(!layout.has_overflow());
        assert_eq!(layout.max_scroll(), 0.0);
        assert_eq!(layout.strip_rect().width, layout.content_width());
        assert_eq!(
            layout.plus_rect().x,
            layout.strip_rect().right() + TAB_ACTION_GAP
        );
        assert_eq!(layout.drag_rect().x, 80.0 + layout.content_width());
        assert_eq!(layout.drag_rect().right(), 800.0);
        assert_eq!(layout.left_fade().width, 0.0);
        assert_eq!(layout.right_fade().width, 0.0);
        assert_eq!(layout.overview_rect().width, 0.0);
    }

    #[test]
    fn grouped_action_boundaries_have_four_zero_and_no_ambiguous_hit() {
        let mut layout = TabLayout::new();
        layout.rebuild(input(800.0, 1.0, 2.0), &tabs(20), 0.0);
        let strip = layout.strip_rect();
        let plus = layout.plus_rect();
        let overview = layout.overview_rect();
        let y = plus.y + plus.height / 2.0;

        assert_eq!(plus.x - strip.right(), 4.0);
        assert_eq!(overview.x - plus.right(), 0.0);
        assert_eq!(layout.hit_test(plus.right() - 0.001, y), TabHit::Plus);
        assert_eq!(layout.hit_test(plus.right(), y), TabHit::Overview);
        assert_eq!(layout.hit_test(overview.right(), y), TabHit::None);
    }

    #[test]
    fn clean_single_session_header_has_no_tab_or_invisible_action_targets() {
        let mut layout = TabLayout::new();
        let mut clean = input(800.0, 1.0, 2.0);
        clean.trailing_reserved_width = 44.0;
        clean.show_tabs = false;
        layout.rebuild(clean, &tabs(1), 0.0);
        assert!(layout.tabs().is_empty());
        assert_eq!(layout.plus_rect().width, 0.0);
        assert_eq!(layout.overview_rect().width, 0.0);
        assert_eq!(layout.content_width(), 0.0);
        assert_eq!(layout.max_scroll(), 0.0);
        assert_eq!(layout.drag_rect().x, 80.0);
        assert_eq!(layout.drag_rect().right(), 756.0);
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
        assert_eq!(with.tabs()[0].rect.width, without.tabs()[0].rect.width);
        assert_eq!(
            without.tabs()[0].presentation.label_available_width
                - with.tabs()[0].presentation.label_available_width,
            15.0
        );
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
    fn trailing_hover_control_keeps_width_stable_and_reserves_label_space() {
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
        assert_eq!(with_close.tabs()[0].rect.width, plain.tabs()[0].rect.width);
        assert_eq!(
            plain.tabs()[0].presentation.label_available_width
                - with_close.tabs()[0].presentation.label_available_width,
            28.0
        );
        assert!(with_close.tabs()[0].presentation.label_clipped);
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
    fn title_width_changes_do_not_move_tabs_or_the_visible_anchor() {
        let mut layout = TabLayout::new();
        let mut labels = tabs(50);
        layout.rebuild(input(800.0, 1.0, 2.0), &labels, 0.0);
        assert!(layout.scroll_to_visible(39));
        let anchor = layout.scroll_anchor().expect("visible anchor");

        labels[0].label_width = 240.0;
        let previous_offset = layout.scroll_offset();
        let previous_rects = layout.tabs().iter().map(|tab| tab.rect).collect::<Vec<_>>();
        layout.rebuild(input(800.0, 1.0, 2.0), &labels, previous_offset);
        assert!(!layout.restore_scroll_anchor(anchor.index, anchor.offset));

        let restored = layout.scroll_anchor().expect("restored anchor");
        assert_eq!(restored.index, anchor.index);
        assert!((restored.offset - anchor.offset).abs() < 0.001);
        assert_eq!(
            layout.tabs().iter().map(|tab| tab.rect).collect::<Vec<_>>(),
            previous_rects
        );
    }

    #[test]
    fn equal_widths_compress_from_180_to_120_before_overflow_at_a800() {
        for (count, expected_average, overflow) in [
            (3, 180.0, false),
            (4, 180.0, false),
            (5, 157.6, false),
            (6, 130.833_333_333, false),
            (7, 120.0, true),
        ] {
            let mut layout = TabLayout::new();
            layout.rebuild(input_for_available_tabs(800.0, 1.0, 2.0), &tabs(count), 0.0);
            let widths = layout
                .tabs()
                .iter()
                .map(|tab| tab.rect.width)
                .collect::<Vec<_>>();
            let average = widths.iter().sum::<f64>() / count as f64;
            assert!(
                (average - expected_average).abs() < 0.001,
                "{count}: {widths:?}"
            );
            assert!(
                widths
                    .windows(2)
                    .all(|pair| (pair[0] - pair[1]).abs() <= 0.5),
                "{count}: {widths:?}"
            );
            assert_eq!(layout.has_overflow(), overflow, "{count}: {widths:?}");
        }
    }

    #[test]
    fn one_or_two_tabs_keep_preferred_width_without_reserving_an_overview_slot() {
        for count in [1, 2] {
            let mut layout = TabLayout::new();
            layout.rebuild(input(1200.0, 1.0, 2.0), &tabs(count), 0.0);
            assert!(layout.tabs().iter().all(|tab| tab.rect.width == 180.0));
            assert_eq!(layout.overview_rect().width, 0.0);
            assert_eq!(layout.max_scroll(), 0.0);
        }
    }

    #[test]
    fn overview_visibility_follows_geometric_overflow_matrix() {
        let mut layout = TabLayout::new();

        let mut clean = input_for_available_tabs(180.0, 1.0, 2.0);
        clean.show_tabs = false;
        layout.rebuild(clean, &tabs(1), 0.0);
        assert_eq!(layout.tabs().len(), 0);
        assert_eq!(layout.plus_rect().width, 0.0);
        assert_eq!(layout.overview_rect().width, 0.0);

        let shown = input_for_available_tabs(180.0, 1.0, 2.0);
        layout.rebuild(shown, &tabs(1), 0.0);
        assert_eq!(layout.tabs()[0].rect.width, 180.0);
        assert_eq!(layout.plus_rect().width, ACTION_SIZE);
        assert_eq!(layout.overview_rect().width, 0.0);

        layout.rebuild(input_for_available_tabs(363.0, 1.0, 2.0), &tabs(2), 0.0);
        assert_eq!(layout.overview_rect().width, 0.0);
        assert!(!layout.has_overflow());

        layout.rebuild(input_for_available_tabs(119.5, 1.0, 2.0), &tabs(1), 0.0);
        assert_eq!(layout.overview_rect().width, ACTION_SIZE);
        assert!(layout.has_overflow());
    }

    #[test]
    fn overflow_boundary_uses_a0_without_chevron_and_cannot_self_latch() {
        let count = 6;
        let minimum = count as f64 * MIN_TAB_WIDTH + (count - 1) as f64 * TAB_GAP;
        let mut layout = TabLayout::new();
        layout.rebuild(
            input_for_available_tabs(minimum, 1.0, 2.0),
            &tabs(count),
            0.0,
        );
        assert_eq!(layout.overview_rect().width, 0.0);
        assert_eq!(layout.max_scroll(), 0.0);

        layout.rebuild(
            input_for_available_tabs(minimum - 0.5, 1.0, 2.0),
            &tabs(count),
            0.0,
        );
        assert_eq!(layout.overview_rect().width, ACTION_SIZE);
        assert!(layout.max_scroll() > 0.0);

        layout.rebuild(
            input_for_available_tabs(minimum, 1.0, 2.0),
            &tabs(count),
            layout.scroll_offset(),
        );
        assert_eq!(layout.overview_rect().width, 0.0);
        assert_eq!(layout.max_scroll(), 0.0);
        assert_eq!(layout.scroll_offset(), 0.0);
    }

    #[test]
    fn overview_stays_visible_at_both_scroll_edges_and_title_updates_do_not_toggle_it() {
        let mut layout = TabLayout::new();
        layout.rebuild(input_for_available_tabs(500.0, 1.0, 2.0), &tabs(8), 0.0);
        assert_eq!(layout.overview_rect().width, ACTION_SIZE);
        let overview = layout.overview_rect();
        assert!(layout.set_scroll_offset(layout.max_scroll() / 2.0));
        assert_eq!(layout.overview_rect(), overview);
        assert!(layout.set_scroll_offset(layout.max_scroll()));
        assert_eq!(layout.overview_rect(), overview);

        let before = layout.tabs().iter().map(|tab| tab.rect).collect::<Vec<_>>();
        assert!(layout.update_tab_input(
            0,
            TabInput {
                label_width: 2_000.0,
                ..TabInput::default()
            }
        ));
        assert_eq!(layout.overview_rect(), overview);
        assert_eq!(
            layout.tabs().iter().map(|tab| tab.rect).collect::<Vec<_>>(),
            before
        );
    }

    #[test]
    fn pointer_close_freeze_releases_overview_as_soon_as_survivors_fit() {
        let mut layout = TabLayout::new();
        layout.rebuild(input_for_available_tabs(500.0, 1.0, 2.0), &tabs(8), 0.0);
        assert_eq!(layout.overview_rect().width, ACTION_SIZE);

        let mut frozen = input_for_available_tabs(500.0, 1.0, 2.0);
        frozen.fixed_tab_width = Some(MIN_TAB_WIDTH);
        layout.rebuild(frozen, &tabs(3), 0.0);
        assert_eq!(layout.overview_rect().width, 0.0);
        assert_eq!(layout.max_scroll(), 0.0);
        assert!(
            layout
                .tabs()
                .iter()
                .all(|tab| tab.rect.width == MIN_TAB_WIDTH)
        );

        layout.rebuild(input_for_available_tabs(500.0, 1.0, 2.0), &tabs(3), 0.0);
        assert_eq!(layout.overview_rect().width, 0.0);
        assert_eq!(layout.max_scroll(), 0.0);
    }

    #[test]
    fn fractional_scale_distributes_at_most_one_backing_pixel_without_false_overflow() {
        for (u, backing) in [(0.9, 2.0), (1.15, 2.0), (1.3, 1.0), (1.3, 2.0)] {
            let mut layout = TabLayout::new();
            layout.rebuild(input_for_available_tabs(800.0, u, backing), &tabs(6), 0.0);
            let widths = layout
                .tabs()
                .iter()
                .map(|tab| tab.rect.width)
                .collect::<Vec<_>>();
            assert!(
                widths
                    .windows(2)
                    .all(|pair| (pair[0] - pair[1]).abs() * backing <= 1.0 + 1e-9),
                "u={u} backing={backing}: {widths:?}"
            );
            assert!(
                !layout.has_overflow(),
                "u={u} backing={backing} content={} strip={} max_scroll={}",
                layout.content_width(),
                layout.strip_rect().width,
                layout.max_scroll()
            );
            assert!((layout.content_width() - layout.strip_rect().width).abs() < 1e-9);
        }
    }
}
