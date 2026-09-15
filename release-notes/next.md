## What's new

- Replaced native terminal tab groups with accessible custom tabs, including smooth create/close/reorder motion, live dragging between existing windows or into a new window without restarting the session, fast overflow navigation with a complete tab picker, runtime deep links for focusing an exact tab from another app, exact focus/session restoration, hover-close controls, and the Settings shortcut at the right edge.
- Reduced the shipped universal app footprint while retaining a separate dSYM for profiling and crash symbolication.

## Changed

- Added an uncluttered single-session header with global “Always show tabs” and per-window “Show Tab Bar” controls, then grouped the pinned New Tab and tab-list actions on uniform 34-point targets while restoring the top-aligned Settings shortcut with its original icon, size, hover treatment, and trailing spacing.
- Made multi-tab widths equal and adaptive from 180 to 120 points before scrolling, smoothly revealing the tab-list chevron only for real overflow without title changes shifting tabs or close animations clipping survivors.
- Paused inactive custom-tab presentation while keeping each pane's Core Animation layer stable across switches.

## Fixed

- Updated custom tab headers immediately when changing themes, without waiting for another tab or pointer interaction.
- Fixed blank custom tabs after switching, including missing themed chrome and Input Dock content.
- Fixed UI Scale changes so existing tab and control geometry updates immediately without requiring interaction.
- Kept the native traffic lights fixed in their final header position from the first visible launch frame.
- Preserved the working directory across burst-created tabs, blocked tab/window commands behind close confirmation, showed recoverable shell-start failures in the tab, and avoided false close warnings during transient shell startup without discarding typeahead or real jobs.
