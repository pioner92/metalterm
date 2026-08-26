## What's new

- Added “New Metalterm Tab Here” and “New Metalterm Window Here” to Finder Services for opening selected folders in an exact terminal working directory.
- Added configurable status-bar transitions: sliding path changes, odometer or drop motion for Git counters, and shared horizontal reflow.

## Changed

- Added adjustable 1.0–1.4× line height with a 1.2× default over Ghostty-compatible monospaced font metrics, while keeping emoji, CJK glyphs, and text decorations inside their bounds, sharing pixel-identical atlases, and releasing obsolete ones after regridding.
- Updated the status bar promptly after Git branch changes without increasing periodic Git polling.

## Fixed

- Kept native terminal tabs in sync with the selected light or dark terminal theme instead of the macOS appearance.
- Clearly separated the renderer's Metal shader version from the GPU's supported Metal family in renderer settings.
- Suggested common Git, package, container, cloud, and build-tool subcommands—including nested commands—inline even when they were absent from recent shell history.

- Kept primary-screen coding agent content stable while the agent streams, repaints, and scrolls its transcript.
- Kept command gutters uniformly thin, applied theme-correct running and result colours, and stopped them before the empty row separating consecutive commands.
- Kept remote SSH tools usable when a server lacks MetalTerm's custom terminfo entry.
