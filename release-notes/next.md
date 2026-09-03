## What's new

- Added SGR-pixel mouse reporting for applications that request precise device-pixel coordinates.
- Added the VS Code-compatible Palenight palette and kept the previous palette as Palenight Dark.
- Added an option to disable scroll smoothing for compatibility with external scrolling utilities such as Mos.
## Changed

- Removed command-output block folding, its keyboard shortcut, and its Motion setting.
- Replaced Commit and New line effects with one Buffer lift control offering Off, the original Smooth motion, and the former Snap motion as Spring.
- Combined the status bar motion controls into one switch with Odometer counter animation.
- Made cold starts show the terminal window and its stable input dock substantially faster.
- Made new tabs appear immediately while their shell and integration are prepared off the UI thread.
- Reduced typing latency by sending ready terminal input immediately.
- Cut multi-tab memory use by releasing full-size Metal drawable buffers for inactive tabs.

## Fixed

- Displayed active Python virtual environments before the path in the session status bar when zsh uses the Input Dock.
- Restored smooth, low-cost terminal and Settings scrolling by preventing Metal drawable waits from blocking the main thread.
- Made Shift-click and plain Shift-arrow keys extend or shrink terminal selections from their fixed edge.
- Restored continuous text input when holding letter keys on macOS without duplicating IME or composed text.
- Preserved the real initial terminal size and custom zsh key bindings without leaving stray prompt symbols during accelerated cold starts.
- Reset terminal modes and live metadata completely while preserving MetalTerm scrollback and terminal color overrides.
- Handled complete G0–G3 character-set designation sequences without increasing terminal memory use.
- Matched reverse-wrap behavior for backspace and backward cursor movement across lines.
- Ended stale synchronized-output blocks when a terminal window is resized, so later terminal updates remain visible.
- Kept terminal content, cursor placement, and deferred wrapping stable through window resizes, and made full-screen apps—including ones launched while a new window is still starting—use the complete resized window.
- Made mouse tracking honor the latest requested event level while keeping mode queries accurate.
- Restored complete cursor state across save/restore sequences and alternate-screen transitions.
- Kept grapheme clustering enabled in MetalTerm sessions while matching libghostty-vt's standalone mode 2027 defaults and resets.
- Preserved every combining mark in long grapheme clusters instead of silently truncating their text.
- Kept Unicode 17 grapheme clusters intact across streamed input, terminal controls, resizes, and screen switches.
- Applied valid Unicode emoji variation selectors to grapheme width without losing styling, links, or neighboring text.
- Kept family and other ZWJ emoji in one grapheme in optimized release builds.
