## What's new

- Added ⌘A to select all terminal output, ⌘E to search the selection, and ⌘J to jump back to it.
- Added update indicators and an Update action in Settings when an installation is available.

## Changed

- Homebrew installs now support both Apple silicon and Intel Macs from the same cask.
- High-volume command output now parses and drains substantially faster through direct
  printable-run processing, with 25% smaller screen and scrollback cells, tightly bounded
  line-storage reuse, and no dormant glyph-animation state.

## Fixed

- High-volume command output now remains visibly streaming instead of appearing frozen
  until the command finishes.
