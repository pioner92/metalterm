## What's new

- Added an Input dock setting that lets new zsh sessions preserve their prompt, line editor, color customizations, and matching top-to-bottom output motion.
- Added two-axis pane layouts: split right with `Command+D` or down with `Shift+Command+D`, then navigate, resize, balance, or maximize panes from the keyboard. Split windows also gained a unified header, compact lower panes, stationary text during horizontal divider drags, smooth reflow for width changes, and subtle divider feedback.
- Launched a new Metalterm website with verified product details, performance measurements, and clearer installation options.
- Added thirteen dark window materials to the appearance picker, completing the designed set of twenty-one: Obsidian Paper, Soft OLED, Volcanic Stone, Graphite Fabric, Liquid Graphite, Soft Touch Polymer, Meteorite Steel, Urushi Nightfall, Charred Oak, Nocturne Velvet, Deep Field, Slate & Vellum and Forged Carbon.

## Changed

- Adjusted the settings layout so controls stay usable at minimum width, deferred-apply hints are clearer and centred, and Input dock offers restart, later, and cancel choices.
- Reorganised the appearance picker into `Material` and `Classic` tabs with compact two-line theme cards, so the full set of surfaces fits the window; the Grain and Sheen sliders now follow the Material tab.

## Fixed

- Kept full-screen terminal content below the native tab bar without moving header controls.
- Improved tmux integration by preserving pane hyperlinks and working directories and by rendering application-requested cursor colours.
- Removed the empty terminal row between command output and the pinned input dock.
- Kept the prompt and animated cursor above the status bar during resize and scroll motion.
- Kept the view on the prompt when a window or pane changes height with the Input dock on: the latest output stays just above the dock instead of the view drifting up a line per row lost and the prompt slipping out of sight.
- Drew a command's echo and output the moment they arrived on a full screen with the Input dock on, instead of only after the next keystroke or scroll.
