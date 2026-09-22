## What's new

- Replaced native terminal tab groups with accessible custom tabs, with immediate creation, smooth close and reorder motion, hover-close controls, and the Settings shortcut at the right edge.
- Added live tab dragging between windows without restarting sessions, a complete overflow tab picker, deep links for focusing tabs from other apps, and exact focus restoration.
- Reduced the shipped universal app footprint while retaining a separate dSYM for profiling and crash symbolication.
- Added Move Tab to New Window and Close Other Tabs to the Window menu, and Move Tab to New Window to each tab's context menu, so tabs can be managed without dragging.
- Added a Close Tab action to each tab's VoiceOver element.
- Added protocol-driven tab status indicators: badges pulse while work is running, briefly confirm success, and retain background failures, while explicit progress reports use a mutually exclusive, display-synchronised lower bar.

## Changed

- Moved continuous tab-status motion to display-synchronised compositor animations, keeping pulses and lower-edge indeterminate progress smooth without per-frame AppKit redraw work.
- Softened tab transitions and drop settling, and added a shorter, centered insertion marker that appears at the hovered slot, moves smoothly between slots, and fades.
- Added a compact single-session header that gives unused tab-strip space back to the terminal grid, with global “Always show tabs” and per-window “Show Tab Bar” controls, grouped pinned tab actions, and the original top-aligned Settings shortcut.
- Made multi-tab widths equal and adaptive from 180 to 120 points before scrolling, smoothly revealing the tab-list chevron only for real overflow without title changes shifting tabs or close animations clipping survivors.
- Reduced graphics memory retained by hidden tabs while preserving their sessions and stable rendering layers, including tabs whose shells are still starting.
- Removed the per-window tab and pane limit while window restoration is off; with restoration on, an oversized window now restores its selected tab and as many others as fit instead of a single fresh pane.
- Right-clicking a background tab now opens its menu without switching to it, and Move Tab destinations are named by window title instead of internal window numbers.

## Fixed

- Kept animated tab statuses attached while compact drop targets expand or collapse, synchronised drag motion to the destination display, and removed duplicate per-frame geometry work.
- Kept acknowledged or expired command results from reappearing after progress ended, preserved unknown progress values for accurate error and paused states, and kept drag insertion markers fully inside an overflowed tab strip.
- Removed stale tab-overflow controls immediately when rapid mouse-closing leaves only tabs that fit, while preserving safe repeated close clicks.
- Preserved dragged tabs' rounded tops and restored window transparency, blur, and material themes across the header and tab surfaces.
- Stopped the header from flashing when a tab is created and made dragged tabs easier to distinguish while reordering.
- Stopped the Input Dock from filling in late when a tab opens: the prompt chevron and the typing hint are now drawn from the tab's first frame instead of appearing together once the shell finished starting, and the caret no longer changes size and place when they do.
- Stopped the Input Dock from inviting a command while the shell is still using the screen: a startup file that asks a question, such as an ssh key passphrase, keeps its own prompt without "type a command" appearing underneath it.
- Added a compact window preview when dragging a tab out and prevented cancelled or stale drags from moving or reopening their source window, including when Escape cancels a drag.
- Kept windows created or moved by dragging a tab within their destination display when they fit, kept oversized windows' title bars reachable, stopped a slight horizontal overshoot while reordering from tearing a tab out, and routed clicks on overlapping settling tabs to the visually top tab.
- Disabled unavailable tab and contextual close actions, corrected the Show/Hide Tab Bar menu state, and stopped a disabled New Tab button from dragging or zooming the window.
- Made double-clicking empty tab-bar space follow the system titlebar setting, including its default Zoom.
- Opened Finder “New Metalterm Tab Here” requests in a new window when the frontmost window cannot take another tab.
- Kept a refused tab move from changing the source window's selected tab, and kept the blur fallback from covering earlier tabs.
- Preserved the remaining tabs when one archived tab could not be rebuilt during window restoration.
- Preserved paused rendering and refreshed display timing when moving a tab between windows on different displays.
- Updated custom tab headers immediately when changing themes, without waiting for another tab or pointer interaction.
- Fixed blank custom tabs after switching, including missing themed chrome and Input Dock content.
- Fixed UI Scale changes so existing tab and control geometry updates immediately without requiring interaction.
- Preserved native window-control positions during startup and resizing.
- Preserved the working directory across burst-created tabs, blocked tab/window commands behind close confirmation, showed recoverable shell-start failures in the tab, and avoided false close warnings during transient shell startup without discarding typeahead or real jobs — now also for the window close button and Close Other Tabs.
- Closing tabs whose shells are still starting now uses one resilient background reaper and no longer briefly stalls the interface.
