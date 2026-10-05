use super::*;

/// ⌘-link hover across a split tab (`pane_one` + `peer`, selected) and a hidden tab
/// (`pane_two`). Every real pump in this harness is unarmed and not key, so each check runs
/// light → sync → read with no run-loop turn in between, and leaves tab 0 selected.
pub(super) fn run(
    problems: &mut Vec<String>,
    window: &NSWindow,
    pane_one: &TerminalView,
    peer: &TerminalView,
    pane_two: &TerminalView,
) {
    const PEER_URL: &str = "https://example.dev/peer";
    const TWO_URL: &str = "https://example.dev/two";
    // Row 3, never row 0 under the header; `exa''mple` keeps the echoed command line from matching.
    insert_text(peer, "printf '\\033[2J\\033[H\\n\\n\\nsee https://exa''mple.dev/peer\\n'\r");
    insert_text(pane_two, "printf '\\033[2J\\033[H\\n\\n\\nsee https://exa''mple.dev/two\\n'\r");
    pump_until(10.0, || {
        peer.buffer_occurrences_for_test(PEER_URL) > 0
            && pane_two.buffer_occurrences_for_test(TWO_URL) > 0
    });
    const LINK: (u16, u16) = (6, 3);

    // The keyboard pane's sync sees the pointer over its sibling: the hitTest fallback
    // keeps the sibling's hover, and an unarmed sync (⌘ up) from that pane puts it out.
    let at = peer.window_point_for_cell_for_test(LINK);
    let hit_peer = at.is_some_and(|at| {
        window
            .contentView()
            .and_then(|content| content.hitTest(at))
            .and_then(|view| view.downcast::<TerminalView>().ok())
            .is_some_and(|view| std::ptr::eq(&*view, peer))
    });
    let acquired = peer.light_link_hover_for_test(LINK);
    let at = at.unwrap_or(NSPoint::new(-1.0, -1.0));
    pane_one.sync_link_hover_as_key_for_test(true, at);
    let survived = peer.link_cursor_for_test();
    pane_one.sync_link_hover_as_key_for_test(false, at);
    let cleared = !peer.link_cursor_for_test();
    expect(
        problems,
        "a split sibling's ⌘-held sync keeps the hovered pane's link, and ⌘ up clears it",
        hit_peer && acquired && survived && cleared,
        format!("hit_peer={hit_peer}, acquired/survived/cleared={acquired}/{survived}/{cleared}"),
    );

    // ⌘ held across a tab switch: the now-hidden owner's own armed pump must release it.
    assert!(mt_shell::window_background::select_tab(window, 1));
    let hidden = peer.isHiddenOrHasHiddenAncestor();
    let peer_at = peer.window_point_for_cell_for_test(LINK);
    let acquired = peer.light_link_hover_for_test(LINK);
    if let Some(at) = peer_at {
        peer.sync_link_hover_as_key_for_test(true, at);
    }
    let released = !peer.link_cursor_for_test();
    // Then the newly selected tab lights its own link under the same armed sync.
    let two_at = pane_two.window_point_for_cell_for_test(LINK);
    if let Some(at) = two_at {
        pane_two.sync_link_hover_as_key_for_test(true, at);
    }
    let relit = pane_two.link_cursor_for_test() && !peer.link_cursor_for_test();
    if let Some(at) = two_at {
        pane_two.sync_link_hover_as_key_for_test(false, at);
    }
    let dark = !pane_two.link_cursor_for_test();
    expect(
        problems,
        "a tab switch with ⌘ held releases the hidden owner's hover and lets the new tab light",
        hidden && peer_at.is_some() && two_at.is_some() && acquired && released && relit && dark,
        format!(
            "hidden={hidden}, points={}/{}, acquired/released/relit/dark={acquired}/{released}/{relit}/{dark}",
            peer_at.is_some(),
            two_at.is_some(),
        ),
    );
    assert!(mt_shell::window_background::select_tab(window, 0));
}

/// A pane taken out of its window (⌘W with ⌘ still held, a split survivor re-parented)
/// puts out its own hover. Removal is direct: a real close first runs an unarmed sync in
/// this harness, which would clear the hover on its own and hide the guarded line.
pub(super) fn removal(
    problems: &mut Vec<String>,
    mtm: MainThreadMarker,
    ctx: &Rc<GpuContext>,
    frame: NSRect,
    dir: &Path,
) {
    const URL: &str = "https://example.dev/gone";
    let window = make_window(mtm);
    let pane = make_pane(mtm, ctx, frame);
    mt_shell::window_background::install(&window, &pane, mtm);
    window.orderFront(None);
    start_pane(&pane, dir);
    insert_text(&pane, "printf '\\033[2J\\033[H\\n\\n\\nsee https://exa''mple.dev/gone\\n'\r");
    pump_until(10.0, || pane.buffer_occurrences_for_test(URL) > 0);
    let parent = unsafe { pane.superview() };
    let lit = pane.light_link_hover_for_test((6, 3));
    pane.removeFromSuperview();
    let dark = pane.window().is_none() && !pane.link_cursor_for_test();
    if let Some(parent) = parent {
        parent.addSubview(&pane);
    }
    window.close();
    pump(0.1);
    expect(
        problems,
        "a pane leaving its window puts out its own ⌘-hover",
        lit && dark,
        format!("lit={lit}, dark_after_removal={dark}"),
    );
}
