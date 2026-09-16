//! `⌘,` — the settings screen on AppKit.
//!
//! An `NSScrollView` over a flipped document. The framework owns the scrolling, the
//! clipping and the reflow on resize; what this module owns is §2's layout arithmetic and
//! the controls, which have no themeable native equivalent — `NSSwitch` takes the system
//! accent rather than one of fourteen themes, and `NSSegmentedControl` cannot wrap a chip
//! run onto a second line.

pub(crate) mod cards;
pub(crate) mod chrome;
pub(crate) mod document;
mod edit;
pub(crate) mod machine;
pub(crate) mod palette;
pub(crate) mod row;
pub(crate) mod screen;

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::{MainThreadOnly, sel};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSFont, NSStringDrawing, NSWindow, NSWindowStyleMask,
    NSWindowTabbingMode,
};
use objc2_foundation::{
    MainThreadMarker, NSDictionary, NSNotificationCenter, NSPoint, NSRect, NSSize, NSString,
};

#[cfg(test)]
use mt_core::settings::Section;
use mt_core::settings::{Field, Value};

/// §2's metrics, in points. The design's numbers, not this implementation's — the Metal
/// screen holds the same list.
pub(crate) const TITLEBAR_PAD_X: f64 = 16.0;
/// Measured against the real close/minimise/zoom buttons: they end ~62 pt from the
/// window's left edge. §2 drew a panel with no buttons in it.
pub(crate) const TITLEBAR_TRAFFIC_INSET: f64 = 78.0;
/// §2 says `32·U`, and this was 28 until the footer grew a button: the extra four points
/// are what put a `20 pt` pill's hit target over §9's floor without a second row of chrome.
pub(crate) const FOOTER_H: f64 = 32.0;
pub(crate) const FOOTER_PAD_X: f64 = 16.0;
/// §9's floor for anything clickable, whatever the drawn control measures.
pub(crate) const MIN_HIT: f64 = 29.0;
/// The footer's `Reset all` pill: drawn at 20, clicked at [`MIN_HIT`].
pub(crate) const RESET_H: f64 = 20.0;
pub(crate) const RESET_PAD_X: f64 = 10.0;
pub(crate) const RESET_RADIUS: f64 = 5.0;
/// Between the pill and the `⌘⇧R … ⌘, close` note it sits beside.
pub(crate) const RESET_GAP: f64 = 12.0;
pub(crate) const SIDEBAR_W: f64 = 196.0;
pub(crate) const SIDEBAR_PAD_Y: f64 = 14.0;
pub(crate) const SIDEBAR_PAD_X: f64 = 8.0;
pub(crate) const SIDEBAR_ROW_H: f64 = 30.0;
pub(crate) const SIDEBAR_ROW_GAP: f64 = 4.0;
pub(crate) const SIDEBAR_ROW_RADIUS: f64 = 7.0;
/// `padding:0 9px` inside a nav row, then the dot, then `gap:9px` before the label.
pub(crate) const SIDEBAR_DOT_X: f64 = 9.0;
pub(crate) const SIDEBAR_DOT: f64 = 4.0;
pub(crate) const SIDEBAR_LABEL_X: f64 = SIDEBAR_DOT_X + SIDEBAR_DOT + 9.0;
pub(crate) const CONTENT_PAD_X: f64 = 24.0;
pub(crate) const CONTENT_PAD_TOP: f64 = 28.0;
pub(crate) const CONTENT_PAD_BOTTOM: f64 = 34.0;
/// The space between two groups, divided by the hairline drawn across its middle — so
/// this is **twice** the gap either side of the rule. 24 puts 12 pt above the divider and
/// 12 below it, which is the gap the design uses everywhere else in this screen.
pub(crate) const SECTION_GAP: f64 = 24.0;
/// What the document advances by after a group's eyebrow, so the first row's label lands
/// 12 pt under it.
///
/// **10, and that is not "10 pt of gap".** This offset is measured from the eyebrow's box
/// *top*, and two other paddings sit between that and the ink below it: the eyebrow's own
/// descent, and the row's — a `RowView` centres its two-line label stack inside a 30 pt
/// `ROW_H` box, so the label starts well below the row's frame. Measured on a 5x capture
/// the relation is `visible gap = SECTION_HEAD_H + 2`: at 28 the gap between `SURFACE`
/// and `Grain` came out 30 pt, which is why it looked like two gaps rather than one.
///
/// 14 rather than the 10 that arithmetic gives, because 12 pt measured between two pieces
/// of ink and 12 pt of *apparent* space are not the same thing here — the eyebrow is a
/// 8.5 pt all-caps run and the label under it an 11 pt one, and set at exactly 12 the
/// heading read as attached to the row. Four points back.
pub(crate) const SECTION_HEAD_H: f64 = 14.0;
/// `flex-direction:column;gap:13px` between the rows of a group.
pub(crate) const ROW_GAP: f64 = 13.0;
/// §2's content grid: `repeat(auto-fit, minmax(300px, 1fr))`.
#[cfg(test)]
pub(crate) const CELL_MIN_W: f64 = 300.0;
#[cfg(test)]
pub(crate) const CELL_GAP_X: f64 = 28.0;
/// §2: the label column is a fixed gutter **in Motion**, so its chip runs line up down the
/// section. Everywhere else the label and its control sit at opposite ends of the cell.
/// The label column gives the right-hand controls a deliberate visual lead over the labels;
/// deferred-apply hints stay in the same lane with breathing room before the controls begin.
pub(crate) const LABEL_COL_W: f64 = 320.0;
pub(crate) const LABEL_GAP: f64 = 32.0;
pub(crate) const LABEL_STACK_GAP: f64 = 3.0;
pub(crate) const ROW_H: f64 = 30.0;
/// `height:1px;background:rgba(255,255,255,.06)`.
pub(crate) const HAIRLINE: f64 = 1.0;
/// The lane the overlay scroller floats in, kept clear of the content.
pub(crate) const SCROLLER_W: f64 = 16.0;

