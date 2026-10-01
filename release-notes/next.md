## What's new

## Changed

- Tab hover and selection now look the same in every theme: inactive tabs show a faint
  pill, hover brightens it noticeably, and the selected tab stands out clearly. The new-tab
  and tab-list buttons now use the same hover tone.

## Fixed

- Fixed Ctrl shortcuts on non-Latin keyboard layouts in applications using the Kitty
  keyboard protocol, including Claude Code.
- Fixed Ctrl+Enter opening the context menu instead of reaching terminal applications.
- Fixed zsh command history being kept apart from other terminals: commands typed elsewhere
  now appear in Metalterm, and commands run in Metalterm are saved to your usual history
  file instead of being lost after an update. Up arrow also no longer steps through the
  whole history twice.
- Fixed the next/previous tab shortcuts (⌘⇧] and ⌘⇧[), which only switched tabs while a
  non-Latin keyboard layout was active.
- Fixed command output pressing against the input dock after running `source ~/.zshrc`
  with prompt themes such as Pure.
- Fixed the whole window briefly flashing to a flat background when switching to, closing,
  or moving a tab, and a tab you switched back to fading in from a dimmed state.
- Fixed a "maximum nested function level reached" error on every zsh prompt, and the input
  dock going unresponsive with it, when fast-syntax-highlighting or an older
  zsh-syntax-highlighting loaded after startup or was sourced again.
- Fixed the settings window footer naming ⌘, as the way to close it; it now shows Esc,
  the key that actually closes the window.
- Fixed Find and the command palette ignoring input methods: Korean text now composes
  into the field as syllables instead of separate letters, so searching for text like 하이
  finds it.
