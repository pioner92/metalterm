## What's new

- Added a Reset all button that restores every setting to its default value.
- Added support for dragging files from Finder or pasting files and images into the prompt as safely escaped paths.

## Changed

- Improved compatibility with terminal applications by advertising more supported capabilities while preserving the legacy terminal-name alias.

## Fixed

- GNU `ls` now accepts Metalterm's generated color palette without errors or losing colored output.
- Pasted text now appears in the pinned command line immediately.
- Background terminal content continues updating correctly.
- Command status colors remain correct when Zsh precmd hooks print additional output.
