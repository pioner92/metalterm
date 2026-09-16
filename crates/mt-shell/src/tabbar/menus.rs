//! Short-lived native menus: a tab's context menu and the complete tab list.

use super::*;

impl TabHeaderView {
    pub(super) fn tab_context_menu(&self, index: usize) -> Option<Retained<NSMenu>> {
        // Every item carries the clicked stable TabId, so the menu needs no selection
        // change. Selecting here switched tabs (and restored a full drawable) merely to
        // show a menu, which neither Safari nor Finder does for a background tab.
        let id = self.ivars().tab_ids.borrow().get(index).copied()?;
        let mtm = MainThreadMarker::new()?;
        let menu = NSMenu::new(mtm);
        self.add_tab_menu_item(
            &menu,
            mtm,
            crate::tabmenu::RENAME_TITLE,
            sel!(renameContextTab:),
            id,
        );
        self.add_tab_menu_item(&menu, mtm, COPY_TAB_LINK, sel!(copyContextTabLink:), id);
        self.add_move_tab_submenu(&menu, mtm, id);
        self.add_tab_menu_item(
            &menu,
            mtm,
            MOVE_TAB_TO_NEW_WINDOW,
            sel!(moveContextTabToNewWindow:),
            id,
        );
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        self.add_tab_menu_item(&menu, mtm, CLOSE_TAB, sel!(closeContextTab:), id);
        self.add_tab_menu_item(
            &menu,
            mtm,
            CLOSE_OTHER_TABS,
            sel!(closeOtherContextTabs:),
            id,
        );
        Some(menu)
    }

    /// Opens a short-lived native menu containing the full, untruncated label of every
    /// tab. AppKit supplies scrolling, arrows, Return/Escape and type-to-select even for
    /// 50+ rows; no panel, timer, renderer, or cached duplicate list survives dismissal.
    /// Works from any header state, including the hidden single-tab strip: the menu
    /// path anchors at plus (or chevron when visible) without requiring drop state.
    pub(crate) fn show_all_tabs(&self) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some((menu, _selected_item)) = self.build_all_tabs_menu(mtm) else {
            return false;
        };
        // Drop every RefCell borrow before AppKit enters modal menu tracking: a PTY can
        // close or rename a tab while the menu is open. Items carry stable TabIds, so a
        // vanished row becomes a safe no-op instead of selecting its replacement index.
        menu.update();
        let anchor = {
            let layout = self.ivars().layout.borrow();
            let rect = if layout.overview_rect().width > 0.0 {
                layout.overview_rect()
            } else {
                layout.plus_rect()
            };
            let menu_width = menu.size().width;
            NSPoint::new(
                (rect.right() - menu_width)
                    .clamp(8.0, (self.bounds().size.width - menu_width - 8.0).max(8.0)),
                rect.bottom() + 4.0 * crate::settings_ui::zoom(),
            )
        };
        self.ivars().overview_menu_open.set(true);
        *self.ivars().overview_menu.borrow_mut() = Some(menu.clone());
        self.invalidate();
        self.displayIfNeeded();
        let shown: bool = unsafe {
            msg_send![
                &*menu,
                popUpMenuPositioningItem: std::ptr::null::<NSMenuItem>(),
                atLocation: anchor,
                inView: self
            ]
        };
        self.ivars().overview_menu.borrow_mut().take();
        self.ivars().overview_menu_open.set(false);
        self.invalidate();
        shown
    }

    pub(crate) fn reveal_selected(&self) -> bool {
        let Some(selected) = self.ivars().selected.get() else {
            return false;
        };
        let changed = self.ivars().layout.borrow_mut().scroll_to_visible(selected);
        if changed {
            self.sync_accessibility_frames();
            self.sync_status_animation();
            self.invalidate();
        }
        changed
    }

    pub(super) fn build_all_tabs_menu(
        &self,
        mtm: MainThreadMarker,
    ) -> Option<(Retained<NSMenu>, Option<Retained<NSMenuItem>>)> {
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("All Tabs"));
        let selected_id = self.ivars().selected_id.get();
        let mut selected_item = None;
        {
            let labels = self.ivars().labels.borrow();
            let ids = self.ivars().tab_ids.borrow();
            if labels.is_empty() || labels.len() != ids.len() {
                return None;
            }
            let layout = self.ivars().layout.borrow();
            let strip = layout.strip_rect();
            for (index, (id, label)) in ids.iter().copied().zip(labels.iter()).enumerate() {
                let Ok(tag) = isize::try_from(id.raw()) else {
                    continue;
                };
                let label = if label.is_empty() {
                    "Untitled Terminal Tab"
                } else {
                    label
                };
                let hidden = layout
                    .tabs()
                    .get(index)
                    .is_none_or(|tab| tab.rect.x < strip.x || tab.rect.right() > strip.right());
                let title = if hidden {
                    format!("{label} — hidden")
                } else {
                    label.to_owned()
                };
                let key = if index < 8 {
                    char::from_digit((index + 1) as u32, 10)
                        .map(|value| value.to_string())
                        .unwrap_or_default()
                } else if index + 1 == labels.len() {
                    String::from("9")
                } else {
                    String::new()
                };
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        &NSString::from_str(&title),
                        Some(sel!(selectListedTab:)),
                        &NSString::from_str(&key),
                    )
                };
                item.setTag(tag);
                unsafe { item.setTarget(Some(self.as_ref())) };
                if selected_id == Some(id) {
                    item.setState(NSControlStateValueOn);
                    selected_item = Some(item.clone());
                }
                menu.addItem(&item);
            }
        }
        Some((menu, selected_item))
    }

    pub(super) fn add_tab_menu_item(
        &self,
        menu: &NSMenu,
        mtm: MainThreadMarker,
        title: &str,
        action: objc2::runtime::Sel,
        id: TabId,
    ) {
        let Ok(tag) = isize::try_from(id.raw()) else {
            return;
        };
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(""),
            )
        };
        item.setTag(tag);
        unsafe { item.setTarget(Some(self.as_ref())) };
        menu.addItem(&item);
    }

    /// Builds `Move Tab to Window ▸` for the tab context menu. The submenu lists every
    /// other live terminal window by title; stale windows resolve to a no-op in the
    /// shared transfer transaction, so the menu needs no lifetime tracking.
    pub(super) fn add_move_tab_submenu(&self, menu: &NSMenu, mtm: MainThreadMarker, id: TabId) {
        let Some(window) = self.window() else {
            return;
        };
        let targets = crate::tabmenu::move_targets(mtm, &window);
        if targets.is_empty() {
            return;
        }
        let submenu = NSMenu::initWithTitle(
            NSMenu::alloc(mtm),
            &NSString::from_str(crate::tabmenu::MOVE_TAB_TITLE),
        );
        for target in targets {
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &NSString::from_str(&target.title),
                    Some(sel!(moveContextTabToWindow:)),
                    &NSString::from_str(""),
                )
            };
            item.setTag(target.number);
            crate::tabmenu::set_move_menu_tab_id(&item, id);
            unsafe { item.setTarget(Some(self.as_ref())) };
            submenu.addItem(&item);
        }
        let holder = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(crate::tabmenu::MOVE_TAB_TITLE),
                None,
                &NSString::from_str(""),
            )
        };
        holder.setSubmenu(Some(&submenu));
        menu.addItem(&holder);
    }
}