/// §4's control geometry, copied from the design rather than re-derived — these are the
/// same numbers `mt-gpu::overlay::controls` holds.
pub(crate) const TOGGLE_W: f64 = 32.0;
pub(crate) const TOGGLE_H: f64 = 18.0;
/// `border-radius:10px` on a 18 pt track, and a 12 pt knob inset 2.5.
pub(crate) const TOGGLE_RADIUS: f64 = 10.0;
pub(crate) const TOGGLE_KNOB: f64 = 12.0;
pub(crate) const TOGGLE_INSET: f64 = 2.5;
pub(crate) const CHIP_H: f64 = 22.0;
pub(crate) const CHIP_PAD_X: f64 = 10.0;
pub(crate) const CHIP_RADIUS: f64 = 7.0;
pub(crate) const CHIP_GAP: f64 = 8.0;
pub(crate) const SLIDER_W: f64 = 190.0;
pub(crate) const SLIDER_TRACK: f64 = 3.0;
pub(crate) const SLIDER_KNOB: f64 = 14.0;
pub(crate) const SLIDER_VALUE_GAP: f64 = 12.0;
/// `width:24px;height:24px;border-radius:6px`, with a 52 pt centred value between them.
pub(crate) const STEPPER_BUTTON: f64 = 24.0;
pub(crate) const STEPPER_VALUE_W: f64 = 52.0;
pub(crate) const STEPPER_GAP: f64 = 8.0;
/// How much room a stub's control reserves. They are drawn at a fixed size because none of
/// them has a value that can change.
pub(crate) const STUB_W: f64 = 190.0;
/// A text field: the slider's width, so the Shell tab's two rows line up down the column,
/// and the chip's own height and corner so a typed row reads as a control rather than as a
/// paragraph. `TEXT_PAD_X` is `CHIP_PAD_X`; it is named separately because the caret is
/// placed against it and a chip's padding changing must not move a caret.
pub(crate) const TEXT_W: f64 = 190.0;
pub(crate) const TEXT_H: f64 = 22.0;
pub(crate) const TEXT_RADIUS: f64 = 6.0;
pub(crate) const TEXT_PAD_X: f64 = 10.0;
/// `1px` of caret, at the design's own hairline.
pub(crate) const CARET_W: f64 = 1.5;
/// Height of `Control::Picker`'s resolved-face note — one dim line, drawn only when the
/// stored name does not resolve to itself (`mt_atlas::font::resolved_family_if_different`).
///
/// The only height the picker adds to its **row**. The search list is a floating sibling
/// of the scroll view (`chrome::PickerListView`) and takes none.
pub(crate) const PICKER_NOTE_H: f64 = 16.0;
/// One row of the search list, a size step tighter than a chip so more of the list fits.
pub(crate) const PICKER_ROW_H: f64 = 22.0;
/// How many list rows are drawn at once, however many families match — §1.11's "draw
/// only what is visible". The rest are reached by scrolling, not by growing the list.
pub(crate) const PICKER_VISIBLE_ROWS: usize = 8;
/// Between the search box and the list under it.
pub(crate) const PICKER_GAP: f64 = 4.0;
/// §2's theme grid. Height lives in `cards.rs`, next to the drawing it has to match.
/// Which part of the palette grid the settings screen is showing.
///
/// Thirty-five cards in one grid was the layout when there were eight material surfaces.
/// With twenty-one it is a wall, and the design answers it with a segmented control above
/// the grid rather than with a scrollbar: built-in Material and Classic palettes, plus
/// an opt-in Custom catalogue.
///
/// **This is view state, not a setting.** It is deliberately not a `Field`: nothing about
/// which tab of a picker you last looked at belongs in `settings.toml`, and a `Field`
/// would put it through the store, the TOML round-trip and every consumer that walks the
/// enum. It resets on each open to whichever tab holds the active theme, which is also the
/// only sensible starting tab.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PaletteTab {
    Material,
    Classic,
    Custom,
}

impl PaletteTab {
    /// The built-in tab a built-in theme lives on. Custom selection is keyed separately
    /// because `Theme` intentionally remains a compact, string-free `Copy` value.
    pub(crate) fn of(theme: &mt_core::Theme) -> Self {
        if theme.material.is_some() {
            Self::Material
        } else {
            Self::Classic
        }
    }

    pub(crate) const fn holds(self, theme: &mt_core::Theme) -> bool {
        // Custom cards come from their own catalogue rather than `THEMES`, so Custom
        // deliberately holds no built-in entry.
        matches!(
            (self, theme.material.is_some()),
            (Self::Material, true) | (Self::Classic, false)
        )
    }
}

thread_local! {
    static PALETTE_TAB: Cell<Option<PaletteTab>> = const { Cell::new(None) };
}

