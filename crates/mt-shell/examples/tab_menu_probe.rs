//! Offscreen probe: can the app own the context menu that a right-click on a *native tab*
//! puts up?
//!
//! The owner asked for a `Rename` entry in "the tab's context menu". The tab bar is
//! AppKit's, not ours — `NSWindowTab` exposes `title`, `toolTip` and `accessoryView` and
//! nothing about menus — so whether that entry is reachable at all is a measurement, not a
//! design decision. What is measured:
//!
//!   1. the titlebar view hierarchy a tab group actually builds, class by class;
//!   2. what `menuForEvent:` on the tab-bar view returns for a right-click — i.e. the menu
//!      macOS would show;
//!   3. whether setting `menu` on that view changes the answer. `NSView`'s default
//!      `menuForEvent:` returns `self.menu`, so a private subclass that overrides it wins
//!      and the entry is unreachable; one that does not, loses, and the entry is ours.
//!
//! Throwaway, and the same shape as `tab_close_probe`: `Prohibited` activation policy, so
//! the app cannot come forward and nothing is typed into anything.
//!
//! Run: `cargo run -p mt-shell --example tab_menu_probe`

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{ClassType, MainThreadOnly, Message, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSEvent,
    NSEventModifierFlags, NSEventType, NSMenu, NSMenuItem, NSView, NSWindow, NSWindowOrderingMode,
    NSWindowStyleMask, NSWindowTabbingMode,
};
use objc2_foundation::{MainThreadMarker, NSDate, NSPoint, NSRect, NSRunLoop, NSSize, NSString};

/// The same tabbing identifier and style mask `app::make_window` gives a real terminal.
fn make_window(mtm: MainThreadMarker, title: &str) -> Retained<NSWindow> {
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(600.0, 400.0));
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    window.setTitle(&NSString::from_str(title));
    window.setTabbingMode(NSWindowTabbingMode::Preferred);
    window.setTabbingIdentifier(&NSString::from_str("metalterm-terminal"));
    unsafe { window.setReleasedWhenClosed(false) };
    window
}

fn pump(seconds: f64) {
    let until = NSDate::dateWithTimeIntervalSinceNow(seconds);
    NSRunLoop::mainRunLoop().runUntilDate(&until);
}

fn class_name(view: &NSView) -> String {
    let obj: &AnyObject = view.as_ref();
    obj.class().name().to_string_lossy().into_owned()
}

/// Every view under `root`, deepest last, with the tab-bar candidates called out.
fn walk(view: &NSView, depth: usize, found: &mut Vec<Retained<NSView>>) {
    let name = class_name(view);
    let frame = view.frame();
    println!(
        "{:indent$}{name} [{:.0} {:.0} {:.0}×{:.0}]",
        "",
        frame.origin.x,
        frame.origin.y,
        frame.size.width,
        frame.size.height,
        indent = depth * 2,
    );
    if name.contains("TabBar") || name.contains("TabButton") || name.contains("TabOverview") {
        found.push(view.retain());
    }
    for sub in view.subviews().iter() {
        walk(&sub, depth + 1, found);
    }
}

/// A right-mouse-down at the centre of `view`, in the window coordinates `menuForEvent:`
/// expects.
fn right_click_in(view: &NSView, window: &NSWindow) -> Option<Retained<NSEvent>> {
    let bounds = view.bounds();
    let centre = NSPoint::new(bounds.size.width * 0.5, bounds.size.height * 0.5);
    let in_window = view.convertPoint_toView(centre, None);
    {
        NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            NSEventType::RightMouseDown,
            in_window,
            NSEventModifierFlags::empty(),
            0.0,
            window.windowNumber(),
            None,
            0,
            1,
            0.0,
        )
    }
}

fn describe(menu: Option<&NSMenu>) -> String {
    let Some(menu) = menu else {
        return "<nil>".to_string();
    };
    let items: Vec<String> = menu
        .itemArray()
        .iter()
        .map(|item| item.title().to_string())
        .collect();
    format!("{:?} ({} items)", items, items.len())
}

