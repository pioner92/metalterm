use super::*;

/// One compositor transaction for every terminal whose bounds an `NSSplitView` divider
/// nudge changes. Display links are absent only for the duration of the menu action, so
/// there is no steady-state cost.
struct SplitResizeTransaction {
    panes: Vec<(Retained<TerminalView>, bool)>,
    open: bool,
}

impl SplitResizeTransaction {
    fn begin(panes: Vec<Retained<TerminalView>>) -> Self {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        // Make the guard live before borrowing a renderer or changing a layer. A panic in
        // either operation now commits the CA transaction and restores every display link
        // already recorded instead of stranding a half-open resize.
        let mut transaction = Self {
            panes: Vec::with_capacity(panes.len()),
            open: true,
        };
        for pane in panes {
            let was_running = pane.suspend_display_link_for_split_resize();
            transaction.panes.push((pane, was_running));
        }
        for (pane, _) in &transaction.panes {
            pane.set_split_resize_transactional(true);
        }
        transaction
    }

    fn present(mut self) {
        // `setPosition:` has already driven `setFrameSize:` on the leaves. Asking once
        // more after the whole nested layout settled is cheap when the dimensions agree,
        // and ensures an intermediate ancestor layout is never what gets presented.
        for (pane, _) in &self.panes {
            pane.resize_drawable();
            pane.present_split_resize_frame();
        }
        self.finish();
    }

    fn finish(&mut self) {
        if !self.open {
            return;
        }
        CATransaction::commit();
        self.open = false;
        for (pane, was_running) in &self.panes {
            pane.set_split_resize_transactional(false);
            pane.resume_display_link_after_split_resize(*was_running);
        }
    }
}

impl Drop for SplitResizeTransaction {
    fn drop(&mut self) {
        // Restore every link even if AppKit raises while moving or laying out the split.
        self.finish();
    }
}

impl TerminalView {
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn split_right_for_probe(&self) {
        self.split_terminal(SplitAxis::Vertical, SplitSide::After);
    }

    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn equalize_splits_for_probe(&self) {
        self.equalize_splits();
    }

    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn is_only_pane_for_probe(&self) -> bool {
        self.is_only_pane()
    }

    /// `MT_SPLITS=n` splits n times at startup and prints how many panes came out.
    ///
    /// Bring-up only, for the same reason `MT_SETTINGS_WINDOW` exists: ⌘D is a chord, and
    /// what it does is an AppKit *ownership* question — whether the previous split view
    /// stayed alive — which no unit test in this crate can reach. `panes 3` after two
    /// splits is the whole assertion; the bug this was written for printed `panes 2`.
    pub(crate) fn split_for_bring_up(&self, count: usize) {
        for _ in 0..count {
            self.split_terminal(SplitAxis::Vertical, SplitSide::After);
        }
        // SAFETY: main thread, and reading the view tree mutates nothing.
        let panes = unsafe { self.superview() }
            .and_then(|view| view.downcast::<NSSplitView>().ok())
            .map_or(1, |split| split.subviews().len());
        println!("panes {panes}");
        use std::io::Write;
        let _ = std::io::stdout().flush();
    }

    /// Splits *this pane*: a second terminal inside its rectangle, drawing through the same context —
    /// same device, same pipelines, same 16 MB glyph atlas. Panes elsewhere in the window
    /// are not touched, so two splits give three terminals, as they do in every other
    /// terminal that splits.
    ///
    /// # Ownership
    ///
    /// Every step below either hands a view to a new owner before the old one lets go, or
    /// holds it here in between. Getting that wrong does not crash — it silently drops a
    /// pane with a live `Session` and a running child in it.
    ///
    /// The pane is the window container's root (`SplitPlacement::ContentView`):
    /// 1. `split` is created: the local `Retained` is its only owner.
    /// 2. The stable container stages and retains `split` above `self`; both are still in
    ///    the same window hierarchy.
    /// 3. `split.addSubview(self)` retains `self` while the container releases it as a
    ///    direct child. The pane never has a nil window between those owners.
    /// 4. The local `split` drops on return; the container owns it as its pane root.
    ///
    /// The pane sits in a split already (`SplitPlacement::InParentSplit`):
    /// 1. `self.retain()` — an owner of this pane that belongs to this function, so no
    ///    step below can be the last release. The parent split is *not* the pane's only
    ///    owner by luck of `app::LIVE_VIEWS`; that is not something to lean on.
    /// 2. `addSubview:positioned:relativeTo:` puts the new split into the parent directly
    ///    above the pane. The parent retains it, the local `Retained` still owns it, and no
    ///    view leaves the parent — so nothing is released here at all.
    /// 3. `split.addSubview(&me)` moves the pane one level down. The parent releases it;
    ///    the retain from step 1 and `split`'s new one both outlive that. Because the pane
    ///    leaves the slot below the new split, the split slides into the pane's old index —
    ///    every sibling keeps its position, and the parent's dividers keep theirs, because
    ///    the split was built with the pane's exact frame.
    /// 4. The local `split` drops on return; the parent owns it.
    ///
    /// The pane moves between two superviews that are both in the window, so its `window`
    /// never becomes nil and none of its per-window runtime (observers, model pump, display
    /// link) is torn down and rebuilt underneath it.
    ///
    /// `axis` orients the split and `side` decides which of its two slots the new pane
    /// takes. Both slots are inside the rectangle this pane already held, so neither the
    /// parent's dividers nor its other panes can tell the two apart.
    pub(super) fn split_terminal(&self, axis: SplitAxis, side: SplitSide) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Some(window) = self.window() else { return };
        if !crate::window_restore::can_split(&window, self) {
            eprintln!(
                "metalterm: pane split refused because the layout reached the restoration safety limit"
            );
            objc2_app_kit::NSBeep();
            return;
        }
        // A split changes the tree the maximized pane's saved dividers were measured
        // against, so the layout goes back first and the split happens in it. The
        // alternative — dropping the saved positions and splitting the collapsed layout —
        // loses the arrangement the user had and leaves panes at zero width in it.
        self.restore_maximized_in_window();

        let me: &NSView = self;
        let is_content_view = crate::window_background::tab_pane_root(self)
            .is_some_and(|content| std::ptr::eq(&*content, me));
        // A tab root pane's superview is its tab's `TabRootView` wrapper, so this is only
        // ever consulted for a pane that is not the tab root.
        let parent = unsafe { self.superview() };
        let parent_split = parent
            .as_deref()
            .and_then(|view| view.downcast_ref::<NSSplitView>());
        let index_in_parent = parent_split.and_then(|parent| {
            parent
                .subviews()
                .iter()
                .position(|sub| std::ptr::eq(&*sub, me))
        });