/// The showing tab: the user's choice if they have made one, otherwise the tab the
/// active theme is on.
///
/// **The fallback is recomputed on every read rather than cached on the first one.**
/// Caching it looks equivalent and is not: the first read happens during the first draw
/// of the settings document, which can be before the store has handed back the persisted
/// theme, and the value it froze then was wrong for the rest of the process. Nothing else
/// would have noticed — the grid drew fifteen correct cards under a correct heading, on
/// the wrong tab.
pub(crate) fn palette_tab() -> PaletteTab {
    PALETTE_TAB.with(|cell| {
        cell.get().unwrap_or_else(|| {
            if read(Field::Theme)
                .as_text()
                .is_some_and(|key| key.starts_with(mt_core::custom_theme::KEY_PREFIX))
            {
                PaletteTab::Custom
            } else {
                PaletteTab::of(&current_theme())
            }
        })
    })
}

pub(crate) fn set_palette_tab(tab: PaletteTab) {
    PALETTE_TAB.with(|cell| cell.set(Some(tab)));
}

/// Forgets the tab so the next open starts on the active theme's own half. Called from
/// [`forget`], i.e. on window close — the only moment "next open" can begin.
pub(crate) fn reset_palette_tab() {
    PALETTE_TAB.with(|cell| cell.set(None));
}

/// The widest a theme card is allowed to grow.
///
/// **196, not the 168 it was.** The design's grid is `minmax(164px, 1fr)` — the cards
/// stretch and this is only the cap — and 168 was set when the longest name on a card was
/// "Brushed Aluminium" over a full-bleed surface with the swatch on its own row. The
/// swatch has since moved onto the name row, which takes 38 pt and a gap out of the same
/// line, and at 168 that truncated five of the twenty-one: "Anodised Obsidian" drew as
/// "Anodised", which is not a shortened name but a different and entirely plausible one.
/// 196 fits every name in the set with room to spare and still wraps to fewer columns on
/// a narrow window, which is what the grid is for.
pub(crate) const CARD_W: f64 = 196.0;
pub(crate) const CARD_GAP: f64 = 10.0;

/// `UI scale`, as a multiplier on every measurement this screen draws.
///
/// The setting reads "tabs, panels, chrome" and this window is chrome, so it scales with
/// it — including the window's own minimum size at the moment it opens, which is why
/// `DESIGN_MIN` is multiplied rather than fixed. The window's frame does not keep tracking
/// the setting after that; see `rebuild_open_window`.
#[must_use]
pub(crate) fn zoom() -> f64 {
    // The row's own range, not a literal: this window and the terminal's chrome have to
    // agree on what a stop is, and they only do while both read the same one.
    let (min, max, _) = mt_core::settings::range(Field::UiZoom);
    read(Field::UiZoom)
        .as_float()
        .unwrap_or(1.0)
        .clamp(min, max)
}

/// One measurement, scaled. **Every** measurement in this window goes through here —
/// type included.
///
/// `UI_BASE_SCALE` is in it for the same reason the Metal chrome puts it in
/// `effective_ui_scale`: a user-facing 1.0 means the calibrated look, not a browser's
/// pixel. Type used to carry that factor separately, which meant a sub-label grew 20%
/// while the 216 pt column holding it did not — so at 1.3 the notes ran out under their
/// controls and the theme cards' descriptions ran off their cards.
#[must_use]
pub(crate) fn sc(points: f64) -> f64 {
    points * zoom() * mt_gpu::grid::UI_BASE_SCALE
}

/// The height AppKit gives a titled window's title bar.
///
/// Asked rather than assumed, and **never** scaled by `UI scale`: the close, minimise and
/// zoom buttons in this band are the system's own and do not move. A band drawn taller
/// than the one they sit in leaves them riding high in a strip of nothing, which is what
/// a flat 48 pt did.
#[must_use]
pub(crate) fn titlebar_h(mtm: MainThreadMarker) -> f64 {
    // `FullSizeContentView` is deliberately absent: with it the content fills the frame
    // and the difference this measures is zero.
    let mask = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;
    let frame = NSWindow::frameRectForContentRect_styleMask(NSRect::ZERO, mask, mtm);
    if frame.size.height > 0.0 {
        frame.size.height
    } else {
        28.0
    }
}

/// The content column's width for a window width.
#[must_use]
#[cfg(test)]
pub(crate) fn content_width(window: f64) -> f64 {
    (window - sc(SIDEBAR_W) - 2.0 * sc(CONTENT_PAD_X)).max(0.0)
}

/// §2's `repeat(auto-fit, minmax(300px, 1fr))`, on the content column.
#[must_use]
#[cfg(test)]
pub(crate) fn columns_for(content: f64) -> usize {
    (((content + CELL_GAP_X) / (CELL_MIN_W + CELL_GAP_X)).floor() as usize).max(1)
}

/// Every field, in section order — §3's one scrolling document rather than five pages.
#[must_use]
#[cfg(test)]
pub(crate) fn rows_in_order() -> Vec<Field> {
    Section::ALL
        .iter()
        .flat_map(|section| {
            Field::ALL
                .iter()
                .copied()
                .filter(move |field| field.section() == *section)
        })
        .collect()
}

/// Text attributes for one run. Built per draw rather than cached: a theme change has to
/// move every colour, and a cached attribute dictionary is exactly what would survive one.
#[must_use]
pub(crate) fn attributes(
    font: &NSFont,
    colour: &NSColor,
) -> Retained<NSDictionary<NSString, objc2::runtime::AnyObject>> {
    unsafe {
        NSDictionary::from_slices(
            &[
                objc2_app_kit::NSFontAttributeName,
                objc2_app_kit::NSForegroundColorAttributeName,
            ],
            &[
                &*(font as *const NSFont as *const objc2::runtime::AnyObject),
                &*(colour as *const NSColor as *const objc2::runtime::AnyObject),
            ],
        )
    }
}

