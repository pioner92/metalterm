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
//! **A file whose own first line is `#![cfg(test)]` is skipped whole, unscanned.** This is
//! the shape a `#[cfg(test)] #[path = "…"] mod tests;` declaration produces: the outer
//! attribute lives in the *parent* file, on the `mod` item, not in the child file that is
//! the module's body — so a child file split out this way carries no `#[cfg(test)]` line of
//! its own for the brace-balanced skip above to find, and every `Term` it legitimately builds
//! as a fixture would read as a leak. The inner attribute closes that gap by making the file
//! self-declaring: `#![cfg(test)]` as its own first line means "this whole file only exists
//! under `cfg(test)`" regardless of how something elsewhere includes it, which is also true
//! independent of this scanner — cargo itself will not compile the file into a non-test
//! build even if the parent's own gate were ever dropped by mistake.
//!
//! **What counts as an offender**, on every surviving (non-gated) line, *after* stripping
//! `"…"`/raw-string interiors and `//` comment text from it (so a real name only spelled in
//! prose or in a string literal doesn't fail the build — `search.rs` has a doc comment that
//! says `` the `Term` impl `` in plain words, and a naive scan of the untouched line would
//! catch that): the bare word `Term` (`\bTerm\b` — not part of a longer identifier like
//! `TermState`), or the substrings `.term()`, `.term_mut()`, `Session::term`. Bare-word
//! `Term` alone would already catch `mt_core::Term`, `Term as Engine`, `&Term`, a renamed
//! crate's `core::Term`, and a multi-line brace import that puts `Term,` on its own line —
//! every spelling of *naming the type* — the three substrings on top of it catch the ways
//! of *calling the method* that don't happen to mention the type by name: `session.term()`,
//! `session.term_mut()`, and the UFCS forms `Session::term(x)` / `Session::term_mut(x)`
//! (the last one matches too — `Session::term_mut` contains `Session::term` as a prefix).
//!
//! **Found and closed on the way to here, three review findings against this file, each
//! real and each closed without weakening what came before it:**
//!
//! 1. **Critical.** The first version ended the scan at the first `#[cfg(test)]`, full
//!    stop — blind to everything after it. `search.rs` gated `impl LineSource for
//!    mt_core::Term` item-by-item, not inside a module, and production code sat right
//!    after it (`impl LineSource for Session`, `Scan`, `sweep`, `refresh_live`, …).
//! 2. **Critical.** The fix for (1) still treated any `#[cfg(test)] mod` as the permanent
//!    end of the file. `variants.rs` gated `mod decay_scale_tests` at line 218 — not its
//!    last item; six real production items followed it before the file's true trailing
//!    `mod tests`. `cadence.rs` had the identical shape at a second location.
//! 3. **Critical.** Even scanning every production line correctly, three literal substring
//!    checks (`.term()`, `.term_mut()`, `mt_core::Term`) miss any spelling that doesn't
//!    contain one of those three exact strings — a multi-line brace import, a `Term as
//!    Engine` rename, a renamed-crate alias, or a UFCS call `Session::term(x)` all reached
//!    the type or the method without tripping any of the three. This is what the bare-word
//!    `Term` match plus `Session::term` above closes.
//!
//! **Never silently skip what it cannot parse.** The brace/string/char/raw-string counter
//! that finds a gated span's extent is not a real parser. If it ever runs off the end of a
//! file without balancing — which real Rust source should never do, since it always
//! compiles — that is treated as a test failure naming the file and line, not as "nothing
//! more to see here." An unscannable region must be looked at by a person, not silently
//! trusted.
//!
//! **What the lexer recognises**, so a brace, quote or `//` inside one of these can't
//! confuse either the span counter or the comment/string stripper: `"…"` strings
//! (`\`-escaped, including ones that span lines), raw strings (`r"…"`, `r#"…"#`, any number
//! of `#`s, also spanning lines), `'x'` char literals (including `'\u{7f}'`, without
//! mistaking a lifetime like `'a` for one), and `//` line comments. **What it does not
//! recognise:** block comments (`/* … */`). None exist in either scanned tree today
//! (checked) — if one is ever added inside a gated span, the failure mode is the loud one
//! above, not a silent miscount.
//!
//! **The list of directories scanned is not derived from the workspace — it is named
//! below, by hand.** A new production crate that talks to `Session` would be silently
//! unguarded until someone adds it here; the assertion beside the list only catches an
//! empty or missing directory, not a missing *entry*.

use std::fs;
use std::path::Path;

enum Mode {
    Code,
    Str,
    RawStr(usize),
}

