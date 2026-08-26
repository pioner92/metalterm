## What's new

- Added SGR-pixel mouse reporting for applications that request precise device-pixel coordinates.
- Added “New Metalterm Tab Here” and “New Metalterm Window Here” to Finder Services for opening selected folders in an exact terminal working directory.
- Added configurable status-bar transitions: sliding path changes, odometer or drop motion for Git counters, and shared horizontal reflow.

## Changed

- Added adjustable 1.0–1.4× line height with a 1.2× default over Ghostty-compatible monospaced font metrics, while keeping emoji, CJK glyphs, and text decorations inside their bounds, sharing pixel-identical atlases, and releasing obsolete ones after regridding.
- Updated the status bar promptly after Git branch changes without increasing periodic Git polling.

## Fixed

- Preserved deferred-wrap cursor recovery and alternate-screen content across width-changing terminal resizes.
- Ended stale synchronized-output blocks when a terminal window is resized, so later terminal updates remain visible.
- Kept terminal cursor placement, margins, and deferred wrapping stable through window resizes.
- Made mouse tracking honor the latest requested event level while keeping mode queries accurate.
- Restored complete cursor state across save/restore sequences and alternate-screen transitions.
- Clearly separated the renderer's Metal shader version from the GPU's supported Metal family in renderer settings.
- Suggested common Git, package, container, cloud, and build-tool subcommands—including nested commands—inline even when they were absent from recent shell history.
- Kept primary-screen coding agent content stable while the agent streams, repaints, and scrolls its transcript.
- Kept command gutters uniformly thin, applied theme-correct running and result colours, and stopped them before the empty row separating consecutive commands.
- Kept grapheme clustering enabled in MetalTerm sessions while matching libghostty-vt's standalone mode 2027 defaults and resets.
- Preserved every combining mark in long grapheme clusters instead of silently truncating their text.
- Kept Unicode 17 grapheme clusters intact across streamed input, terminal controls, resizes, and screen switches.
- Applied valid Unicode emoji variation selectors to grapheme width without losing styling, links, or neighboring text.
- Kept family and other ZWJ emoji in one grapheme in optimized release builds.
- Kept remote SSH tools usable when a server lacks MetalTerm's custom terminfo entry.