/// Does this view's class override `menuForEvent:`, or does it inherit `NSView`'s?
fn overrides_menu_for_event(view: &NSView) -> bool {
    let obj: &AnyObject = view.as_ref();
    let imp = |class: &objc2::runtime::AnyClass| {
        class
            .instance_method(objc2::sel!(menuForEvent:))
            .map(objc2::runtime::Method::implementation)
    };
    match (imp(obj.class()), imp(NSView::class())) {
        (Some(actual), Some(base)) => !std::ptr::fn_addr_eq(actual, base),
        (None, None) => false,
        _ => true,
    }
}

/// The tab bar dies when a group drops to one window. Does the menu — and an item added to
/// it — come back when a new tab rebuilds the bar?
fn rebuild_check(mtm: MainThreadMarker, one: &Retained<NSWindow>) {
    let menu_of = |window: &NSWindow| -> Option<Retained<NSMenu>> {
        let host = window.tabGroup()?.selectedWindow()?;
        let content = host.contentView()?;
        let frame_view = unsafe { content.superview() }?;
        let mut found = Vec::new();
        walk_quiet(&frame_view, &mut found);
        let bar = found.into_iter().next()?;
        let event = right_click_in(&bar, &host)?;
        bar.menuForEvent(&event)
    };

    let before = menu_of(one).map(|m| (Retained::as_ptr(&m) as usize, describe(Some(&m))));
    println!("== rebuild: menu before close {before:?}");

    // Drop to one window: the bar goes away.
    let group = one.tabGroup().expect("group");
    let others: Vec<Retained<NSWindow>> = group
        .windows()
        .iter()
        .filter(|w| w.windowNumber() != one.windowNumber())
        .collect();
    for window in others {
        window.close();
    }
    pump(0.6);
    println!("== rebuild: bar while alone {:?}", menu_of(one).is_some());

    // A new tab rebuilds it.
    let three = make_window(mtm, "tab-three");
    one.addTabbedWindow_ordered(&three, NSWindowOrderingMode::Above);
    three.makeKeyAndOrderFront(None);
    pump(0.8);
    let after = menu_of(one).map(|m| (Retained::as_ptr(&m) as usize, describe(Some(&m))));
    println!("== rebuild: menu after reopen {after:?}");
    println!(
        "== rebuild: same instance {:?}",
        match (&before, &after) {
            (Some((a, _)), Some((b, _))) => Some(a == b),
            _ => None,
        }
    );
}

/// The first group's identifier, stashed by `main` before the second is built.
fn one_identifier() -> Option<String> {
    FIRST_IDENTIFIER.with(|slot| slot.borrow().clone())
}

