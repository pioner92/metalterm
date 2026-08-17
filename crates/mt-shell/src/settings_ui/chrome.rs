//! The window's own furniture: the drawn titlebar, the sidebar and the footer.
//!
//! Three siblings of the scroll view rather than rows inside it — §2 has them fixed while
//! the document moves under them, which is what an `NSScrollView`'s content insets are for.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, Message, define_class, msg_send};
use objc2_app_kit::{NSBezierPath, NSEvent, NSScrollView, NSView};
use objc2_foundation::{
    MainThreadMarker, NSEdgeInsets, NSNotification, NSNotificationCenter, NSPoint, NSRect, NSSize,
};

use super::document::SettingsDocument;
use super::palette::{Palette, fonts};
use super::{
    CONTENT_PAD_X, FOOTER_H, FOOTER_PAD_X, HAIRLINE, SCROLLER_W, SIDEBAR_DOT, SIDEBAR_DOT_X,
    SIDEBAR_LABEL_X, SIDEBAR_PAD_X, SIDEBAR_PAD_Y, SIDEBAR_ROW_GAP, SIDEBAR_ROW_H,
    SIDEBAR_ROW_RADIUS, SIDEBAR_W, TITLEBAR_PAD_X, TITLEBAR_TRAFFIC_INSET, draw_text, sc,
    text_width,
};
use crate::view::guard;

pub struct RootIvars {
    bands: RefCell<Vec<Retained<BandView>>>,
    scroll: RefCell<Option<Retained<NSScrollView>>>,
    document: RefCell<Option<Retained<SettingsDocument>>>,
    sidebar: RefCell<Option<Retained<SidebarView>>>,
    palette: RefCell<Palette>,
}

define_class!(
    // SAFETY: NSView imposes no subclassing requirements we violate; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTSettingsRoot"]
    #[ivars = RootIvars]
    pub struct RootView;

    impl RootView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            guard("root layout", || {
                let _: () = unsafe { msg_send![super(self), layout] };
                self.lay_out();
            });
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            guard("root drawRect:", || self.draw());
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            guard("root keyDown:", || self.on_key(event));
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _note: &NSNotification) {
            guard("settings windowWillClose:", || {
                unsafe { NSNotificationCenter::defaultCenter().removeObserver(self.as_ref()) };
                super::forget();
            });
        }
    }
);

impl RootView {
    pub(crate) fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RootIvars {
            bands: RefCell::new(Vec::new()),
            scroll: RefCell::new(None),
            document: RefCell::new(None),
            sidebar: RefCell::new(None),
            palette: RefCell::new(Palette::for_theme(&super::current_theme())),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };

