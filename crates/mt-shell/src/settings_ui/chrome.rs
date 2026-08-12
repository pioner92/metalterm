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

use mt_core::settings::Section;

use super::document::SettingsDocument;
use super::palette::{Palette, fonts};
use super::{
    CONTENT_PAD_X, FOOTER_H, FOOTER_PAD_X, HAIRLINE, SIDEBAR_PAD_X, SIDEBAR_PAD_Y,
    SIDEBAR_ROW_GAP, SIDEBAR_ROW_H, SIDEBAR_ROW_PAD_X, SIDEBAR_ROW_RADIUS, SIDEBAR_W, TITLEBAR_H,
    TITLEBAR_PAD_X, TITLEBAR_TRAFFIC_INSET, draw_text, text_width,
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
        // The content scrolls **under** the drawn titlebar and footer, as §2 shows it.
        // AppKit's own inset guessing would fight this, so it is switched off.
        unsafe { scroll.setAutomaticallyAdjustsContentInsets(false) };
        scroll.setContentInsets(NSEdgeInsets {
            top: TITLEBAR_H,
            left: 0.0,
            bottom: FOOTER_H,
            right: 0.0,
        });
        scroll.setDocumentView(Some(&document));

        let sidebar = SidebarView::new(mtm, &document, &scroll);
        let titlebar = BandView::new(mtm, true);
        let footer = BandView::new(mtm, false);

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
        if let Some(scroll) = self.ivars().scroll.borrow().as_ref() {
            scroll.setFrame(NSRect::new(
                NSPoint::new(SIDEBAR_W + CONTENT_PAD_X, 0.0),
                NSSize::new(
                    (bounds.size.width - SIDEBAR_W - 2.0 * CONTENT_PAD_X).max(1.0),
                    bounds.size.height,
                ),
            ));
        }
        // The document lays out against the clip view's width, so it has to be told when
        // that width changes — a resize moves the scroll view's frame, not the document's.
        if let Some(document) = self.ivars().document.borrow().as_ref() {
            document.setNeedsLayout(true);
        }
        for (index, band) in self.ivars().bands.borrow().iter().enumerate() {
            let (y, h) = if index == 0 {
                (0.0, TITLEBAR_H)
            } else {
                (bounds.size.height - FOOTER_H, FOOTER_H)
            };
            band.setFrame(NSRect::new(
                NSPoint::new(0.0, y),
                NSSize::new(bounds.size.width, h),
            ));
        }
        if let Some(sidebar) = self.ivars().sidebar.borrow().as_ref() {
            sidebar.setFrame(NSRect::new(
                NSPoint::new(0.0, TITLEBAR_H),
                NSSize::new(
                    SIDEBAR_W,
                    (bounds.size.height - TITLEBAR_H - FOOTER_H).max(1.0),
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
            let section = self
                .ivars()
                .sidebar
                .borrow()
                .as_ref()
                .map_or(Section::Appearance, |s| s.section());
            mt_gpu::settings_store::shared()
                .borrow_mut()
                .reset_section(section);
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
    selected: RefCell<Section>,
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
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SidebarIvars {
            document: document.retain(),
            scroll: scroll.retain(),
            selected: RefCell::new(Section::Appearance),
            palette: RefCell::new(Palette::for_theme(&super::current_theme())),
        });
        unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] }
    }

    pub(crate) fn retheme(&self) {
        *self.ivars().palette.borrow_mut() = Palette::for_theme(&super::current_theme());
        self.setNeedsDisplay(true);
    }

    #[must_use]
    pub(crate) fn section(&self) -> Section {
        *self.ivars().selected.borrow()
    }

    fn row_frame(index: usize, width: f64) -> NSRect {
        NSRect::new(
            NSPoint::new(
                SIDEBAR_PAD_X,
                SIDEBAR_PAD_Y + index as f64 * (SIDEBAR_ROW_H + SIDEBAR_ROW_GAP),
            ),
            NSSize::new((width - 2.0 * SIDEBAR_PAD_X).max(1.0), SIDEBAR_ROW_H),
        )
    }

    fn draw(&self) {
        let width = self.bounds().size.width;
        let palette = self.ivars().palette.borrow();
        let selected = *self.ivars().selected.borrow();

        let eyebrow = fonts::body(fonts::EYEBROW_PT);
        draw_text(
            "SETTINGS",
            NSPoint::new(SIDEBAR_PAD_X + SIDEBAR_ROW_PAD_X, 0.0),
            &eyebrow,
            &palette.tier(0.30),
        );

        let font = fonts::body(fonts::LABEL_PT);
        for (index, section) in Section::ALL.into_iter().enumerate() {
            let rect = Self::row_frame(index, width);
            let on = section == selected;
            if on {
                Palette::wash(&palette.fg, 0.07).setFill();
                unsafe {
                    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                        rect,
                        SIDEBAR_ROW_RADIUS,
                        SIDEBAR_ROW_RADIUS,
                    )
                }
                .fill();
                // §3's dot: the selected row is named by its accent, not only by its fill.
                palette.accent.setFill();
                unsafe {
                    NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
                        NSPoint::new(rect.origin.x + 6.0, rect.origin.y + SIDEBAR_ROW_H / 2.0 - 2.0),
                        NSSize::new(4.0, 4.0),
                    ))
                }
                .fill();
            }
            let ink = if on {
                palette.tier(0.95)
            } else {
                palette.tier(0.58)
            };
            draw_text(
                section.title(),
                NSPoint::new(
                    rect.origin.x + SIDEBAR_ROW_PAD_X + 8.0,
                    rect.origin.y + (SIDEBAR_ROW_H - fonts::LABEL_PT) / 2.0 - 2.0,
                ),
                &font,
                &ink,
            );
        }
    }

    /// §3: the sidebar is a filter over one document, so picking a section scrolls to it.
    fn pick(&self, point: NSPoint) {
        let width = self.bounds().size.width;
        for (index, section) in Section::ALL.into_iter().enumerate() {
            let rect = Self::row_frame(index, width);
            if point.y >= rect.origin.y && point.y <= rect.origin.y + rect.size.height {
                *self.ivars().selected.borrow_mut() = section;
                self.setNeedsDisplay(true);
                if let Some(top) = self.ivars().document.top_of(section) {
                    // Land the eyebrow at the top of the visible column, under the
                    // titlebar's inset — not at the top of the document, which is what
                    // "scroll to section" used to do.
                    let target = NSPoint::new(0.0, (top - super::CONTENT_PAD_TOP).max(0.0));
                    self.ivars().document.scrollPoint(target);
                    self.ivars().scroll.reflectScrolledClipView(
                        &self.ivars().scroll.contentView(),
                    );
                }
                return;
            }
        }
    }
}

pub struct BandIvars {
    /// True for the titlebar, false for the footer.
    top: bool,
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
    fn new(mtm: MainThreadMarker, top: bool) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(BandIvars {
            top,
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
            let title_font = fonts::medium(fonts::LABEL_PT);
            let y = (bounds.size.height - fonts::LABEL_PT) / 2.0 - 2.0;
            // Clear of the real close/minimise/zoom buttons; §2 drew a panel with none.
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
                NSPoint::new(bounds.size.width - TITLEBAR_PAD_X - w, y + 1.0),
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
        // §7: the file is the source of truth, so the footer says which file.
        draw_text(
            &path,
            NSPoint::new(FOOTER_PAD_X, y),
            &note_font,
            &palette.tier(0.34),
        );
        let note = "\u{2318}\u{21e7}R reset section \u{00b7} \u{2318}, close";
        let w = text_width(note, &note_font, &palette.fg);
        draw_text(
            note,
            NSPoint::new(bounds.size.width - FOOTER_PAD_X - w, y),
            &note_font,
            &palette.tier(0.34),
        );
    }
}
