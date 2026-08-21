## What's new

- Added ⌘A to select all terminal output, ⌘E to search the selection, and ⌘J to jump back to it.
- Added mouse and Shift-arrow selection with ⌘C copying in the custom command input.
- Added update indicators and an Update action in Settings when an installation is available.
- Added Help menu links for reporting an issue and viewing release notes.

## Changed

- Homebrew installs now support both Apple silicon and Intel Macs from the same cask.
- High-volume command output now parses and drains about 11× faster than the previous
  release's recorded baseline (16–17 → 183–186 MB/s), with 2.5× fewer parser allocations
  (22,505 → 9,034) and 25% smaller screen and scrollback cells.

## Fixed

- High-volume command output now remains visibly streaming instead of appearing frozen
  until the command finishes.
- Fixed repeated Unicode characters becoming garbled in terminal applications.