/// Draws one run at a point, and reports how wide it was.
pub(crate) fn draw_text(text: &str, at: NSPoint, font: &NSFont, colour: &NSColor) -> f64 {
    let string = NSString::from_str(text);
    let attrs = attributes(font, colour);
    unsafe { string.drawAtPoint_withAttributes(at, Some(&attrs)) };
    unsafe { string.sizeWithAttributes(Some(&attrs)).width }
}

/// Draws one run when its width was already measured by retained layout state.
///
/// Animation-only callers use this to avoid asking CoreText for the same width again on
/// every frame. Keep [`draw_text`] for settings controls that consume its returned width.
pub(crate) fn draw_text_unmeasured(text: &str, at: NSPoint, font: &NSFont, colour: &NSColor) {
    let string = NSString::from_str(text);
    let attrs = attributes(font, colour);
    unsafe { string.drawAtPoint_withAttributes(at, Some(&attrs)) };
}

/// Draws one run inside a rect, letting AppKit crop it. Used for the label column, whose
/// sub-labels are long enough to run under the control if nothing stops them.
pub(crate) fn draw_text_clipped(text: &str, rect: NSRect, font: &NSFont, colour: &NSColor) {
    let string = NSString::from_str(text);
    let attrs = attributes(font, colour);
    unsafe { string.drawInRect_withAttributes(rect, Some(&attrs)) };
}

/// The same, ending in an ellipsis when it does not fit.
///
/// A plain clip and a truncation look identical until the cut lands on a word boundary,
/// and then they do not: a theme card whose name column was one character too narrow drew
/// "Anodised" for **Anodised Obsidian** — not a truncated name, a different and entirely
/// plausible one. The design says `text-overflow: ellipsis` on exactly these runs.
pub(crate) fn draw_text_ellipsised(text: &str, rect: NSRect, font: &NSFont, colour: &NSColor) {
    let style = objc2_app_kit::NSMutableParagraphStyle::new();
    style.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
    let string = NSString::from_str(text);
    let attrs = unsafe {
        NSDictionary::from_slices(
            &[
                objc2_app_kit::NSFontAttributeName,
                objc2_app_kit::NSForegroundColorAttributeName,
                objc2_app_kit::NSParagraphStyleAttributeName,
            ],
            &[
                &*(font as *const NSFont as *const objc2::runtime::AnyObject),
                &*(colour as *const NSColor as *const objc2::runtime::AnyObject),
                &*(&*style as *const objc2_app_kit::NSMutableParagraphStyle
                    as *const objc2::runtime::AnyObject),
            ],
        )
    };
    unsafe { string.drawInRect_withAttributes(rect, Some(&attrs)) };
}

/// How wide a run would be.
#[must_use]
pub(crate) fn text_width(text: &str, font: &NSFont, colour: &NSColor) -> f64 {
    let string = NSString::from_str(text);
    let attrs = attributes(font, colour);
    unsafe { string.sizeWithAttributes(Some(&attrs)).width }
}

/// The store, read and written in one place so §1.1's "no Save button" stays true.
pub(crate) fn read(field: Field) -> Value {
    mt_gpu::settings_store::shared().borrow().get(field)
}

/// Writes one setting and pushes it to every terminal. This *is* the commit (§1.1).
pub(crate) fn write(field: Field, value: &Value) {
    // Pointer motion can land repeatedly in the same quantized slider stop. Only a real
    // document change merits re-adopting every setting in every terminal; `set` still
    // returns true for an invalid/raw value that needs normalising to this visible value.
    if mt_gpu::settings_store::shared()
        .borrow_mut()
        .set(field, value)
    {
        if field == Field::BackgroundBlur {
            // Radius is entirely window-owned. During a drag this avoids making every
            // pane re-apply all settings and wake its renderer for each one-pixel stop.
            crate::window_background::sync_all();
        } else {
            crate::app::broadcast_settings();
        }
    }
}

/// Exercises the same live-commit path as a theme card without synthesizing a pointer event.
/// Integration probes use this to prove that terminal chrome changes immediately rather than
/// being refreshed accidentally by the next tab or window interaction.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn write_theme_for_probe(key: &str) {
    write(Field::Theme, &Value::Text(key.to_owned()));
}

/// Exercises the same live-commit path as the UI-scale stepper without synthesizing a
/// pointer event. Integration probes use it to prove both renderer and AppKit chrome have
/// completed their layout before the settings broadcast returns.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn write_ui_scale_for_probe(scale: f64) {
    write(Field::UiZoom, &Value::Float(scale));
}

/// Exercises the one-session header policy through the same persistent live setting path.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn write_always_show_tabs_for_probe(always: bool) {
    write(Field::WindowAlwaysShowTabs, &Value::Bool(always));
}

/// Mirrors the selected-custom-theme reload path, where the key is unchanged but the file's
/// palette may have changed underneath it.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn broadcast_theme_reload_for_probe() {
    crate::app::broadcast_settings();
}

/// The dim line under a row's label, resolved against the file this build is reading.
///
/// A row whose setting cannot do what it says on *this* machine says so instead —
/// `shell.startup_command` under a shell with no integration (`R9e-04`). Read through the
/// store rather than passed in, like every other value on the screen.
pub(crate) fn note(field: Field) -> &'static str {
    mt_core::settings::row_note(field, &mt_gpu::settings_store::shared().borrow())
}