        let placement = split_placement(is_content_view, index_in_parent);
        if placement == SplitPlacement::Unknown {
            // Nothing is released on this path. Guessing where the result goes is what
            // loses a pane, so the split simply does not happen.
            eprintln!("metalterm: this terminal is not in a place that can be split");
            return;
        }

        // After the decision: a failed split must not have created a session first.
        let ctx = Rc::clone(self.ivars().renderer.borrow().context());
        let renderer = match Renderer::new(ctx, window.backingScaleFactor()) {
            Ok(renderer) => renderer,
            Err(error) => {
                eprintln!("metalterm: could not create split: {error}");
                return;
            }
        };
        let frame = match placement {
            // The window resizes its content view anyway; `bounds` is what the first split
            // has always used and what `adjustSubviews` below measures against.
            SplitPlacement::ContentView => self.bounds(),
            // In a parent, the split has to take over exactly the rectangle the pane held,
            // or the parent's dividers move.
            _ => self.frame(),
        };
        // The subclass, not a bare `NSSplitView`: its divider handles the header band and
        // keeps a usable drag target on either axis.
        // `close_pane` and `split_placement` reach a parent by downcasting to
        // `NSSplitView`, which a subclass still satisfies — asserted in `divider_probe`
        // rather than assumed, because both of those paths fail silently.
        let split = PaneSplitView::new(mtm, frame, axis.is_vertical());
        let second = TerminalView::new(mtm, frame, renderer);

        match placement {
            SplitPlacement::ContentView => {
                // Attach the new outer split before moving this pane into it. Both views
                // therefore belong to the same stable window container throughout, so
                // first responder, drag registrations and per-window observers never see
                // a transient `window == nil`.
                let staged = crate::window_background::stage_pane_root_for_view(self, &split);
                for view in in_order(side, self, &second) {
                    split.addSubview(view);
                }
                // Compatibility for external fixtures that still construct a bare
                // TerminalView content view. Shipped windows always take `staged`.
                if !staged {
                    window.setContentView(Some(&split));
                }
            }
            SplitPlacement::InParentSplit { index } => {
                // `parent_split` is `Some` for this arm by construction.
                let Some(parent) = parent_split else { return };
                // An owner of this pane that belongs to this function, held across both
                // moves below so neither can be the last release.
                let pane = self.retain();
                let pane_view: &NSView = &pane;
                let split_view: &NSView = &split;
                parent.addSubview_positioned_relativeTo(
                    split_view,
                    NSWindowOrderingMode::Above,
                    Some(pane_view),
                );
                // The pane leaves the parent on whichever of these two moves carries it,
                // and the split slides into its slot then — the order inside the new split
                // does not change that.
                for view in in_order(side, pane_view, &second) {
                    split.addSubview(view);
                }
                // The pane's slot is the split's slot now. A mismatch would mean a sibling
                // moved, and this is the one place that would ever be true.
                let landed = parent
                    .subviews()
                    .iter()
                    .position(|sub| std::ptr::eq(&*sub, split_view));
                if landed != Some(index) {
                    eprintln!(
                        "metalterm: split landed at {landed:?}, not in its pane's slot {index}"
                    );
                }
            }
            // Returned above, before a session was created for it.
            SplitPlacement::Unknown => return,
        }

