## What's new

- Added an Input dock setting that lets new zsh sessions preserve their prompt, line editor, color customizations, and matching top-to-bottom output motion.
- Added horizontal pane splitting with `Shift+Command+D`, a unified window header, compact lower panes, Ghostty-compatible navigation, keyboard resizing without scaling artifacts while preserving smooth text reflow, and softly faded accent feedback while dragging dividers.
- Launched a new Metalterm website with verified product details, performance measurements, and clearer installation options.

## Changed

- Adjusted the settings layout so controls stay usable at minimum width, deferred-apply hints are clearer and centred, and Input dock offers restart, later, and cancel choices.

## Fixed

- Kept full-screen terminal content below the native tab bar without moving header controls.
- Improved tmux integration by preserving pane hyperlinks and working directories and by rendering application-requested cursor colours.
- Removed the empty terminal row between command output and the pinned input dock.
- Kept the prompt and animated cursor above the status bar during resize and scroll motion.
