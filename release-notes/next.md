## What's new

- Replaced native terminal tab groups with accessible single-window custom tabs, including smooth create/close/reorder motion, live drag-to-window detaching, fast overflow navigation with a complete tab picker, runtime deep links for focusing an exact tab from another app, exact focus/session restoration, hover-close controls, and the Settings shortcut at the right edge.
- Reduced the shipped universal app footprint while retaining a separate dSYM for profiling and crash symbolication.

## Changed

- Aligned the New Tab, tab-list, and Settings controls on uniform 34-point hit targets with native symbols, consistent spacing, hover/pressed feedback, tooltips, and keyboard focus.
- Released full-window terminal GPU backing from inactive custom tabs without transferring Core Animation layers between panes.

## Fixed

- Updated custom tab headers immediately when changing themes, without waiting for another tab or pointer interaction.
- Fixed blank custom tabs after switching, including missing themed chrome and Input Dock content.
- Fixed UI Scale changes so existing tab and control geometry updates immediately without requiring interaction.
- Preserved the working directory across burst-created tabs, blocked tab/window commands behind close confirmation, showed recoverable shell-start failures in the tab, and avoided false close warnings during transient shell startup without discarding typeahead or real jobs.