        split.adjustSubviews();
        // The new split holds exactly two panes, so this is a half — but through the same
        // tested arithmetic every other divider goes through, rather than a second formula
        // that happens to agree at n = 2.
        even_dividers(&split);
        // A successful focus handoff already invalidates through
        // `becomeFirstResponder`; retain the explicit fallback only for the rare AppKit
        // refusal so one split normally emits exactly one dirty-state notification.
        let focus_invalidated = window.makeFirstResponder(Some(&second));
        // The new pane opens where this one is, which is what every terminal it competes
        // with does. Read before the new session starts, from this pane's OSC 7 state.
        let inherited = self.session_cwd();
        second.start_clock_in(inherited.as_deref().map(std::path::Path::new));
        second.start_display_link();
        crate::window_background::sync_new_tab_admission(&window);
        if !focus_invalidated {
            crate::app::invalidate_window_restoration(&window);
        }
    }

    /// Closes *this pane*, and reports whether it did. `false` means the pane is the
    /// window's whole content and `performClose:` has a window to close instead.
    ///
    /// # Ownership
    ///
    /// The mirror of `split_terminal`, and it earns the same care for the same reason:
    /// nothing here crashes when the order is wrong. It either drops a pane whose child is
    /// still running, or — the failure this whole path exists to avoid — leaves one alive
    /// that nothing draws any more. `app::LIVE_VIEWS` retains every pane, so a pane removed
    /// from the hierarchy and not taken off that list keeps its `Session`, keeps its child,
    /// stops draining the pty, and is regridded by every settings change for the life of
    /// the process. On screen that is indistinguishable from a pane that closed (7d0b59c).
    ///
    /// Common to every arm:
    /// 1. `self.retain()` — an owner of this pane belonging to this function, so no step
    ///    below can be the last release of the object running them.
    /// 2. `teardown_window_runtime` — display link invalidated, model pump flagged to
    ///    stop, window observers dropped, session closed. The same call `windowWillClose:`
    ///    makes, because a pane that closes on its own has exactly the same runtime to
    ///    take down.
    /// 3. `removeFromSuperview` — the parent releases the pane. Step 1 covers it.
    /// 4. `app::unregister_view` — *after* step 3, not before: removal makes the window
    ///    nil, which fires `viewDidMoveToWindow`, which is where registration happens.
    /// 5. The retain from step 1 is autoreleased rather than dropped, so the last release
    ///    cannot land while the object is still inside one of its own methods. The pane
    ///    deallocates on the run loop with its `Renderer` — which no longer carries a
    ///    `Session` for `Drop` to shut down, step 2 having already hung up on the child
    ///    (`SIGHUP`, then `SIGKILL` if it is still there 200 ms later) off the main thread.
    ///    Deallocation is no longer what reaps the child, only what frees the pixels.
    ///
    /// Then, by shape:
    ///
    /// The parent split is the stable container's pane root (`CollapseIntoContentView`):
    /// 6. The container stages and retains the survivor before AppKit removes it from the
    ///    old split. The empty split is then removed, while the window's actual content
    ///    view and background infrastructure remain untouched.
    ///
    /// The parent split sits in another split (`CollapseIntoGrandparent`):
    /// 6. `addSubview:positioned:relativeTo:` moves the survivor into the grandparent
    ///    directly above the parent. The grandparent retains it, the parent releases it,
    ///    and the local `Retained` spans the gap. Nothing leaves the window, so no pane in
    ///    the survivor's subtree sees its window go nil.
    /// 7. The survivor takes the parent's exact frame **before** the parent is removed:
    ///    that removal is what makes the grandparent lay out again, and a survivor still
    ///    carrying parent-relative geometry is how a neighbouring divider moves.
    /// 8. `parent.removeFromSuperview()` — the grandparent releases the parent, and the
    ///    survivor slides down into its slot, exactly as the new split slid into the
    ///    pane's slot in `split_terminal`.
    pub(crate) fn close_pane(&self) -> bool {
        let Some(window) = self.window() else {
            return false;
        };
        let tab_id = crate::window_background::tab_id_for_view(self);
        let was_selected_tab = crate::window_background::is_selected_tab_view(self);
        // Before the tree changes, for `split_terminal`'s reason: the saved dividers belong
        // to the layout as it stands. Restoring first also means a pane closed while
        // another is maximized gives the window back the arrangement it had, rather than
        // leaving panes collapsed to nothing with no chord left to un-collapse them.
        self.restore_maximized_in_window();

        let me: &NSView = self;
        let is_content_view = crate::window_background::tab_pane_root(self)
            .is_some_and(|content| std::ptr::eq(&*content, me));
        // A tab root pane's superview is its tab's `TabRootView` wrapper, so this is only
        // ever consulted for a pane that is not the tab root.
        let parent = unsafe { self.superview() };
        let parent_split = parent
            .as_deref()
            .and_then(|view| view.downcast_ref::<NSSplitView>());
        let siblings = parent_split.map(|parent| parent.subviews().len());
        let parent_is_content_view = parent_split.is_some_and(|split| {
            let split_view: &NSView = split;
            crate::window_background::tab_pane_root(self)
                .is_some_and(|content| std::ptr::eq(&*content, split_view))
        });
        let grandparent = parent_split.and_then(|split| unsafe { split.superview() });
        let grandparent_split = grandparent
            .as_deref()
            .and_then(|view| view.downcast_ref::<NSSplitView>());
        let parent_index = match (parent_split, grandparent_split) {
            (Some(split), Some(grand)) => {
                let split_view: &NSView = split;
                grand
                    .subviews()
                    .iter()
                    .position(|sub| std::ptr::eq(&*sub, split_view))
            }
            _ => None,
        };

        let removal = pane_removal(
            is_content_view,
            siblings,
            parent_is_content_view,
            parent_index,
        );
        match removal {
            // Nothing to close but the window, which is not this method's to close.
            PaneRemoval::LastPane => return false,
            PaneRemoval::Unknown => {
                eprintln!(
                    "metalterm: this terminal is not in a place that can be closed on its own"
                );
                return true;
            }
            _ => {}
        }

        // Both taken while the tree is still whole. The survivor is retained here so that
        // no step below can be its last release, and the focus target is a pane the
        // removal does not touch — it is only read for its identity.
        let survivor = parent_split.and_then(|split| {
            let subviews = split.subviews();
            subviews
                .iter()
                .find(|sub| !std::ptr::eq(&**sub, me))
                .map(|sub| sub.retain())
        });
        let panes = self.panes_in_tab();
        let focus = panes
            .iter()
            .position(|pane| std::ptr::eq(&**pane, self))
            .and_then(|index| pane_to_focus_after_close(panes.len(), index))
            .map(|index| panes[index].clone());

        let me_owned = self.retain();
        if let Some(id) = tab_id {
            crate::window_background::forget_tab_activity_source(
                &window,
                id,
                self as *const Self as usize,
            );
        }
        self.teardown_window_runtime();
        self.removeFromSuperview();
        crate::app::unregister_view(self);

        match (removal, parent_split, survivor, grandparent_split) {
            (PaneRemoval::RemoveFromSplit, Some(split), _, _) => {
                // Close the gap the pane left. Unreachable today — `split_terminal` only
                // ever builds two-child splits — but a split that keeps its other children
                // has to lay them out again, or the pane's rectangle stays empty.
                split.adjustSubviews();
            }
            (PaneRemoval::CollapseIntoContentView, _, Some(survivor), _) => {
                let staged = tab_id.is_some_and(|id| {
                    crate::window_background::stage_pane_root_in_tab(&window, id, &survivor)
                });
                if staged {
                    // Moving the survivor into the container releases it from `split`;
                    // the now-empty old root is removed explicitly while the container
                    // and its backdrop remain untouched.
                    if let Some(parent) = parent_split {
                        parent.removeFromSuperview();
                    }
                } else {
                    window.setContentView(Some(&survivor));
                }
            }
            // The grandparent is matched rather than unwrapped — it is `Some` for this arm
            // by construction, and a match keeps this function to one exit, so the retain
            // taken above is always released the same way.
            (
                PaneRemoval::CollapseIntoGrandparent { index },
                Some(split),
                Some(survivor),
                Some(grand),
            ) => {
                let split_view: &NSView = split;
                let frame = split_view.frame();
                grand.addSubview_positioned_relativeTo(
                    &survivor,
                    NSWindowOrderingMode::Above,
                    Some(split_view),
                );
                survivor.setFrame(frame);
                split_view.removeFromSuperview();
                // The parent's slot is the survivor's slot now. A mismatch would mean a
                // sibling moved, and this is the one place that would ever be true.
                let landed = grand
                    .subviews()
                    .iter()
                    .position(|sub| std::ptr::eq(&*sub, &*survivor));
                if landed != Some(index) {
                    eprintln!(
                        "metalterm: the surviving pane landed at {landed:?}, not in its split's slot {index}"
                    );
                }
            }
            // Unreachable: every arm above `Unknown` has a parent split, and both collapses
            // have a survivor. The pane is already out and torn down, so what is left is a
            // split with one child in it — worth saying so rather than leaving it to be
            // found by eye.
            _ => eprintln!("metalterm: closed a pane but could not collapse its split"),
        }

        if let Some(target) = focus {
            if let Some(id) = tab_id {
                let _ = crate::window_background::remember_tab_focus(&window, id, &target);
            }
            // Checked: `makeFirstResponder` refuses a view that is not in the window, and
            // the fallback matters more than the target — a window whose first responder
            // is the window swallows every keystroke typed into it.
            if was_selected_tab && !window.makeFirstResponder(Some(&target)) {
                window.makeFirstResponder(None);
            }
        }

        crate::window_background::sync_new_tab_admission(&window);
        crate::app::invalidate_window_restoration(&window);

        // Not `drop`: this is a method on the object being released, and the run loop is
        // the right place for the last one to land.
        let _ = Retained::autorelease_ptr(me_owned);
        true
    }

    /// `exit` closes the terminal, the way Ghostty does. Called straight after the pump
    /// that may have seen the child go, from the frame path and from the model pump.
    ///
    /// One already-cached bool on every ordinary frame, no allocation; everything past it
    /// runs at most once per session.
    ///
    /// # Why the close is handed to the run loop
    ///
    /// This runs with `ivars().renderer` mutably borrowed by the caller, and the close
    /// borrows it again — `close_pane` → `teardown_window_runtime` → `borrow_mut`, which
    /// is a `RefCell` panic. From `on_frame` it is worse than a panic: the close
    /// invalidates the display link from inside that link's own delegate callback and
    /// releases the view, so the callback would carry on running on a freed object. A
    /// zero-delay `performSelector:` retains the view and fires on the next turn of the
    /// main run loop, with the frame finished and every borrow dropped.
    pub(super) fn close_if_child_exited(&self, renderer: &Renderer) {
        if !renderer.child_exited() || self.ivars().kept_for_failed_start.get() {
            return;
        }
        match exit_disposition(
            renderer.child_exit(),
            renderer.shell_reached_prompt(),
            renderer.session_age(),
            renderer.close_on_exit(),
        ) {
            // The pane stays because the user asked it to, and the exit footer already
            // says whose shell ended and how. Nothing is latched and nothing is printed.
            ExitDisposition::Stay | ExitDisposition::Wait => return,
            ExitDisposition::Keep => {
                self.ivars().kept_for_failed_start.set(true);
                // Once per pane, and the only line this path prints: the footer and
                // whatever the shell wrote before it died are already on screen, but a
                // window that stays open for no visible reason is worth explaining to
                // whoever launched the app from a terminal.
                eprintln!(
                    "metalterm: the shell exited before its first prompt — keeping the \
                     window so its output can be read"
                );
                return;
            }
            ExitDisposition::Close => {}
        }
        if self.ivars().exit_close_scheduled.replace(true) {
            return;
        }
        unsafe {
            let _: () = msg_send![
                self,
                performSelector: sel!(closeAfterChildExit),
                withObject: std::ptr::null::<AnyObject>(),
                afterDelay: 0.0f64,
            ];
        }
    }

    /// Closes the pane whose child has gone, a run-loop turn after the pump that saw it.
    ///
    /// The session is asked again rather than trusted: in between it can have been
    /// restarted (`start_session`) or taken down with its window, and this is the one
    /// place that would act on the answer from before.
    pub(super) fn on_close_after_child_exit(&self) {
        self.ivars().exit_close_scheduled.set(false);
        if self.ivars().kept_for_failed_start.get() {
            return;
        }
        let renderer = self.ivars().renderer.borrow();
        let disposition = exit_disposition(
            renderer.child_exit(),
            renderer.shell_reached_prompt(),
            renderer.session_age(),
            renderer.close_on_exit(),
        );
        drop(renderer);
        if disposition != ExitDisposition::Close {
            return;
        }
        if self.close_pane() {
            return;
        }
        // The last pane in this tab removes that exact stable tab. Only the last custom
        // tab closes the window; a background shell exit must never destroy its siblings.
        if let Some(window) = self.window() {
            let id = crate::window_background::tab_id_for_view(self);
            if crate::window_background::tab_count(&window) > 1
                && let Some(id) = id
            {
                let _ = crate::window_background::close_tab(&window, id);
            } else {
                window.close();
            }
        }
    }

    /// Whether this pane is the tab's entire content rather than one leaf of a split.
    /// This is pointer arithmetic over the existing AppKit tree: no pane collection or
    /// allocation is needed on the overwhelmingly common one-pane close path.
    pub(crate) fn is_only_pane(&self) -> bool {
        if self.window().is_none() {
            return false;
        }
        let me: &NSView = self;
        crate::window_background::tab_pane_root(self)
            .is_some_and(|content| std::ptr::eq(&*content, me))
    }

    /// The cached close policy. A failed borrow is reported rather than guessed so the
    /// close coordinator can conservatively refuse to treat an unobservable pane as idle.
    pub(crate) fn confirm_close_mode(&self) -> Option<mt_core::settings::ConfirmCloseMode> {
        self.ivars()
            .renderer
            .try_borrow()
            .ok()
            .map(|renderer| renderer.confirm_close_mode())
    }

    /// Samples this pane's PTY once. Called only after the coordinator has established
    /// that the cached policy actually needs process information.
    pub(crate) fn close_risk(&self) -> mt_core::CloseRisk {
        self.ivars()
            .renderer
            .try_borrow()
            .map_or(mt_core::CloseRisk::UnknownAlive, |renderer| {
                renderer.close_risk()
            })
    }

    /// One font-size step. `on_key`'s chord and the View menu's three items are the same
    /// call — the palette is a second way to reach an action, never a second one.
    pub(super) fn apply_font_size_chord(&self, chord: FontSizeChord) {
        let mut renderer = self.ivars().renderer.borrow_mut();
        match chord {
            FontSizeChord::Grow => renderer.grow_font_size(),
            FontSizeChord::Shrink => renderer.shrink_font_size(),
            FontSizeChord::Reset => renderer.reset_font_size(),
        }
        drop(renderer);
        // Tells the other windows, and — `broadcast_settings` re-enters every live view
        // including this one — re-syncs this window's own resize increments, which a new
        // cell size just invalidated.
        self.flush_setting_change();
    }

    /// `⌘G` / `⌘⇧G`, and `Edit ▸ Find ▸ Find Next` / `Find Previous`.
    pub(super) fn step_match(&self, direction: i8) {
        let now = current_time();
        let mut renderer = self.ivars().renderer.borrow_mut();
        let stepped = if direction < 0 {
            renderer.prev_match(now)
        } else {
            renderer.next_match(now)
        };
        drop(renderer);
        if stepped.is_none() {
            // Nothing to walk to. The system beep is what tells the hand that, rather than
            // the key silently doing nothing.
            objc2_app_kit::NSBeep();
        }
    }

    /// `⌘1`…`⌘8` and `⌘9`: the tab by its position in the custom order.
    ///
    /// With one tab, `⌘1` is already where it asks to be, so the whole family is silent
    /// rather than beeping at a user who typed the chord they use everywhere else. Out of
    /// range is the same silence: `⌘7` in a set of three is a request that cannot be
    /// honoured, not an error, and Ghostty does nothing with it either.
    pub(super) fn select_tab(&self, target: TabTarget) {
        let Some(window) = self.window() else { return };
        match target {
            TabTarget::Index(index) => {
                let _ = crate::window_background::select_tab(&window, index);
            }
            TabTarget::Last => {
                let _ = crate::window_background::select_last_tab(&window);
            }
        }
    }

    /// Every terminal in this pane's custom tab, in creation order. Ghostty defines
    /// previous/next split navigation in this order; sorting is necessary because
    /// splitting an existing pane inserts a nested view before panes created earlier.
    pub(super) fn panes_in_tab(&self) -> Vec<Retained<TerminalView>> {
        let mut panes = Vec::new();
        if let Some(root) = crate::window_background::tab_pane_root(self) {
            collect_panes(&root, &mut panes);
        }
        panes.sort_by_key(|pane| pane.ivars().pane_sequence);
        panes
    }

    /// Moves the keyboard to the next pane along, wrapping. `⌘]` is 1 and `⌘[` is -1.
    pub(super) fn focus_pane(&self, delta: isize) {
        let Some(window) = self.window() else {
            return;
        };
        let panes = self.panes_in_tab();
        let Some(index) = panes.iter().position(|pane| std::ptr::eq(&**pane, self)) else {
            return;
        };
        // An unsplit window has nowhere to go. Silently, unlike `⌘G`'s beep: there is no
        // failed search to report, only a chord that does not apply here.
        let Some(target) = neighbour_pane(panes.len(), index, delta) else {
            return;
        };
        window.makeFirstResponder(Some(&panes[target]));
    }

    /// Moves the keyboard to the pane in `direction`, and nowhere when there is none.
    ///
    /// The frames are converted into the window's space first: `frame` is in the parent
    /// split's coordinates, and two panes in different nested splits have no common one.
    pub(super) fn focus_pane_toward(&self, direction: FocusDirection) {
        let Some(window) = self.window() else {
            return;
        };
        let panes = self.panes_in_tab();
        let Some(index) = panes.iter().position(|pane| std::ptr::eq(&**pane, self)) else {
            return;
        };
        let rects: Vec<PaneRect> = panes
            .iter()
            .map(|pane| {
                let view: &NSView = pane;
                let rect = view.convertRect_toView(view.bounds(), None);
                [
                    rect.origin.x,
                    rect.origin.y,
                    rect.size.width,
                    rect.size.height,
                ]
            })
            .collect();
        // Silently when there is no pane that way, like `focus_pane`: an arrow at the edge
        // of the window is a chord that does not apply here, not a failure to report.
        let Some(target) = pane_in_direction(&rects, index, direction) else {
            return;
        };
        window.makeFirstResponder(Some(&panes[target]));
    }

    /// The splits between this pane and its tab's root, innermost first, each with the
    /// index of the child the walk came up through.
    ///
    /// Empty for an unsplit tab: its pane is the tab root and has nothing to take space
    /// from. The walk stops at the first superview that is not a split — for the tab root
    /// that is its `TabRootView` wrapper, which is exactly where it should stop.
    fn split_chain(&self) -> Vec<(Retained<NSSplitView>, usize)> {
        let mut chain = Vec::new();
        let mut child: Retained<NSView> = Retained::into_super(self.retain());
        // SAFETY: main thread, and reading the view tree mutates nothing.
        while let Some(parent) = unsafe { child.superview() } {
            let Ok(split) = parent.downcast::<NSSplitView>() else {
                break;
            };
            let Some(index) = split
                .subviews()
                .iter()
                .position(|sub| std::ptr::eq(&*sub, &*child))
            else {
                break;
            };
            chain.push((split.clone(), index));
            child = Retained::into_super(split);
        }
        chain
    }

    /// `⌘⇧↩`: this pane fills the tab, or goes back to where it was.
    ///
    /// One toggle is a resize, so the child gets a `SIGWINCH` and a full-screen program
    /// reflows — out and back again. That is what Warp does and is the point of the
    /// feature; the collapsed panes are the ones that cost nothing, because a zero-width
    /// pane never reaches `resize_drawable`'s one-pixel floor and is never told anything.
    pub(super) fn toggle_maximized(&self) {
        if self.restore_maximized() {
            if let Some(window) = self.window() {
                crate::app::invalidate_window_restoration(&window);
            }
            return;
        }
        // Whichever pane holds the tab gives it back first. `⌘]` still reaches a pane
        // collapsed to nothing, so without this a second `⌘⇧↩` saved the *collapsed*
        // layout as its own restore state — two panes then holding positions, one of them
        // for a layout that no longer exists. The one-maximized-pane invariant
        // `restore_maximized_in_window` leans on is enforced here or nowhere.
        self.restore_maximized_in_window();
        self.maximize_pane();
        if let Some(window) = self.window() {
            crate::app::invalidate_window_restoration(&window);
        }
    }

    /// Moves one divider on `axis` by [`RESIZE_SPLIT_STEP_POINTS`].
    ///
    /// **The divider, not the pane.** Ghostty's own menu calls these *Move Divider Left*
    /// and *Move Divider Right*, which is the honest description: which pane grows
    /// depends on which side of the divider it is, and a title promising "grow this pane"
    /// would be wrong for half the panes in the window.
    ///
    /// The divider is the one on the focused pane's trailing edge, or the one on its
    /// leading edge when it is the last pane. It comes from the innermost ancestor on the
    /// requested axis: an outer divider moves whole subtrees, which is not what the hand
    /// asking for a nudge meant, and a divider on the other axis moves the wrong way.
    ///
    /// The clamp is AppKit's. `setPosition:ofDividerAtIndex:` runs the split delegate's
    /// `constrainMinCoordinate:`, which is where the pane minimum lives, so a target past
    /// a neighbour's minimum lands on the minimum rather than through it.
    pub(super) fn resize_split(&self, axis: SplitAxis, direction: f64) {
        // Do not un-maximize for an arrow that has no divider on its axis. The split tree
        // remains present while maximized, so this applicability check is valid before
        // anything moves.
        if !self
            .split_chain()
            .iter()
            .any(|(split, _)| split.isVertical() == axis.is_vertical())
        {
            return;
        }

        // A maximized pane's saved positions describe the splits as they were, and moving
        // a divider makes them describe a layout that no longer exists — the very state
        // `restore_maximized_in_window`'s own doc says not to leave a pane in. Un-maximize
        // first, so `⌃⌘→` after `⌘⇧↩` nudges the layout the user can see rather than
        // editing one they cannot, and the next `⌘⇧↩` maximizes instead of undoing them.
        // Restoration changes every pane, so it joins the same compositor transaction as
        // the nudge. The ordinary path still scopes the transaction to the affected
        // subtree and pays nothing for panes whose bounds cannot change.
        let restoring = self.tab_has_maximized();
        let mut transaction = restoring.then(|| SplitResizeTransaction::begin(self.panes_in_tab()));
        if restoring {
            self.restore_maximized_in_window();
        }
        let chain = self.split_chain();
        let Some((split, index)) = chain
            .iter()
            .find(|(split, _)| split.isVertical() == axis.is_vertical())
        else {
            if let Some(transaction) = transaction {
                transaction.present();
            }
            return;
        };
        let positions = divider_positions(split);
        let Some((divider, target)) = divider_move(
            &positions,
            *index,
            direction * RESIZE_SPLIT_STEP_POINTS,
            split_length(split),
        ) else {
            if let Some(transaction) = transaction {
                transaction.present();
            }
            return;
        };
        if (target - positions[divider]).abs() < 0.01 {
            if let Some(transaction) = transaction {
                transaction.present();
            }
            return;
        }

        let transaction = transaction.take().unwrap_or_else(|| {
            let mut panes = Vec::new();
            let split_view: &NSView = split;
            collect_panes(split_view, &mut panes);
            SplitResizeTransaction::begin(panes)
        });
        split.setPosition_ofDividerAtIndex(target, divider as isize);
        split.layoutSubtreeIfNeeded();
        transaction.present();
        if let Some(window) = self.window() {
            crate::app::invalidate_window_restoration(&window);
        }
    }

    /// `⌃⌘=`: every divider in the window back onto an even share.
    ///
    /// Every split, not just the focused pane's: Ghostty's `equalize_splits` is about the
    /// window, and a nested layout half-equalised is a state nobody asked for.
    ///
    /// **Outermost first**, which is `restore_maximized`'s order and for its reason: an
    /// inner split lives inside a pane of the one above it, so until that pane is its own
    /// size the inner split's length — and every position computed from it — is wrong.
    /// `settle_dividers` then does the sweeping, because one pass of `setPosition:` moves
    /// width only between the two panes touching each divider.
    pub(super) fn equalize_splits(&self) {
        let splits = self.splits_in_tab();
        if splits.is_empty() {
            return;
        }
        let restoring = self.tab_has_maximized();
        let needs_equalize = splits.iter().any(|split| {
            let targets = equalize_moves(
                split_length(split),
                split.subviews().len(),
                split.dividerThickness(),
            );
            divider_positions(split)
                .iter()
                .zip(targets)
                .any(|(position, target)| (position - target).abs() >= 0.01)
        });
        if !restoring && !needs_equalize {
            return;
        }

        // Equalize is one window operation, even for a mixed nested tree. Suspending and
        // presenting each pane once avoids exposing any outer-before-inner intermediate
        // geometry and gives `⌃⌘=` the same immediate landing as the arrow commands.
        let transaction = SplitResizeTransaction::begin(self.panes_in_tab());
        // Same reason as `resize_split`: equalizing over a maximized pane leaves a saved
        // layout the next `⌘⇧↩` would restore, silently throwing the equalize away.
        if restoring {
            self.restore_maximized_in_window();
        }
        for split in splits {
            let panes = split.subviews().len();
            let targets = equalize_moves(split_length(&split), panes, split.dividerThickness());
            if targets.is_empty() {
                continue;
            }
            settle_dividers(
                &targets,
                || divider_positions(&split),
                |index, position| split.setPosition_ofDividerAtIndex(position, index as isize),
            );
            split.layoutSubtreeIfNeeded();
        }
        transaction.present();
        if let Some(window) = self.window() {
            crate::app::invalidate_window_restoration(&window);
        }
    }

    /// Every split in this pane's tab, outermost first.
    ///
    /// The chain on its own is not enough to restore from. Maximizing collapses a
    /// *sibling* subtree to nothing, and a split inside one loses its proportions on the
    /// way: AppKit cannot scale `[0, 0]` back into anything but an even share. Measured
    /// (`examples/maximize_probe.rs`): a 303/562 split beside the maximized pane came back
    /// 433/433. So the whole tree is saved, and the whole tree is put back.
    fn splits_in_tab(&self) -> Vec<Retained<NSSplitView>> {
        fn descend(view: &NSView, out: &mut Vec<Retained<NSSplitView>>) {
            // Pre-order, which is what makes the list outermost-first.
            if let Some(split) = view.downcast_ref::<NSSplitView>() {
                out.push(split.retain());
            }
            for sub in view.subviews().iter() {
                descend(&sub, out);
            }
        }
        let mut splits = Vec::new();
        if let Some(root) = crate::window_background::tab_pane_root(self) {
            descend(&root, &mut splits);
        }
        splits
    }

    /// Gives this pane every split it sits in, and remembers what that took away.
    fn maximize_pane(&self) {
        let chain = self.split_chain();
        if chain.is_empty() {
            // An unsplit window: the pane already has everything. Silently, like
            // `focus_pane` with nowhere to go — the chord does not apply here.
            return;
        }
        // Read before anything moves, and the splits themselves are kept rather than
        // re-derived at restore time: identity is what makes the two lists line up.
        let saved: Vec<SavedSplit> = self
            .splits_in_tab()
            .into_iter()
            .map(|split| SavedSplit {
                positions: divider_positions(&split),
                total: split_length(&split),
                split,
            })
            .collect();
        crate::split::without_pane_minimum(|| {
            // Innermost first, so each split still has its own length when its dividers
            // are set. The restore walks the other way for the same reason.
            for (split, index) in &chain {
                let panes = split.subviews().len();
                let thickness = split.dividerThickness();
                for (divider, position) in
                    maximize_moves(split_length(split), panes, thickness, *index)
                {
                    split.setPosition_ofDividerAtIndex(position, divider as isize);
                }
            }
        });
        *self.ivars().maximized.borrow_mut() = Some(saved);
    }

    /// Puts every divider back where it was, and reports whether there was anything to put
    /// back.
    ///
    /// **Outermost first**, which is the mirror of the walk that took them away: a nested
    /// split is inside a pane of the one above it, so until that one is back at its own
    /// size this one is still stretched across the whole window and its saved positions
    /// mean nothing in it. Measured innermost-first (`examples/maximize_probe.rs`): a
    /// 180/190 inner split came back 179.5/190.5 and drifted 3.5 pt over seven round trips.
    ///
    /// The saved positions are scaled by however much the split's own length has changed
    /// since, which — in this order — is only ever the window itself having been resized
    /// while the pane was maximized. The ratio is exactly 1.0 when it has not, and
    /// multiplying by it is exact.
    fn restore_maximized(&self) -> bool {
        let Some(saved) = self.ivars().maximized.borrow_mut().take() else {
            return false;
        };
        crate::split::without_pane_minimum(|| {
            for level in &saved {
                let split = &level.split;
                let scale = if level.total > 0.0 {
                    split_length(split) / level.total
                } else {
                    1.0
                };
                let targets: Vec<f64> = level.positions.iter().map(|p| p * scale).collect();
                settle_dividers(
                    &targets,
                    || divider_positions(split),
                    |index, position| split.setPosition_ofDividerAtIndex(position, index as isize),
                );
            }
        });
        true
    }

    /// Un-maximizes whichever pane in this tab is maximized, if one is.
    ///
    /// Called before anything that changes the tree. A maximized pane's saved positions
    /// describe the splits as they are now; a split added or removed underneath them would
    /// restore the wrong dividers, and a pane left flagged over a layout that no longer
    /// matches is a pane nothing can un-maximize.
    fn restore_maximized_in_window(&self) {
        for pane in self.panes_in_tab() {
            if pane.restore_maximized() {
                // At most one pane in a window is ever maximized: maximizing takes the
                // whole tab, so there is nothing left for a second one to take.
                if let Some(window) = self.window() {
                    crate::app::invalidate_window_restoration(&window);
                }
                break;
            }
        }
    }

    fn tab_has_maximized(&self) -> bool {
        fn descend(view: &NSView) -> bool {
            if let Some(pane) = view.downcast_ref::<TerminalView>() {
                return pane.ivars().maximized.borrow().is_some();
            }
            view.subviews().iter().any(|child| descend(&child))
        }

        crate::window_background::tab_pane_root(self).is_some_and(|root| descend(&root))
    }

    /// Whether this leaf owns the normal divider positions hidden by maximize. Queried
    /// only when AppKit encodes a window archive.
    pub(crate) fn is_maximized_for_restoration(&self) -> bool {
        self.ivars().maximized.borrow().is_some()
    }

    /// The normal two-pane ratio for a split currently collapsed by maximize.
    pub(crate) fn ratio_before_maximize(&self, wanted: &NSSplitView) -> Option<f64> {
        let saved = self.ivars().maximized.borrow();
        let level = saved
            .as_ref()?
            .iter()
            .find(|level| std::ptr::eq::<NSSplitView>(&*level.split, wanted))?;
        let position = *level.positions.first()?;
        let available = level.total - wanted.dividerThickness();
        (available.is_finite() && available > 0.0).then_some(position / available)
    }

    /// Reapplies a saved maximized leaf after the normal tree has been reconstructed.
    pub(crate) fn maximize_from_restoration(&self) {
        self.maximize_pane();
    }

    /// Whether this pane holds the window's keyboard focus.
    pub(crate) fn is_key_pane(&self) -> bool {
        self.window()
            .and_then(|window| window.firstResponder())
            .is_some_and(|responder| {
                responder
                    .downcast_ref::<TerminalView>()
                    .is_some_and(|pane| std::ptr::eq(pane, self))
            })
    }

    /// Actual key-window ownership in production, with a debug-only offscreen-fixture
    /// override that cannot enlarge or branch the release pane state.
    pub(crate) fn terminal_window_is_key(&self) -> bool {
        #[cfg(debug_assertions)]
        if let Some(value) = self.ivars().window_key_override.get() {
            return value;
        }
        self.window().is_some_and(|window| window.isKeyWindow())
    }

    /// Delivers one key to the open panel. Returns whether it was consumed; `false` means
    /// §6.2's unhandled chord, which closed the panel and now belongs to the session.
    pub(super) fn on_overlay_key(&self, event: &NSEvent) -> bool {
        let Some(key) = overlay_key_of_layout(event, self.ivars().ascii_shortcut_layout.get())
        else {
            return false;
        };
        let mods = overlay_mods_of(event);
        let (outcome, action) =
            self.ivars()
                .renderer
                .borrow_mut()
                .overlay_key(key, mods, current_time());
        if let Some(action) = action {
            self.perform_shell_action(action);
        }
        self.flush_setting_change();
        matches!(outcome, mt_gpu::KeyOutcome::Consumed)
    }

    /// Re-reads the settings another window changed. The renderer that made the change
    /// applied it as it went; this is every other one.
    pub(crate) fn adopt_settings(&self) {
        let mut renderer = self.ivars().renderer.borrow_mut();
        renderer.adopt_all_settings();
        let opacity = renderer.window_opacity();
        let dark = renderer.theme.is_dark();
        // `wake_once`, not `note_activity`: the settings window is key while this one is
        // being changed, so every terminal here is unfocused and `Suspended` — it would
        // note the change, render nothing, and hold the old theme until clicked.
        renderer.pacer.wake_once(current_time());
        drop(renderer);
        self.sync_option_policy();
        // After the borrow is dropped: this reaches `sync_layer_background`, which reads
        // the renderer's theme.
        self.sync_window_opacity(opacity);
        self.sync_window_appearance(dark);
        // Font size and interface scale both move the cell, and the window's resize
        // lattice is measured in cells.
        self.sync_resize_increments();
        self.invalidate_text_cursor_rects();
        // The divider takes its colours and its band from this pane, and AppKit has no
        // idea either changed: the panes repaint through Metal and the divider would keep
        // the old theme until something else marked it dirty.
        // SAFETY: main thread, and reading the view tree mutates nothing.
        if let Some(split) =
            unsafe { self.superview() }.and_then(|view| view.downcast::<NSSplitView>().ok())
        {
            split.setNeedsDisplay(true);
        }
    }

    /// Mirrors the process-wide Sparkle availability result into this pane's header.
    pub(crate) fn set_update_available(&self, available: bool) {
        self.ivars()
            .renderer
            .borrow_mut()
            .set_settings_update_available(available, current_time());
    }

    /// Tells the other terminals to re-read, if this one just wrote.
    ///
    /// The borrow is taken and dropped inside the condition: `broadcast_settings` re-enters
    /// every view, this one included, and a live `RefMut` here would panic on that
    /// re-entry. Broadcasting back to the originator is deliberate — `adopt_all_settings`
    /// is idempotent, so an "except this one" identity would buy nothing and add a way to
    /// be wrong.
    pub(super) fn flush_setting_change(&self) {
        if self.ivars().renderer.borrow_mut().took_setting_change() {
            crate::app::broadcast_settings();
        }
    }

    /// The part of a palette command only the window can do.
    pub(super) fn perform_shell_action(&self, action: mt_gpu::ShellAction) {
        use mt_gpu::ShellAction;
        match action {
            ShellAction::NewTab => {
                if let Some(window) = self.window() {
                    crate::app::open_tab(&window);
                }
            }
            ShellAction::NextTab => {
                if let Some(window) = self.window() {
                    let _ = crate::window_background::select_tab_relative(&window, 1);
                }
            }
            ShellAction::PreviousTab => {
                if let Some(window) = self.window() {
                    let _ = crate::window_background::select_tab_relative(&window, -1);
                }
            }
            ShellAction::ShowAllTabs => {
                if let Some(window) = self.window() {
                    let _ = crate::window_background::show_all_tabs(&window);
                }
            }
            // The palette's row, and `⌘D`'s side: the palette is a second way to reach an
            // action, never a second answer about what it does.
            ShellAction::SplitPane => self.split_terminal(SplitAxis::Vertical, SplitSide::After),
            // The Find overlay, the same surface `⌘F` toggles. There used to be a
            // second one — a hidden `NSSearchField` in the view — and a window with two
            // text inputs in it has no answer to "where does typing go".
            ShellAction::ShowFind => {
                self.ivars()
                    .renderer
                    .borrow_mut()
                    .toggle_overlay(mt_gpu::OverlayKind::Find, current_time());
                self.sync_mouse_moved_events();
            }
            ShellAction::Copy => self.copy_selection(),
            ShellAction::Paste => self.paste_clipboard(),
            // §4's palette row. The requirement that once made settings an overlay, now
            // met by the shell opening the window the spec asked for.
            ShellAction::OpenSettings => {
                if let Some(mtm) = MainThreadMarker::new() {
                    crate::settings_window::open_or_focus(mtm);
                }
            }
        }
    }

    pub(super) fn copy_selection(&self) {
        // Mutable: a selection taller than the viewport is gathered by walking the view
        // over it and putting it back, because the model reads cells by visible row only.
        let Some(text) = self.ivars().renderer.borrow_mut().selected_text() else {
            return;
        };
        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();
        // SAFETY: AppKit initializes this process-wide constant.
        let string_type = unsafe { NSPasteboardTypeString };
        pasteboard.setString_forType(&NSString::from_str(&text), string_type);
    }

    /// `⌘V` while a panel owns the keyboard: the text belongs to its field, not to the
    /// session behind it. Returns whether the panel took it.
    pub(super) fn paste_into_overlay(&self) -> bool {
        if !self.ivars().renderer.borrow().overlay_has_focus() {
            return false;
        }
        let pasteboard = NSPasteboard::generalPasteboard();
        // SAFETY: AppKit initializes this process-wide constant.
        let string_type = unsafe { NSPasteboardTypeString };
        let Some(text) = pasteboard.stringForType(string_type) else {
            // Nothing to paste, but the chord still belonged to the panel: letting it
            // fall through would close it and paste into the shell.
            return true;
        };
        self.ivars()
            .renderer
            .borrow_mut()
            .overlay_paste(&text.to_string(), current_time());
        true
    }

    pub(super) fn paste_clipboard(&self) {
        self.insert_from_pasteboard(&NSPasteboard::generalPasteboard());
    }

    /// A drop, wherever it landed.
    ///
    /// This is the one entry point that can arrive while a panel owns the keyboard: a drop
    /// never passes through the key handler, so nothing upstream has had the chance to
    /// claim it the way `paste_into_overlay` claims `⌘V`. The overlay test lives here and
    /// **not** in [`Self::insert_from_pasteboard`] — putting it there would also catch the
    /// palette's own `Paste` command, which `⌘⏎` runs with the panel deliberately left
    /// open, and send the clipboard into the search box the user was typing the command
    /// into.
    pub(super) fn insert_dropped(&self, pasteboard: &NSPasteboard) -> bool {
        if self.ivars().renderer.borrow().overlay_has_focus() {
            // Unescaped, because a panel's field is a search box and not a shell: the
            // backslashes that keep a name one argument at the prompt would only stop the
            // query matching the name it was taken from.
            if let Some(text) = pasteboard::panel_paste(pasteboard) {
                self.ivars()
                    .renderer
                    .borrow_mut()
                    .overlay_paste(&text, current_time());
                return true;
            }
            // Nothing a text field can hold — an image, which `panel_paste` will not
            // materialise. Falling through to the session rather than refusing keeps
            // `draggingEntered:` honest: it answers `Copy` without reading the pasteboard,
            // so a drop it invited must not bounce back off a panel that happens to be up.
        }
        self.insert_from_pasteboard(pasteboard)
    }

    /// Text arriving from outside the terminal — a `⌘V` or a drop — sent to the session.
    /// Returns whether anything was inserted.
    ///
    /// One function for both because they are one question: [`pasteboard::prompt_paste`]
    /// decides what a pasteboard means, and this decides how it reaches the pty. A file
    /// copied in Finder and the same file dragged in therefore behave identically, which
    /// is the point.
    fn insert_from_pasteboard(&self, pasteboard: &NSPasteboard) -> bool {
        let Some(found) = pasteboard::prompt_paste(pasteboard, || {
            keys::ShellQuoting::for_process(
                self.ivars()
                    .renderer
                    .borrow()
                    .foreground_process_name()
                    .as_deref(),
            )
        }) else {
            return false;
        };
        let now = current_time();
        let mut renderer = self.ivars().renderer.borrow_mut();
        let bytes = match found {
            // Encoded words contain no controls. The shell parses their literal
            // argument syntax when the user submits the completed command.
            PromptPaste::Words(words) => words.into_bytes(),
            PromptPaste::Text(text) => keys::encode_paste(&text, renderer.bracketed_paste()),
            // The clipboard held a picture and the disk would not take it. Staying quiet
            // is what would make that indistinguishable from an empty clipboard — `⌘V`
            // pressed, nothing happened, nothing said — so it beeps like any other lost
            // input.
            PromptPaste::Unwritable => {
                objc2_app_kit::NSBeep();
                return false;
            }
        };
        let accepted = renderer.send_input(&bytes, now, false);
        if input_loss_is_audible(accepted, renderer.child_exited()) {
            objc2_app_kit::NSBeep();
        }
        true
    }
}
