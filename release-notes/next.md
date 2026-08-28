## What's new

- Added an opt-in setting that lets macOS restore terminal windows to their previous Spaces after login.
- Added Ghostty-style confirmation before closing panes, tabs, windows, or the app when a foreground process is running or a window contains multiple tabs, with configurable never, running, and always modes.
- Added SGR-pixel mouse reporting for applications that request precise device-pixel coordinates.
- Made files and folders in focused terminal windows openable with ⌘-click, including bare `ls` names, paths with spaces, and historical relative paths.
- Added right-aligned execution times and smoothly animated live command status, with an adjustable display threshold in Settings.
- Added adjustable macOS background blur that follows Reduce Transparency and stays off for fully opaque windows.

## Changed

## Fixed

- Handled complete G0–G3 character-set designation sequences without increasing terminal memory use.
- Matched reverse-wrap behavior for backspace and backward cursor movement across lines.
- Ended stale synchronized-output blocks when a terminal window is resized, so later terminal updates remain visible.
- Kept terminal content, cursor placement, margins, and deferred wrapping stable through window resizes.
- Made mouse tracking honor the latest requested event level while keeping mode queries accurate.
- Restored complete cursor state across save/restore sequences and alternate-screen transitions.
- Kept grapheme clustering enabled in MetalTerm sessions while matching libghostty-vt's standalone mode 2027 defaults and resets.
- Preserved every combining mark in long grapheme clusters instead of silently truncating their text.
- Kept Unicode 17 grapheme clusters intact across streamed input, terminal controls, resizes, and screen switches.
- Applied valid Unicode emoji variation selectors to grapheme width without losing styling, links, or neighboring text.
- Kept family and other ZWJ emoji in one grapheme in optimized release builds.
- Cleared terminal selections with Escape, typed input, ordinary navigation keys, and IME composition while preserving keyboard selection and each key's normal terminal action.
- Cleared the query and all match highlights whenever Find is closed.
- Kept terminal history continuous during animated multi-line and repeated output instead of briefly opening a blank band at the top of the window.
- Made trackpad and precise-mouse history scrolling update smoothly at the display refresh rate, settle consistently at the live bottom, stop promptly after momentum ends, and restore zero-frame idle.