/// The theme the screen is drawn in — the file's, not any terminal's.
#[must_use]
pub(crate) fn current_theme() -> mt_core::Theme {
    let key = read(Field::Theme);
    let key = key.as_text().unwrap_or_default().to_string();
    mt_gpu::settings_store::theme_by_key(&key).unwrap_or_else(mt_core::default_theme)
}

/// §2's frame, in the design's own units. Ships at 1120×780, not §2's 1180×800.
const DESIGN_SIZE: NSSize = NSSize::new(1120.0, 780.0);
/// Wide enough for the label lane, its gap, and a full-size text control. Keeping the old
/// 640 pt minimum after moving controls right left text fields only 44 pt wide.
pub(crate) const DESIGN_MIN: NSSize = NSSize::new(800.0, 420.0);

/// One of the two sizes above, scaled like everything else and then held to the screen.
///
/// Used only when the window opens (`open_or_focus`): the initial frame and minimum are
/// sized for whatever `UI scale` is in force that moment. A scale change to an already-open
/// window does not call back through here — `rebuild_open_window` leaves the frame alone and
/// lets the grid's `auto-fit` columns and the scroll view reflow the content instead, the
/// same way they do for a manual resize. The clamp is what keeps the initial frame honest on
/// a display smaller than the design.
fn window_size(mtm: MainThreadMarker, design: NSSize) -> NSSize {
    let (w, h) = (sc(design.width), sc(design.height));
    let room = objc2_app_kit::NSScreen::mainScreen(mtm).map(|screen| screen.visibleFrame().size);
    room.map_or(NSSize::new(w, h), |room| {
        NSSize::new(w.min(room.width), h.min(room.height))
    })
}

thread_local! {
    /// One settings window for the process: a screen that edits one file must not be
    /// openable twice.
    static WINDOW: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) };
    /// `Control::Picker`'s installed-family list, read once per settings-window open
    /// rather than once per row draw. `Rc` so `monospace_families()` hands out a cheap
    /// clone of the pointer, not a copy of the list, to every row that draws this frame.
    static MONOSPACE_FAMILIES: RefCell<Option<std::rc::Rc<Vec<String>>>> =
        const { RefCell::new(None) };
    #[cfg(debug_assertions)]
    static COMPACT_FOR_TESTS: Cell<bool> = const { Cell::new(false) };
}

/// Opens Settings at `DESIGN_MIN` and ignores the saved frame, for tests that only fire it.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn open_compact_for_tests() {
    COMPACT_FOR_TESTS.with(|compact| compact.set(true));
}

/// The picker's installed-family list, enumerated once and cached until the window
/// closes ([`forget`] clears it). CoreText's own family enumeration plus one `CTFont`
/// construction per family is not a per-draw cost — see
/// [`mt_atlas::font::installed_monospace_families`].
pub(crate) fn monospace_families() -> std::rc::Rc<Vec<String>> {
    MONOSPACE_FAMILIES.with_borrow_mut(|slot| {
        slot.get_or_insert_with(|| std::rc::Rc::new(mt_atlas::font::installed_monospace_families()))
            .clone()
    })
}

/// Opens the settings window, or brings the open one forward.
pub(crate) fn open_or_focus(mtm: MainThreadMarker) {
    if let Some(window) = WINDOW.with_borrow(|slot| slot.clone()) {
        window.makeKeyAndOrderFront(None);
        return;
    }

    #[cfg(debug_assertions)]
    let compact = COMPACT_FOR_TESTS.with(Cell::get);
    #[cfg(not(debug_assertions))]
    let compact = false;
    let design = if compact { DESIGN_MIN } else { DESIGN_SIZE };
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), window_size(mtm, design));
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable
                | NSWindowStyleMask::FullSizeContentView,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // Empty on purpose: §2's titlebar is drawn — the word and the file path — and a native
    // title on top of it is the window saying its name twice.
    window.setTitle(&NSString::from_str(""));
    window.setTitlebarAppearsTransparent(true);
    window.setContentMinSize(window_size(mtm, DESIGN_MIN));
    // No maximum. The layout is `auto-fit`, so a wider window adds a column instead of
    // stretching one — which is what the cap existed to prevent when the panel could not
    // reflow. AppKit reflows.
    window.setTabbingMode(NSWindowTabbingMode::Disallowed);
    unsafe { window.setReleasedWhenClosed(false) };
    let name = NSString::from_str("metalterm-settings-appkit");
    let restored =
        !compact && window.setFrameAutosaveName(&name) && window.setFrameUsingName(&name);
    // Settings are application UI, not a terminal session. Keeping this explicit also
    // prevents an old AppKit archive from ever mistaking it for a restorable terminal.
    window.setRestorable(false);

    let root = chrome::RootView::new(mtm, frame);
    window.setContentView(Some(&root));
    window.makeFirstResponder(Some(&root));
    if !restored {
        window.center();
    }
    window.makeKeyAndOrderFront(None);

    let center = NSNotificationCenter::defaultCenter();
    unsafe {
        center.addObserver_selector_name_object(
            &root,
            sel!(windowWillClose:),
            Some(&NSString::from_str("NSWindowWillCloseNotification")),
            Some(&window),
        );
        center.addObserver_selector_name_object(
            &root,
            sel!(keyboardInputSourceChanged:),
            Some(objc2_app_kit::NSTextInputContextKeyboardSelectionDidChangeNotification),
            None,
        );
    }

    WINDOW.with_borrow_mut(|slot| *slot = Some(window));
}

