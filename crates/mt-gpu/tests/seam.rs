//! The seam: production code in this crate — and in `mt-shell`, which draws through it —
//! talks to `Session`, never to `mt_core::Term`.
//!
//! A migration to another engine is a change inside `mt-core` only for as long as this
//! holds. Tests may still build a `Term` as a `GridSource`/`LineSource` double — they
//! exercise the renderer, not the model.
//!
//! **How a `#[cfg(test)]` span is handled:** every one — whether it gates a single item
//! (a `fn`, an `impl`, …) or a whole `mod` block — is skipped by finding its brace-balanced
//! extent, and scanning resumes right after it. This is deliberately *not* "a `mod` ends the
//! file": a file can have a `#[cfg(test)] mod` that is not its last item, with production
//! code after it and another gated span — possibly another `mod` — after that, and this scan
//! has to walk the whole chain. It does, because the outer loop just keeps going: there is
//! no separate "the rest of the file is test code" branch to get wrong.
//!
//! This found two real gaps on the way to here, both Critical review findings against this
//! file, neither a mistake in the production code it guards:
//!
//! 1. The first version ended the scan at the first `#[cfg(test)]`, full stop — blind to
//!    everything after it. `search.rs` gates `impl LineSource for mt_core::Term`
//!    item-by-item, not inside a module, and production code sat right after it
//!    (`impl LineSource for Session`, `Scan`, `sweep`, `refresh_live`, …).
//! 2. The next version fixed that for single items but still treated any `#[cfg(test)] mod`
//!    as the permanent end of the file. `variants.rs` gates `mod decay_scale_tests` at line
//!    218 — not its last item; `FoldRow`, `impl BlockFold`, `impl NewLine`, `impl Keypress`,
//!    `bezier`, `duration_scale` all follow it, before the file's real trailing `mod tests`.
//!
//! **Never silently skip what it cannot parse.** The brace/string/char/raw-string counter
//! below is not a real parser. If it ever runs off the end of a file without balancing —
//! which real Rust source should never do, since it always compiles — that is treated as a
//! test failure naming the file and line, not as "nothing more to see here." An unscannable
//! region must be looked at by a person, not silently trusted.
//!
//! **What the counter recognises**, so a brace, quote or `//` inside one of these can't
//! confuse it: `"…"` strings (`\`-escaped, including ones that span lines), raw strings
//! (`r"…"`, `r#"…"#`, any number of `#`s, also spanning lines), `'x'` char literals
//! (including `'\u{7f}'`, without mistaking a lifetime like `'a` for one), and `//` line
//! comments. **What it does not recognise:** block comments (`/* … */`). None exist in
//! either scanned tree today (checked) — if one is ever added inside a gated span, the
//! failure mode is the loud one above, not a silent miscount.

use std::fs;
use std::path::Path;

fn production_lines(path: &Path) -> Result<Vec<(usize, String)>, String> {
    let text = fs::read_to_string(path).expect("read source");
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.trim_start().starts_with("#[cfg(test)]") {
            match skip_gated_span(&lines, i) {
                Some(next) => {
                    i = next;
                    continue;
                }
                None => {
                    return Err(format!(
                        "{}:{}: a #[cfg(test)] span never balanced its braces — the scan \
                         cannot tell what, if anything, follows it here",
                        path.display(),
                        i + 1
                    ));
                }
            }
        }
        out.push((i + 1, line.to_string()));
        i += 1;
    }
    Ok(out)
}