thread_local! {
    static FIRST_IDENTIFIER: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// Two independent tab groups: do they share the one menu, or get one each?
///
/// This decides whether `install`'s per-window `DONE` cache is enough. If the menu is
/// global, a second group finds the item already there. If it is per group, the second
/// group's windows are not in `DONE` yet, so `install` runs for them anyway — but only if
/// the reading below says so.
fn second_group_check(mtm: MainThreadMarker) {
    let menu_of = |window: &NSWindow| -> Option<Retained<NSMenu>> {
        let host = window.tabGroup()?.selectedWindow()?;
        let content = host.contentView()?;
        let frame_view = unsafe { content.superview() }?;
        let mut found = Vec::new();
        walk_quiet(&frame_view, &mut found);
        let bar = found.into_iter().next()?;
        let event = right_click_in(&bar, &host)?;
        bar.menuForEvent(&event)
    };

    let a = make_window(mtm, "second-a");
    let b = make_window(mtm, "second-b");
    // `app::open_window`'s trick: shown in `Preferred` mode with the same tabbing
    // identifier, AppKit folds this straight into the existing group instead of starting a
    // new one — which is what a first version of this probe measured by accident.
    a.setTabbingMode(NSWindowTabbingMode::Disallowed);
    a.makeKeyAndOrderFront(None);
    a.setTabbingMode(NSWindowTabbingMode::Preferred);
    pump(0.4);
    a.addTabbedWindow_ordered(&b, NSWindowOrderingMode::Above);
    b.makeKeyAndOrderFront(None);
    pump(0.8);
    println!(
        "== group identifiers: first {:?} second {:?}",
        one_identifier(),
        a.tabGroup().map(|g| g.identifier().to_string())
    );
    println!(
        "== second group: {:?} windows · menu {:?}",
        a.tabGroup().map(|g| g.windows().len()),
        menu_of(&a).map(|m| (Retained::as_ptr(&m) as usize, describe(Some(&m))))
    );
}

/// Why is `Rename Tab…` grey? Runs the *shipped* install, then asks the menu what AppKit
/// would ask it: is there a target, does the target answer the action, does the item come
/// back enabled from `update`, and is there a delegate in the way.
fn enabled_check(mtm: MainThreadMarker) {
    let a = make_window(mtm, "enabled-a");
    let b = make_window(mtm, "enabled-b");
    a.setTabbingMode(NSWindowTabbingMode::Disallowed);
    a.makeKeyAndOrderFront(None);
    a.setTabbingMode(NSWindowTabbingMode::Preferred);
    pump(0.4);
    a.addTabbedWindow_ordered(&b, NSWindowOrderingMode::Above);
    b.makeKeyAndOrderFront(None);
    pump(0.8);

    // `install` is crate-private; this is the same two calls it makes.
    let titles = mt_shell::tabmenu::context_menu_titles(&b);
    println!("== enabled: titles before install {titles:?}");

    let Some(host) = a.tabGroup().and_then(|g| g.selectedWindow()) else {
        println!("== enabled: no host");
        return;
    };
    // The *host* window's titlebar — the bar lives only there, not in every window of the
    // group. Reading `a`'s was the first version and found nothing.
    let Some(frame_view) = host.contentView().and_then(|c| unsafe { c.superview() }) else {
        println!("== enabled: no theme frame");
        return;
    };
    let mut bars = Vec::new();
    walk_quiet(&frame_view, &mut bars);
    let Some(bar) = bars.into_iter().next() else {
        println!("== enabled: no bar");
        return;
    };
    let Some(event) = right_click_in(&bar, &host) else {
        return;
    };
    let Some(menu) = bar.menuForEvent(&event) else {
        println!("== enabled: no menu");
        return;
    };

    // Install our own item here, then watch the target across a second `menuForEvent:`.
    let title = NSString::from_str("Probe Rename");
    if menu.indexOfItemWithTitle(&title) < 0 {
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &title,
                Some(objc2::sel!(renameTab:)),
                &NSString::from_str(""),
            )
        };
        // Any object that answers the selector will do for the reading; what is being
        // measured is whether the target *stays* ours.
        let mine = NSObject::new();
        unsafe { item.setTarget(Some(&mine)) };
        std::mem::forget(mine.clone());
        menu.addItem(&item);
        let read_back: *mut AnyObject = unsafe { msg_send![&*item, target] };
        println!(
            "== retarget: right after setTarget → {}",
            target_name(read_back)
        );
    }
    let index0 = menu.indexOfItemWithTitle(&title);
    let ours = menu.itemAtIndex(index0).expect("our item");

    // Ask each tab button for the menu, exactly as a right-click on that button does.
    let mut buttons = Vec::new();
    descendants_named(&bar, "NSTabButton", &mut buttons);
    buttons.sort_by(|a, b| {
        let x = |v: &NSView| v.convertPoint_toView(NSPoint::new(0.0, 0.0), None).x;
        x(a).total_cmp(&x(b))
    });
    let group_titles: Vec<String> = a
        .tabGroup()
        .map(|g| g.windows().iter().map(|w| w.title().to_string()).collect())
        .unwrap_or_default();
    println!("== retarget: group order {group_titles:?}");
    for (i, button) in buttons.iter().enumerate() {
        let Some(ev) = right_click_in(button, &host) else {
            continue;
        };
        let _ = button.menuForEvent(&ev);
        let t: *mut AnyObject = unsafe { msg_send![&*ours, target] };
        let close: *mut AnyObject = unsafe { msg_send![&*menu.itemAtIndex(0).unwrap(), target] };
        println!(
            "== retarget: after menuForEvent on button {i} → ours {} · Close Tab {}",
            target_name(t),
            target_name(close)
        );
    }

    println!("== enabled: items {}", describe(Some(&menu)));
    let delegate: *mut AnyObject = unsafe { msg_send![&*menu, delegate] };
    println!("== enabled: menu delegate {:?}", delegate);
    let index = menu.indexOfItemWithTitle(&NSString::from_str("Rename Tab…"));
    println!("== enabled: item index {index}");
    if index < 0 {
        return;
    }
    let Some(item) = menu.itemAtIndex(index) else {
        return;
    };
    let target: *mut AnyObject = unsafe { msg_send![&*item, target] };
    println!("== enabled: target {:?}", target);
    if !target.is_null() {
        let class: &objc2::runtime::AnyClass = unsafe { (*target).class() };
        let answers_action: bool =
            unsafe { msg_send![&*target, respondsToSelector: objc2::sel!(renameTab:)] };
        let answers_validate: bool =
            unsafe { msg_send![&*target, respondsToSelector: objc2::sel!(validateMenuItem:)] };
        println!(
            "== enabled: target class {} · answers renameTab: {answers_action} · validateMenuItem: {answers_validate}",
            class.name().to_string_lossy()
        );
    }
    println!("== enabled: isEnabled before update {}", item.isEnabled());
    menu.update();
    println!("== enabled: isEnabled after update  {}", item.isEnabled());
    println!("== enabled: menu autoenables {}", menu.autoenablesItems());
}

