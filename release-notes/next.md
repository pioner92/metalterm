## What's new

- Replaced native terminal tab groups with accessible single-window custom tabs, including smooth create/close/reorder motion, live drag-to-window detaching, fast overflow navigation with a complete tab picker, runtime deep links for focusing an exact tab from another app, exact focus/session restoration, hover-close controls, and the Settings shortcut at the right edge.
- Reduced the shipped universal app footprint while retaining a separate dSYM for profiling and crash symbolication.

## Changed

- Recycled terminal GPU backing across custom tabs so inactive sessions no longer retain full-window drawable pools.

## Fixed

- Updated custom tab headers immediately when changing themes, without waiting for another tab or pointer interaction.
