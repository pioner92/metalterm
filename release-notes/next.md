## What's new

- Replaced native terminal tab groups with accessible custom tabs, including smooth create/close/reorder motion, live dragging between existing windows or into a new window without restarting the session, fast overflow navigation with a complete tab picker, runtime deep links for focusing an exact tab from another app, exact focus/session restoration, hover-close controls, and the Settings shortcut at the right edge.
- Reduced the shipped universal app footprint while retaining a separate dSYM for profiling and crash symbolication.

## Changed

- Added a compact single-session header that gives unused tab-strip space back to the terminal grid, with global “Always show tabs” and per-window “Show Tab Bar” controls, grouped pinned tab actions, and the original top-aligned Settings shortcut.
- Made multi-tab widths equal and adaptive from 180 to 120 points before scrolling, smoothly revealing the tab-list chevron only for real overflow without title changes shifting tabs or close animations clipping survivors.
- Reduced graphics memory retained by hidden tabs while preserving their sessions and stable rendering layers, including tabs whose shells are still starting.

## Fixed

- Added a compact window preview when dragging a tab out and prevented cancelled or stale drags from moving or reopening their source window.

- Kept tab transfers within restorable window limits, disabled unavailable tab and contextual close actions, and corrected the Show/Hide Tab Bar menu state.
- Preserved paused rendering and refreshed display timing when moving a tab between windows on different displays.
- Updated custom tab headers immediately when changing themes, without waiting for another tab or pointer interaction.
- Fixed blank custom tabs after switching, including missing themed chrome and Input Dock content.
- Fixed UI Scale changes so existing tab and control geometry updates immediately without requiring interaction.
- Preserved native window-control positions during startup and resizing.
- Preserved the working directory across burst-created tabs, blocked tab/window commands behind close confirmation, showed recoverable shell-start failures in the tab, and avoided false close warnings during transient shell startup without discarding typeahead or real jobs.