/// An object's class name, or its window title when it is a window — enough to tell *which*
/// window AppKit retargeted an item to.
fn target_name(target: *mut AnyObject) -> String {
    if target.is_null() {
        return "<nil>".to_string();
    }
    let class = unsafe { (*target).class() };
    let name = class.name().to_string_lossy().into_owned();
    let is_window: bool = unsafe { msg_send![&*target, isKindOfClass: objc2::class!(NSWindow)] };
    if is_window {
        let window: &NSWindow = unsafe { &*target.cast() };
        return format!("{name}({})", window.title());
    }
    name
}

/// Every view under `root` whose class is `class`.
fn descendants_named(root: &NSView, class: &str, out: &mut Vec<Retained<NSView>>) {
    if class_name(root) == class {
        out.push(root.retain());
    }
    for sub in root.subviews().iter() {
        descendants_named(&sub, class, out);
    }
}

/// `walk` without the printing, collecting only `NSTabBar`.
fn walk_quiet(view: &NSView, found: &mut Vec<Retained<NSView>>) {
    if class_name(view) == "NSTabBar" {
        found.push(view.retain());
    }
    for sub in view.subviews().iter() {
        walk_quiet(&sub, found);
    }
}

fn main() {
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);

    let one = make_window(mtm, "tab-one");
    let two = make_window(mtm, "tab-two");
    one.makeKeyAndOrderFront(None);
    one.addTabbedWindow_ordered(&two, NSWindowOrderingMode::Above);
    two.makeKeyAndOrderFront(None);
    // The tab bar is built on a run-loop turn, not inside `addTabbedWindow:`.
    pump(0.6);

    println!(
        "== tab group: {:?}",
        one.tabGroup().map(|g| g.windows().len())
    );
    println!("== NSWindowTab.title before: {}", one.tab().title());
    one.tab().setTitle(Some(&NSString::from_str("renamed-tab")));
    println!(
        "== NSWindowTab.title after setTitle: {} · window.title still {}",
        one.tab().title(),
        one.title()
    );

    // The tab bar is built into the *selected* window's titlebar, not into every window
    // of the group — walking the wrong one finds an ordinary titlebar and reports nothing.
    let host = one
        .tabGroup()
        .and_then(|g| g.selectedWindow())
        .unwrap_or_else(|| one.clone());
    println!("== walking {}", host.title());
    // Does the window's own title win back the tab label once it is set explicitly? That
    // decides whether a pinned rename must also stop `sync_window_title`, or can sit on the
    // tab alone.
    one.setTitle(&NSString::from_str("tab-one-changed"));
    pump(0.3);
    println!(
        "== after window.setTitle: tab.title {} · window.title {}",
        one.tab().title(),
        one.title()
    );

    // Does clearing the pin hand the label back to the window title? That is the "undo the
    // rename" path, and it is either one call or a whole piece of state of its own.
    one.tab().setTitle(None);
    pump(0.2);
    println!(
        "== after tab.setTitle(nil): tab.title {}",
        one.tab().title()
    );
    one.setTitle(&NSString::from_str("tab-one-again"));
    pump(0.2);
    println!(
        "== and after another window.setTitle: tab.title {}",
        one.tab().title()
    );

    let Some(content) = host.contentView() else {
        println!("no content view");
        return;
    };
    let Some(frame_view) = (unsafe { content.superview() }) else {
        println!("no theme frame");
        return;
    };
    println!("== titlebar hierarchy");
    let mut candidates = Vec::new();
    walk(&frame_view, 0, &mut candidates);

    // Do the tab buttons come out in the same order as `tabGroup.windows()`? A rename has
    // to map the button under the cursor back to a window, and that is the mapping.
    if let Some(group) = one.tabGroup() {
        let mut buttons: Vec<_> = candidates
            .iter()
            .filter(|v| class_name(v) == "NSTabButton")
            .cloned()
            .collect();
        buttons.sort_by(|a, b| a.frame().origin.x.total_cmp(&b.frame().origin.x));
        let by_x: Vec<String> = buttons
            .iter()
            .map(|b| format!("{:.0}", b.frame().origin.x))
            .collect();
        let windows: Vec<String> = group
            .windows()
            .iter()
            .map(|w| w.title().to_string())
            .collect();
        println!("== buttons left-to-right at x {by_x:?} · group order {windows:?}");
    }

    println!("== candidates: {}", candidates.len());
    for view in &candidates {
        let name = class_name(view);
        let Some(event) = right_click_in(view, &host) else {
            println!("{name}: could not synthesise an event");
            continue;
        };
        if let Some(m) = view.menuForEvent(&event) {
            // Whether AppKit validates the items of its own tab menu. If it does not,
            // `validateMenuItem:` never runs and the clicked-tab capture needs another hook.
            println!("{name}:   autoenablesItems: {}", m.autoenablesItems());
        }
        let before = view.menuForEvent(&event);
        println!(
            "{name}: overrides menuForEvent: {} · system menu {}",
            overrides_menu_for_event(view),
            describe(before.as_deref()),
        );

        let ours = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("probe"));
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("Rename…"),
                None,
                &NSString::from_str(""),
            )
        };
        ours.addItem(&item);
        unsafe { view.setMenu(Some(&ours)) };
        let after = view.menuForEvent(&event);
        println!("{name}:   after setMenu: {}", describe(after.as_deref()));

        // The system menu is an object AppKit hands back. If the same instance comes back
        // on every call, an item appended to it is on the menu the tab actually shows —
        // a public-API rename with no swizzling. If it is rebuilt per call, it is not.
        if let Some(system) = view.menuForEvent(&event) {
            let again = view.menuForEvent(&event);
            let same = again
                .as_deref()
                .is_some_and(|m| std::ptr::eq(m as *const NSMenu, &*system as *const NSMenu));
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &NSString::from_str("Rename…"),
                    None,
                    &NSString::from_str(""),
                )
            };
            system.addItem(&item);
            let third = view.menuForEvent(&event);
            println!(
                "{name}:   same menu instance across calls: {same} · appended item survives: {}",
                describe(third.as_deref()),
            );
        }
    }

    FIRST_IDENTIFIER.with(|slot| {
        *slot.borrow_mut() = one.tabGroup().map(|g| g.identifier().to_string());
    });
    rebuild_check(mtm, &one);
    second_group_check(mtm);
    enabled_check(mtm);
}