        let document = SettingsDocument::new(mtm);
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), NSRect::ZERO);
        scroll.setHasVerticalScroller(true);
        scroll.setDrawsBackground(false);
        scroll.setAutohidesScrollers(true);
        // Overlay, so the scroller floats at the window's edge and fades out instead of
        // taking a legacy scroller's 15 pt out of the content — which is what put it on
        // top of the toggles in the right-hand column.
        scroll.setScrollerStyle(objc2_app_kit::NSScrollerStyle::Overlay);
        // The content scrolls **under** the drawn titlebar and footer, as §2 shows it.
        // AppKit's own inset guessing would fight this, so it is switched off.
        unsafe { scroll.setAutomaticallyAdjustsContentInsets(false) };
        scroll.setContentInsets(NSEdgeInsets {
            top: super::titlebar_h(mtm),
            left: 0.0,
            bottom: super::sc(FOOTER_H),
            right: 0.0,
        });
        scroll.setDocumentView(Some(&document));

        let titlebar = BandView::new(mtm, true, None);
        let footer = BandView::new(mtm, false, Some(&document));
        let sidebar = SidebarView::new(mtm, &document, &scroll, &footer);

        // Order is z-order. The scroll view goes in first so the two bands cover it: the
        // document scrolls *under* them, which is what the content insets set up and what
        // §2 draws. Drawn in the root's own `drawRect:` they were beneath every subview,
        // so the rows painted over the titlebar instead.
        this.addSubview(&scroll);
        this.addSubview(&sidebar);
        this.addSubview(&titlebar);
        this.addSubview(&footer);
        *this.ivars().bands.borrow_mut() = vec![titlebar, footer];
        *this.ivars().scroll.borrow_mut() = Some(scroll);
        *this.ivars().document.borrow_mut() = Some(document);
        *this.ivars().sidebar.borrow_mut() = Some(sidebar);
        this.setNeedsLayout(true);
        this
    }

    /// A theme change repaints the whole tree, because every colour in it moved.
    pub(crate) fn retheme(&self) {
        *self.ivars().palette.borrow_mut() = Palette::for_theme(&super::current_theme());
        if let Some(document) = self.ivars().document.borrow().as_ref() {
            document.retheme();
        }
        if let Some(sidebar) = self.ivars().sidebar.borrow().as_ref() {
            sidebar.retheme();
        }
        for band in self.ivars().bands.borrow().iter() {
            band.retheme();
        }
        self.setNeedsDisplay(true);
    }

    fn lay_out(&self) {
        let bounds = self.bounds();
        let titlebar = MainThreadMarker::new().map_or(28.0, super::titlebar_h);
        if let Some(scroll) = self.ivars().scroll.borrow().as_ref() {
            // The right pad leaves the overlay scroller its own lane at the window edge,
            // so it never lands on a control.
            scroll.setFrame(NSRect::new(
                NSPoint::new(sc(SIDEBAR_W) + sc(CONTENT_PAD_X), 0.0),
                NSSize::new(
                    (bounds.size.width - sc(SIDEBAR_W) - sc(CONTENT_PAD_X) - sc(SCROLLER_W))
                        .max(1.0),
                    bounds.size.height,
                ),
            ));
            // Re-set every layout, not just at construction: the footer band below is
            // `sc(FOOTER_H)` tall and that grows with UI scale, so the clearance the
            // document scrolls under has to grow with it or the last row ends up under
            // the drawn footer.
            scroll.setContentInsets(NSEdgeInsets {
                top: titlebar,
                left: 0.0,
                bottom: sc(FOOTER_H),
                right: 0.0,
            });
        }
        // The document lays out against the clip view's width, so it has to be told when
        // that width changes — a resize moves the scroll view's frame, not the document's.
        if let Some(document) = self.ivars().document.borrow().as_ref() {
            document.setNeedsLayout(true);
        }
        for (index, band) in self.ivars().bands.borrow().iter().enumerate() {
            let (y, h) = if index == 0 {
                (0.0, titlebar)
            } else {
                (bounds.size.height - sc(FOOTER_H), sc(FOOTER_H))
            };
            band.setFrame(NSRect::new(
                NSPoint::new(0.0, y),
                NSSize::new(bounds.size.width, h),
            ));
        }
        if let Some(sidebar) = self.ivars().sidebar.borrow().as_ref() {
            sidebar.setFrame(NSRect::new(
                NSPoint::new(0.0, titlebar),
                NSSize::new(
                    sc(SIDEBAR_W),
                    (bounds.size.height - titlebar - sc(FOOTER_H)).max(1.0),
                ),
            ));
        }
    }

    fn draw(&self) {
        // Only the body. The two bands are views of their own, above the scroll view.
        let palette = self.ivars().palette.borrow();
        palette.bg.setFill();
        NSBezierPath::fillRect(self.bounds());
    }

    fn on_key(&self, event: &NSEvent) {
        let key = crate::view::overlay_key_of(event);
        let mods = crate::view::overlay_mods_of(event);
        // §9: `⌘⇧R` resets the visible section.
        if mods.command && mods.shift && key == Some(mt_gpu::Key::Char('r')) {
            // Every setting on the tab, whichever `Section` each belongs to — the design's
            // tabs and `mt-core`'s sections are not the same partition any more.
            let tab = self
                .ivars()
                .document
                .borrow()
                .as_ref()
                .map_or(0, |d| d.tab());
            let store = mt_gpu::settings_store::shared();
            for row in super::screen::TABS[tab].groups.iter().flat_map(|g| g.rows) {
                if let super::screen::Row::Wired(field) = row {
                    store.borrow_mut().reset_one(*field);
                }
            }
            crate::app::broadcast_settings();
            self.retheme();
            if let Some(document) = self.ivars().document.borrow().as_ref() {
                document.refresh_values();
            }
            return;
        }
        if key == Some(mt_gpu::Key::Escape)
            && let Some(window) = self.window()
        {
            window.performClose(None);
        }
    }
}

pub struct SidebarIvars {
    document: Retained<SettingsDocument>,
    scroll: Retained<NSScrollView>,
    /// Repainted with the tab, because its `⌘⇧R` hint names the tab.
    footer: Retained<BandView>,
    palette: RefCell<Palette>,
}

define_class!(
    // SAFETY: NSView imposes no subclassing requirements we violate; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTSettingsSidebar"]
    #[ivars = SidebarIvars]
    pub struct SidebarView;

    impl SidebarView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            guard("sidebar drawRect:", || self.draw());
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            guard("sidebar mouseDown:", || {
                let point = self.convertPoint_fromView(event.locationInWindow(), None);
                self.pick(point);
            });
        }
    }
);

