## What's new

- Added an opt-in setting that lets macOS restore terminal windows to their previous Spaces after login.
- Added confirmation before closing panes, tabs, windows, or the app when a foreground process is running or a window contains multiple tabs, with configurable never, running, and always modes.
- Made files and folders in focused terminal windows openable with ⌘-click, including bare `ls` names, paths with spaces, and historical relative paths.
- Added right-aligned execution times and a smoothly animated live command status with a soft fade-in and an adjustable display threshold in Settings.
- Added adjustable macOS background blur that follows Reduce Transparency and stays off for fully opaque windows, plus control over whether window opacity includes the header and status bars.

## Changed

## Fixed

- Cleared terminal selections with Escape, typed input, ordinary navigation keys, and IME composition while preserving keyboard selection and each key's normal terminal action.
- Cleared the query and all match highlights whenever Find is closed.
- Kept terminal history continuous during animated multi-line and repeated output instead of briefly opening a blank band at the top of the window.
- Made trackpad and precise-mouse history scrolling update smoothly at the display refresh rate, settle consistently at the live bottom, stop promptly after momentum ends, and restore zero-frame idle.
