# Metalterm vte fork

This directory starts from `vte` 0.14.1 and retains its Apache-2.0/MIT licensing.

Metalterm adds one backward-compatible `Perform::print_str` callback. The parser uses it
for contiguous printable ASCII spans; its default implementation calls the original
per-character `print`, so consumers that do not override it keep upstream behaviour.