impl SidebarView {
    fn new(
        mtm: MainThreadMarker,
        document: &SettingsDocument,
        scroll: &NSScrollView,
        footer: &BandView,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SidebarIvars {
            document: document.retain(),
            scroll: scroll.retain(),
            footer: footer.retain(),
            palette: RefCell::new(Palette::for_theme(&super::current_theme())),
        });
        unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] }
    }

    pub(crate) fn retheme(&self) {
        *self.ivars().palette.borrow_mut() = Palette::for_theme(&super::current_theme());
        self.setNeedsDisplay(true);
    }

    #[must_use]
    pub(crate) fn tab(&self) -> usize {
        self.ivars().document.tab()
    }

    fn row_frame(index: usize, width: f64) -> NSRect {
        NSRect::new(
            NSPoint::new(
                sc(SIDEBAR_PAD_X),
                sc(SIDEBAR_PAD_Y) + index as f64 * (sc(SIDEBAR_ROW_H) + sc(SIDEBAR_ROW_GAP)),
            ),
            NSSize::new(
                (width - 2.0 * sc(SIDEBAR_PAD_X)).max(1.0),
                sc(SIDEBAR_ROW_H),
            ),
        )
    }

    fn draw(&self) {
        let width = self.bounds().size.width;
        let palette = self.ivars().palette.borrow();
        let selected = self.ivars().document.tab();

        let font = fonts::body(fonts::LABEL_PT);
        for (index, tab) in super::screen::TABS.iter().enumerate() {
            let rect = Self::row_frame(index, width);
            let on = index == selected;
            if on {
                Palette::wash(&palette.fg, 0.07).setFill();
                unsafe {
                    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                        rect,
                        sc(SIDEBAR_ROW_RADIUS),
                        sc(SIDEBAR_ROW_RADIUS),
                    )
                }
                .fill();
            }
            // Every row carries the dot; the accent is what says *which* row. Lighting it
            // only on the active row left the labels hanging in space, which the design
            // never does — it dims a dot rather than dropping one.
            if on {
                palette.accent.setFill();
            } else {
                Palette::wash(&palette.fg, 0.12).setFill();
            }
            unsafe {
                NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
                    NSPoint::new(
                        rect.origin.x + sc(SIDEBAR_DOT_X),
                        rect.origin.y + rect.size.height / 2.0 - sc(SIDEBAR_DOT) / 2.0,
                    ),
                    NSSize::new(sc(SIDEBAR_DOT), sc(SIDEBAR_DOT)),
                ))
            }
            .fill();
            // No tab is drawn unavailable, whatever is inside it. "Not yet" is a fact about
            // one setting, so it is said on that setting's own row — dimming `Keys` here
            // said the whole section was missing, which it is not.
            let ink = if on {
                palette.tier(0.95)
            } else {
                palette.tier(0.58)
            };
            draw_text(
                tab.title,
                NSPoint::new(
                    rect.origin.x + sc(SIDEBAR_LABEL_X),
                    rect.origin.y + (rect.size.height - sc(fonts::LABEL_PT)) / 2.0 - 2.0,
                ),
                &font,
                &ink,
            );
        }
        drop(palette);
        self.draw_build();
    }

    /// The design's own sidebar footer: what this build is, under a hairline.
    fn draw_build(&self) {
        let bounds = self.bounds();
        let palette = self.ivars().palette.borrow();
        let font = fonts::body(fonts::SUBLABEL_PT);
        let line_h = sc(fonts::SUBLABEL_PT);
        let gap = sc(6.0);
        // Aligned with the dots, not the labels — the design pads this block by the same
        // 9 pt it pads a nav row by.
        let left = sc(SIDEBAR_PAD_X) + sc(SIDEBAR_DOT_X);
        let right = bounds.size.width - left;
        let renderer_y = bounds.size.height - sc(SIDEBAR_PAD_Y) - line_h;
        let version_y = renderer_y - gap - line_h;

        palette.line.setFill();
        NSBezierPath::fillRect(NSRect::new(
            NSPoint::new(left, version_y - gap),
            NSSize::new((right - left).max(0.0), HAIRLINE),
        ));

        // The real one. The design prints `0.4.1`; printing that rather than the version
        // this binary was built at would make the line decoration.
        let rows = [
            ("version", env!("CARGO_PKG_VERSION"), palette.tier(0.58)),
            ("renderer", "metal 3", palette.accent.clone()),
        ];
        for (index, (label, value, ink)) in rows.into_iter().enumerate() {
            let y = if index == 0 { version_y } else { renderer_y };
            draw_text(label, NSPoint::new(left, y), &font, &palette.tier(0.38));
            let w = text_width(value, &font, &palette.fg);
            draw_text(value, NSPoint::new(right - w, y), &font, &ink);
        }
    }

    /// The design's own rule: one nav item, one panel. Picking a tab swaps the panel and
    /// puts the scroll back at the top, rather than scrolling one long document.
    fn pick(&self, point: NSPoint) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let width = self.bounds().size.width;
        for index in 0..super::screen::TABS.len() {
            let rect = Self::row_frame(index, width);
            if point.y >= rect.origin.y && point.y <= rect.origin.y + rect.size.height {
                self.ivars().document.show(mtm, index);
                self.setNeedsDisplay(true);
                self.ivars().footer.setNeedsDisplay(true);
                self.ivars().document.scrollPoint(NSPoint::ZERO);
                self.ivars()
                    .scroll
                    .reflectScrolledClipView(&self.ivars().scroll.contentView());
                return;
            }
        }
    }
}