/// Called from the root view's `windowWillClose:`, so `⌘,` opens a fresh one afterwards.
pub(crate) fn forget() {
    WINDOW.with_borrow_mut(|slot| *slot = None);
    // The installed-family list is only valid "for as long as the window stays open"
    // (`installed_monospace_families`'s own contract) — a font installed or removed
    // between sessions must not survive as a stale answer in the next one.
    MONOSPACE_FAMILIES.with_borrow_mut(|slot| *slot = None);
    // The tab is per open, not per process — see `PaletteTab`.
    reset_palette_tab();
}

/// Whether the settings window is open, so a theme change can repaint it.
pub(crate) fn repaint_open_window() {
    with_root(|root| root.retheme());
}

/// Repaints just the update affordance in the sidebar after Sparkle reports a result.
///
/// This is deliberately separate from [`repaint_open_window`]: availability does not
/// change the palette or layout, and a one-view invalidation avoids touching the document
/// while a user may be editing a setting.
pub(crate) fn repaint_update_available() {
    with_root(|root| root.repaint_update_available());
}

/// Re-lays out and repaints the open window. For a change that moves the geometry — the
/// UI scale — rather than only the colours.
///
/// The window's own frame is left alone: only what is drawn inside it scales. The grid's
/// `auto-fit` columns and the scroll view already reflow content within whatever frame the
/// window has — the same machinery a manual resize goes through — so a Scale change asks
/// them to do that instead of asking the window to grow.
pub(crate) fn rebuild_open_window() {
    with_root(|root| {
        root.retheme();
        root.setNeedsLayout(true);
    });
}

/// Runs `f` against the open window's root view, if there is one.
pub(crate) fn with_root(f: impl FnOnce(&chrome::RootView)) {
    if let Some(window) = WINDOW.with_borrow(|slot| slot.clone())
        && let Some(view) = window.contentView()
        && let Some(root) = view.downcast_ref::<chrome::RootView>()
    {
        f(root);
    }
}

/// AppKit integration-test hook: select one real settings tab/row and give it focus.
#[doc(hidden)]
pub fn focus_row_for_test(tab: usize, row: usize) -> bool {
    WINDOW.with_borrow(|slot| {
        slot.as_ref()
            .and_then(|window| window.contentView())
            .and_then(|view| view.downcast::<chrome::RootView>().ok())
            .is_some_and(|root| root.focus_row_for_test(tab, row))
    })
}