fn production_lines(path: &Path) -> Result<Vec<(usize, String)>, String> {
    let text = fs::read_to_string(path).expect("read source");
    let lines: Vec<&str> = text.lines().collect();
    // A whole-file gate: the first substantive line (leading blank lines and `//`-comment
    // lines don't count) is `#![cfg(test)]`. See the module doc comment for why this exists
    // — it is the shape a `#[cfg(test)] #[path = "…"] mod tests;` split produces, where the
    // outer attribute lives in the parent file and this file has none of its own.
    let first_real = lines
        .iter()
        .find(|l| !l.trim().is_empty() && !l.trim_start().starts_with("//"));
    if first_real.is_some_and(|l| l.trim() == "#![cfg(test)]") {
        return Ok(Vec::new());
    }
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

/// Removes `"…"`/raw-string interiors and `//` comment text from `line`, carrying `mode`
/// across calls the same way `skip_gated_span` carries its own — a string can still be
/// open at the end of one line and close partway through the next. Kept as a separate,
/// hand-written lexer rather than sharing code with `skip_gated_span`: the two answer
/// different questions (brace depth vs. cleaned text) over the same grammar, and a change
/// to what counts as a string, a raw string or a char literal belongs in both.
///
/// Char literals are copied through untouched rather than stripped — `'x'`, `'\n'`,
/// `'\u{7f}'`, none of them can spell `Term`, `.term()`, `.term_mut()` or `Session::term`
/// by themselves, so there is nothing to hide there. What matters is only that a `'"'` char
/// literal's quote does not get mistaken for the start of a real string, which would
/// swallow the rest of the line as if it were string content.
fn strip_strings_and_comments(mode: &mut Mode, line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut ci = 0;
    while ci < chars.len() {
        let c = chars[ci];
        match *mode {
            Mode::Str => match c {
                '\\' => ci += 1,
                '"' => *mode = Mode::Code,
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
                        *mode = Mode::Code;
                    }
                }
            }
            Mode::Code => match c {
                '/' if chars.get(ci + 1) == Some(&'/') => break,
                '"' => *mode = Mode::Str,
                '\'' => {
                    if chars.get(ci + 1) == Some(&'\\') {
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
                            for k in ci..=j {
                                out.push(chars[k]);
                            }
                            ci = j;
                        } else {
                            out.push(c);
                        }
                    } else if chars.get(ci + 2) == Some(&'\'') {
                        out.push(c);
                        out.push(chars[ci + 1]);
                        out.push(chars[ci + 2]);
                        ci += 2;
                    } else {
                        out.push(c); // a lifetime — bare `'`, harmless to keep
                    }
                }
                'r' if matches!(chars.get(ci + 1), Some('"') | Some('#')) => {
                    let mut n = 0;
                    let mut j = ci + 1;
                    while chars.get(j) == Some(&'#') {
                        n += 1;
                        j += 1;
                    }
                    if chars.get(j) == Some(&'"') {
                        *mode = Mode::RawStr(n);
                        ci = j;
                    } else {
                        out.push(c);
                    }
                }
                _ => out.push(c),
            },
        }
        ci += 1;
    }
    out
}

/// Whether `text` contains the bare word `Term` — not as part of a longer identifier like
/// `TermState` or `LongTerm`. No regex in this workspace by design (`search.rs`'s own doc
/// comment says so, and writes its own matcher for the same reason); hand-rolled ASCII word
/// boundaries are simple enough not to need one. Byte-level, not `char`-level, so a
/// multi-byte UTF-8 character adjacent to a match can never land the check on a non-char
/// boundary — safe by construction, since every continuation byte has its high bit set and
/// `Term`'s own bytes are all plain ASCII, so a real multi-byte character can never be
/// mistaken for part of the needle either.
fn contains_word_term(text: &str) -> bool {
    let bytes = text.as_bytes();
    let needle = b"Term";
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut i = 0;
    while i + needle.len() <= bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            let before_ok = i == 0 || !is_ident(bytes[i - 1]);
            let after_ok = i + needle.len() == bytes.len() || !is_ident(bytes[i + needle.len()]);
            if before_ok && after_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[test]
fn production_code_does_not_reach_through_session_into_term() {
    let mut offenders = Vec::new();
    // `../mt-shell/src`: cargo runs an integration test's binary with its crate root
    // (`crates/mt-gpu`) as the working directory, so mt-shell is a sibling step up. This
    // list is not derived from the workspace and must grow by hand alongside it — a new
    // production crate that talks to `Session` is unguarded until it is added here.
    let dirs = ["src", "../mt-shell/src"];
    for dir in dirs {
        let files = walk(dir);
        assert!(
            !files.is_empty(),
            "{dir} produced no .rs files — is the path still right?"
        );
        for entry in files {
            match production_lines(&entry) {
                Ok(lines) => {
                    let mut mode = Mode::Code;
                    for (line_no, line) in lines {
                        let cleaned = strip_strings_and_comments(&mut mode, &line);
                        let hit = contains_word_term(&cleaned)
                            || cleaned.contains(".term()")
                            || cleaned.contains(".term_mut()")
                            || cleaned.contains("Session::term");
                        if hit {
                            offenders.push(format!(
                                "{}:{line_no}: {}",
                                entry.display(),
                                line.trim()
                            ));
                        }
                    }
                }
                Err(reason) => offenders.push(format!("UNSCANNABLE: {reason}")),
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "the seam leaked:\n{}",
        offenders.join("\n")
    );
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