/// The line past a `#[cfg(test)]`-gated span — a single item or a whole `mod` block, found
/// the same way either way: by tracking brace depth from `start` (the attribute's own line)
/// onward until it returns to zero having been opened, or by the span's own top-level `;`
/// if it never opens a brace at all (`#[cfg(test)] mod foo;`). `None` means the depth never
/// balanced by EOF; see the module doc comment for why that is a hard failure, not a skip.
fn skip_gated_span(lines: &[&str], start: usize) -> Option<usize> {
    enum Mode {
        Code,
        Str,
        RawStr(usize),
    }
    let mut mode = Mode::Code;
    let mut depth: i32 = 0;
    let mut opened = false;
    let mut i = start;
    while i < lines.len() {
        let chars: Vec<char> = lines[i].chars().collect();
        let mut ci = 0;
        while ci < chars.len() {
            let c = chars[ci];
            match mode {
                Mode::Str => match c {
                    '\\' => ci += 1, // the escaped char, whatever it is, isn't the close
                    '"' => mode = Mode::Code,
                    _ => {}
                },
                Mode::RawStr(hashes) => {
                    if c == '"' {
                        let mut n = 0;
                        while n < hashes && chars.get(ci + 1 + n) == Some(&'#') {
                            n += 1;
                        }
                        if n == hashes {
                            ci += n;
                            mode = Mode::Code;
                        }
                    }
                }
                Mode::Code => match c {
                    '/' if chars.get(ci + 1) == Some(&'/') => break, // rest of line is text
                    '"' => mode = Mode::Str,
                    '\'' => {
                        // A char literal or a lifetime — only the former closes with `'`.
                        if chars.get(ci + 1) == Some(&'\\') {
                            // `\u{…}` is the one escape that can hide a brace; every other
                            // escape (`\n`, `\\`, `\'`, `\0`, …) is a single char, and
                            // `\xNN` is that plus two hex digits.
                            let mut j = ci + 2;
                            if chars.get(j) == Some(&'u') && chars.get(j + 1) == Some(&'{') {
                                j += 2;
                                while j < chars.len() && chars[j] != '}' {
                                    j += 1;
                                }
                                if j < chars.len() {
                                    j += 1;
                                }
                            } else if j < chars.len() {
                                let escaped = chars[j];
                                j += 1;
                                if escaped == 'x' {
                                    j += 2;
                                }
                            }
                            if chars.get(j) == Some(&'\'') {
                                ci = j;
                            }
                            // Else: not actually a char literal (malformed, or this
                            // heuristic's edge) — leave `ci` alone, the bare `'` is inert.
                        } else if chars.get(ci + 2) == Some(&'\'') {
                            ci += 2; // 'x' — one plain character
                        }
                        // Else: a lifetime (`'a`, `'static`, `'_`, …) — leave the `'` bare.
                    }
                    'r' if matches!(chars.get(ci + 1), Some('"') | Some('#')) => {
                        let mut n = 0;
                        let mut j = ci + 1;
                        while chars.get(j) == Some(&'#') {
                            n += 1;
                            j += 1;
                        }
                        if chars.get(j) == Some(&'"') {
                            mode = Mode::RawStr(n);
                            ci = j;
                        }
                    }
                    '{' => {
                        depth += 1;
                        opened = true;
                    }
                    '}' => {
                        depth -= 1;
                        if opened && depth == 0 {
                            return Some(i + 1);
                        }
                    }
                    ';' if !opened && depth == 0 => return Some(i + 1),
                    _ => {}
                },
            }
            ci += 1;
        }
        i += 1;
    }
    None
}

#[test]
fn production_code_does_not_reach_through_session_into_term() {
    let mut offenders = Vec::new();
    // `../mt-shell/src`: cargo runs an integration test's binary with its crate root
    // (`crates/mt-gpu`) as the working directory, so mt-shell is a sibling step up.
    for dir in ["src", "../mt-shell/src"] {
        for entry in walk(dir) {
            match production_lines(&entry) {
                Ok(lines) => {
                    for (line_no, line) in lines {
                        if line.contains(".term()") || line.contains(".term_mut()") {
                            offenders.push(format!("{}:{line_no}: {}", entry.display(), line.trim()));
                        }
                        if line.contains("mt_core::Term") {
                            offenders.push(format!("{}:{line_no}: {}", entry.display(), line.trim()));
                        }
                    }
                }
                Err(reason) => offenders.push(format!("UNSCANNABLE: {reason}")),
            }
        }
    }
    assert!(offenders.is_empty(), "the seam leaked:\n{}", offenders.join("\n"));
}

fn walk(dir: &str) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![std::path::PathBuf::from(dir)];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).expect("read_dir") {
            let p = e.expect("entry").path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    out
}