/// AppKit integration-test hook paired with [`focus_row_for_test`].
#[doc(hidden)]
pub fn row_draft_for_test(row: usize) -> Option<String> {
    WINDOW.with_borrow(|slot| {
        slot.as_ref()
            .and_then(|window| window.contentView())
            .and_then(|view| view.downcast::<chrome::RootView>().ok())
            .and_then(|root| root.row_draft_for_test(row))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §2's content grid. This is the number that decides whether a resize reflows or just
    /// stretches, and it is the whole reason the window has no maximum any more.
    #[test]
    fn the_content_grid_is_auto_fit_at_300_points() {
        assert_eq!(columns_for(0.0), 1, "never zero columns");
        assert_eq!(columns_for(299.0), 1);
        assert_eq!(columns_for(328.0), 1, "one cell plus its gap is still one");
        assert_eq!(columns_for(656.0), 2);
        assert_eq!(columns_for(984.0), 3);
    }

    #[test]
    fn a_persisted_custom_key_opens_custom_without_loading_the_catalogue() {
        let mut settings = mt_core::settings::Settings::default();
        assert!(settings.set(
            Field::Theme,
            &Value::Text("custom:missing-but-valid".to_string())
        ));
        mt_gpu::settings_store::replace_for_tests(settings);
        reset_palette_tab();

        assert_eq!(palette_tab(), PaletteTab::Custom);
        assert!(
            mt_gpu::settings_store::custom_themes().is_none(),
            "choosing the initial tab initialized the lazy custom catalogue"
        );

        reset_palette_tab();
        mt_gpu::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    }

    /// The sidebar and the content padding come off before the grid sees the width.
    #[test]
    fn the_grid_measures_the_content_column_not_the_window() {
        // Through `sc`, not against the raw constants: the sidebar and the padding are
        // scaled measurements, and a bare 196 is only what they come to at one stop.
        assert_eq!(
            content_width(1180.0),
            1180.0 - sc(SIDEBAR_W) - 2.0 * sc(CONTENT_PAD_X)
        );
        assert_eq!(
            content_width(100.0),
            0.0,
            "a narrow window has no column, not a negative one"
        );
    }

    /// Moving the control lane right must move the window minimum with it. Otherwise the
    /// minimum-width window clips the text fields even though resizing is still allowed.
    #[test]
    fn the_minimum_window_keeps_a_full_text_control_visible() {
        let content = DESIGN_MIN.width - SIDEBAR_W - 2.0 * CONTENT_PAD_X;
        let required = LABEL_COL_W + LABEL_GAP + TEXT_W;
        assert!(
            content >= required,
            "minimum content is {content:.0} pt but the lanes need {required:.0} pt"
        );
    }

    /// Every stop has to fit between the stepper buttons. Values are drawn without a
    /// clipping rect, so measuring only the default would let an endpoint overlap `−/+`.
    #[test]
    fn every_stepper_value_fits_between_its_buttons() {
        use mt_core::settings::{Control, control_of, format_value, range, stepper_stops};

        let font = palette::fonts::body(palette::fonts::VALUE_PT);
        let colour = palette::swatch_colour(0xffff_ffff);
        for field in Field::ALL
            .into_iter()
            .filter(|field| control_of(*field) == Control::Stepper)
        {
            let values = stepper_stops(field).map_or_else(
                || {
                    let (min, max, step) = range(field);
                    let stops = ((max - min) / step).round() as usize;
                    (0..=stops)
                        .map(|index| min + index as f64 * step)
                        .collect::<Vec<_>>()
                },
                <[f64]>::to_vec,
            );
            for number in values {
                let value = match field.default_value() {
                    Value::Int(_) => Value::Int(number.round() as i64),
                    _ => Value::Float(number),
                };
                let text = format_value(field, &value);
                let width = text_width(&text, &font, &colour);
                assert!(
                    width <= sc(STEPPER_VALUE_W),
                    "{field:?} draws {text:?} at {width:.0} pt in a {:.0} pt value slot",
                    sc(STEPPER_VALUE_W)
                );
            }
        }
    }

    /// §3: one document in section order, every field once.
    #[test]
    fn the_document_holds_every_field_in_section_order() {
        let rows = rows_in_order();
        assert_eq!(rows.len(), Field::ALL.len());
        let mut seen = Vec::new();
        for field in &rows {
            let section = field.section();
            if !seen.contains(&section) {
                seen.push(section);
            }
            assert_eq!(
                seen.last(),
                Some(&section),
                "{field:?} breaks the run of its section"
            );
        }
        assert_eq!(seen.len(), Section::ALL.len(), "a section drew no rows");
    }

    /// Text is the same size here as it is in the terminal's chrome, at every tier.
    ///
    /// Not approximately: both surfaces read one ladder and apply one multiplier, so the
    /// point sizes themselves have to be equal. This used to be two ladders that agreed
    /// at the label tier and nowhere else, which is why a sub-label in this window was
    /// four per cent smaller than the identical sub-label in the palette behind it.
    #[test]
    fn a_label_is_the_same_size_here_as_it_is_in_the_terminals_chrome() {
        use mt_gpu::overlay::controls;

        for (mine, theirs, tier) in [
            (palette::fonts::TITLE_PT, controls::TITLE_PT, "title"),
            (palette::fonts::LABEL_PT, controls::LABEL_PT, "label"),
            (
                palette::fonts::SUBLABEL_PT,
                controls::SUBLABEL_PT,
                "sub-label",
            ),
            (palette::fonts::EYEBROW_PT, controls::EYEBROW_PT, "eyebrow"),
            (
                palette::fonts::EYEBROW_NOTE_PT,
                controls::NOTE_PT,
                "eyebrow note",
            ),
            (palette::fonts::VALUE_PT, controls::VALUE_PT, "value"),
        ] {
            assert!(
                (mine - theirs).abs() < f64::EPSILON,
                "a {tier} is {mine} pt here and {theirs} pt in the chrome"
            );
        }
    }

    /// Type and geometry move together, which is the whole point of one `sc`.
    ///
    /// A window whose text scales and whose containers do not is a window that clips its
    /// own sub-labels: at 1.3 the notes ran out from under the 216 pt column and the theme
    /// cards' descriptions ran off their cards. The ratio between any two measurements has
    /// to be the same at every stop the row offers.
    ///
    /// Every sub-label fits the 216 pt label column.
    ///
    /// `draw_text_clipped` is `drawInRect:`, which crops without an ellipsis — an
    /// overlong clause simply loses its last word and reads as a finished sentence that
    /// says something else. The row that found this — a `Surface reacts` toggle that has
    /// since been removed with the reactivity it governed — shipped for one build as "the
    /// surface follows pointer and", which is why this measures rather than trusting §5's
    /// "≤ 6 words".
    #[test]
    fn no_sub_label_overflows_the_label_column() {
        let font = palette::fonts::body(palette::fonts::SUBLABEL_PT);
        let colour = palette::swatch_colour(0xffff_ffff);
        // Every note the row can draw, not only its static one: a conditional sub-label
        // is drawn in the same column and cropped by the same `drawInRect:` (`R9e-04`).
        for field in Field::ALL {
            for text in mt_core::settings::row_notes(field) {
                if text.is_empty() {
                    continue;
                }
                let width = text_width(text, &font, &colour);
                assert!(
                    width <= sc(LABEL_COL_W),
                    "{field:?}'s sub-label is {width:.0} pt wide in a {:.0} pt column, so it \
                     draws as {text:?} with the end cropped off",
                    sc(LABEL_COL_W)
                );
            }
        }
    }

    /// Every `Fact` has exactly one row, and every `THIS MACHINE` row has a `Fact`.
    ///
    /// The analogue of `every_field_appears_once` for the group that is not made of
    /// fields. A variant with no row is the same failure in a different enum: it exists,
    /// it reports something true, and nothing ever draws it.
    #[test]
    fn every_machine_fact_appears_once() {
        let mut seen = Vec::new();
        for tab in screen::TABS {
            for group in tab.groups {
                for row in group.rows {
                    if let screen::Row::Machine(fact) = row {
                        assert!(!seen.contains(fact), "{fact:?} has more than one row");
                        seen.push(*fact);
                    }
                }
            }
        }
        for fact in machine::Fact::ALL {
            assert!(seen.contains(fact), "{fact:?} has no row in `TABS`");
        }
        assert_eq!(seen.len(), machine::Fact::ALL.len());
    }

    /// A machine row's label and note share the 216 pt column with every other row's.
    ///
    /// `Fact::note` is a function of the variant alone precisely so this can be measured
    /// without a Metal device — the value cannot be, which is what the test below is for.
    #[test]
    fn no_machine_label_overflows_the_label_column() {
        let label_font = palette::fonts::body(palette::fonts::LABEL_PT);
        let sub_font = palette::fonts::body(palette::fonts::SUBLABEL_PT);
        let colour = palette::swatch_colour(0xffff_ffff);
        for fact in machine::Fact::ALL {
            for (text, font) in [(fact.label(), &label_font), (fact.note(), &sub_font)] {
                if text.is_empty() {
                    continue;
                }
                let width = text_width(text, font, &colour);
                assert!(
                    width <= sc(LABEL_COL_W),
                    "{fact:?} draws {text:?} at {width:.0} pt in a {:.0} pt column, so it \
                     is cropped",
                    sc(LABEL_COL_W)
                );
            }
        }
    }

    /// The values `machine.rs` can format fit the width the design reserved for them.
    ///
    /// Measured against literals rather than against `Fact::value`, which needs a Metal
    /// device and would report `—` under `cargo test`. The strings are this module's own
    /// formats at their longest plausible arguments — a four-digit residency with a dozen
    /// atlases open — plus the widest GPU name Apple currently ships, since that one is
    /// not ours to choose.
    ///
    /// `STUB_W` is a floor, not a limit: `control_width` grows the box to the widest
    /// value in the group and only the window's own edge crops it. What this guards is
    /// the design's layout — a value past the reserved width pushes the group's right
    /// edge out past every other control on the tab.
    #[test]
    fn a_machine_value_fits_the_designs_column() {
        let font = palette::fonts::body(palette::fonts::VALUE_PT);
        let colour = palette::swatch_colour(0xffff_ffff);
        for value in [
            "Apple M2 Ultra",
            "Metal 3.1 shaders",
            "Metal 4 \u{00b7} discrete memory",
            "1024 MB \u{00b7} 12 sizes cached",
        ] {
            let width = text_width(value, &font, &colour);
            assert!(
                width <= sc(STUB_W),
                "{value:?} is {width:.0} pt wide against the {:.0} pt the design reserves, \
                 so `THIS MACHINE` pushes its right edge past the rest of the tab",
                sc(STUB_W)
            );
        }
    }

    #[test]
    fn machine_metadata_distinguishes_renderer_and_gpu_capability() {
        assert_eq!(machine::Fact::Renderer.label(), "Renderer");
        assert_eq!(machine::Fact::Renderer.value(), "Metal 3.1 shaders");
        assert_eq!(machine::Fact::GpuFamily.label(), "GPU family");
    }

    /// **A stub's label is drawn in the same column and was checked by nothing.** The test
    /// above sweeps `Field::ALL`, which is the wired rows only; `R9f-01` put 51 stub rows
    /// on the `Keys` tab with labels far longer than the eight that were there before
    /// — *"Delete to the beginning of line"* against *"Split pane right"* — and a label
    /// past the column is cropped silently by the same `drawInRect:`.
    #[test]
    fn no_stub_label_overflows_the_label_column() {
        let font = palette::fonts::body(palette::fonts::LABEL_PT);
        let colour = palette::swatch_colour(0xffff_ffff);
        for tab in screen::TABS {
            for group in tab.groups {
                for row in group.rows {
                    let screen::Row::Stubbed { label, .. } = row else {
                        continue;
                    };
                    let width = text_width(label, &font, &colour);
                    assert!(
                        width <= sc(LABEL_COL_W),
                        "`{label}` is {width:.0} pt wide in a {:.0} pt column, so it draws \
                         with the end cropped off",
                        sc(LABEL_COL_W)
                    );
                }
            }
        }
    }

    /// §6's dim tag shares the 216 pt label column with the label itself, so both have to
    /// fit on that line — `RowView::draw` drops the tag rather than drawing it under the
    /// label, and a tag that never draws is `R9e-01` all over again.
    #[test]
    fn an_apply_hint_fits_beside_its_label() {
        let label_font = palette::fonts::body(palette::fonts::LABEL_PT);
        let hint_font = palette::fonts::body(palette::fonts::SUBLABEL_PT);
        let colour = palette::swatch_colour(0xffff_ffff);
        let mut tagged = 0;
        for field in Field::ALL {
            let Some(hint) = field.apply_hint() else {
                continue;
            };
            tagged += 1;
            let label = text_width(field.label(), &label_font, &colour);
            let tag = text_width(hint, &hint_font, &colour);
            assert!(
                label + sc(LABEL_GAP) + tag <= sc(LABEL_COL_W),
                "{field:?}: `{}` and `{hint}` want {:.0} pt of a {:.0} pt column, so the \
                 tag is dropped and the row says nothing about deferring its change",
                field.label(),
                label + sc(LABEL_GAP) + tag,
                sc(LABEL_COL_W)
            );
        }
        assert!(tagged > 0, "no row carries a tag, so this measured nothing");
    }

    #[test]
    fn one_scale_governs_the_whole_window() {
        let (min, max, step) = mt_core::settings::range(Field::UiZoom);
        // `sc` reads the live setting, so the arithmetic is repeated here against each
        // stop rather than mutating the file this process shares with the terminal.
        let ratio = |zoom: f64| {
            let s = |pt: f64| pt * zoom * mt_gpu::grid::UI_BASE_SCALE;
            s(LABEL_COL_W) / s(palette::fonts::SUBLABEL_PT)
        };
        let base = ratio(1.0);
        let mut stop = min;
        while stop <= max + step / 2.0 {
            let here = ratio(stop);
            assert!(
                (here - base).abs() < 1e-9,
                "at {stop} the label column holds {here} sub-labels, not {base}"
            );
            stop += step;
        }
    }
}