pub struct BandIvars {
    /// True for the titlebar, false for the footer.
    top: bool,
    /// The footer's, so its `⌘⇧R` hint can name the tab that `⌘⇧R` would reset.
    document: Option<Retained<SettingsDocument>>,
    palette: RefCell<Palette>,
}

define_class!(
    // SAFETY: NSView imposes no subclassing requirements we violate; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTSettingsBand"]
    #[ivars = BandIvars]
    pub struct BandView;

    impl BandView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            guard("band drawRect:", || self.draw());
        }
    }
);

impl BandView {
    fn new(
        mtm: MainThreadMarker,
        top: bool,
        document: Option<&SettingsDocument>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(BandIvars {
            top,
            document: document.map(Message::retain),
            palette: RefCell::new(Palette::for_theme(&super::current_theme())),
        });
        unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] }
    }

    pub(crate) fn retheme(&self) {
        *self.ivars().palette.borrow_mut() = Palette::for_theme(&super::current_theme());
        self.setNeedsDisplay(true);
    }

    fn draw(&self) {
        let bounds = self.bounds();
        let palette = self.ivars().palette.borrow();
        let note_font = fonts::body(fonts::SUBLABEL_PT);
        // Opaque, because the document scrolls underneath and a translucent band would
        // show it through.
        palette.bg_up.setFill();
        NSBezierPath::fillRect(bounds);

        let path = mt_gpu::settings_store::shared()
            .borrow()
            .path()
            .map(|p| p.display().to_string())
            .unwrap_or_default();

        if self.ivars().top {
            palette.line.setFill();
            NSBezierPath::fillRect(NSRect::new(
                NSPoint::new(0.0, bounds.size.height - HAIRLINE),
                NSSize::new(bounds.size.width, HAIRLINE),
            ));
            // The panel's own name, at §2's title tier rather than a row label's.
            let title_font = fonts::medium(fonts::TITLE_PT);
            let y = (bounds.size.height - sc(fonts::TITLE_PT)) / 2.0 - 2.0;
            // Clear of the real close/minimise/zoom buttons; §2 drew a panel with none.
            // Unscaled, because the buttons it clears are the system's and do not scale.
            draw_text(
                "settings",
                NSPoint::new(TITLEBAR_TRAFFIC_INSET, y),
                &title_font,
                &palette.tier(0.92),
            );
            // §1.1: nothing may imply a commit step, so the band says there is not one.
            let note = "saved on change";
            let w = text_width(note, &note_font, &palette.fg);
            draw_text(
                note,
                NSPoint::new(bounds.size.width - sc(TITLEBAR_PAD_X) - w, y + 1.0),
                &note_font,
                &palette.tier(0.34),
            );
            return;
        }

        palette.line.setFill();
        NSBezierPath::fillRect(NSRect::new(
            NSPoint::ZERO,
            NSSize::new(bounds.size.width, HAIRLINE),
        ));
        let y = (bounds.size.height - fonts::SUBLABEL_PT) / 2.0 - 2.0;
        // `⌘⇧R` resets the tab that is showing, so it says which one rather than
        // "section" — the tabs and `mt-core`'s sections are not the same partition.
        let tab = self
            .ivars()
            .document
            .as_ref()
            .map_or("section", |d| super::screen::TABS[d.tab()].title);
        let note = format!("\u{2318}\u{21e7}R reset {tab} \u{00b7} \u{2318}, close");
        let w = text_width(&note, &note_font, &palette.fg);
        draw_text(
            &note,
            NSPoint::new(bounds.size.width - sc(FOOTER_PAD_X) - w, y),
            &note_font,
            &palette.tier(0.34),
        );
        // §7: the file is the source of truth, so the footer says which file — clipped to
        // whatever the note leaves it. A long path and a long tab name would otherwise
        // overprint each other, and neither would be readable.
        super::draw_text_clipped(
            &path,
            NSRect::new(
                NSPoint::new(sc(FOOTER_PAD_X), y),
                NSSize::new(
                    (bounds.size.width - 2.0 * sc(FOOTER_PAD_X) - w - sc(16.0)).max(0.0),
                    sc(fonts::SUBLABEL_PT) + 4.0,
                ),
            ),
            &note_font,
            &palette.tier(0.34),
        );
    }
}
