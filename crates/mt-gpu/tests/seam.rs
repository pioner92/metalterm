//! The seam: production code in this crate — and in `mt-shell`, which draws through it —
//! talks to `Session`, never to `mt_core::Term`.
//!
//! A migration to another engine is a change inside `mt-core` only for as long as this
//! holds. Tests may still build a `Term` as a `GridSource`/`LineSource` double — they
//! exercise the renderer, not the model.
//!
//! **What ends the scan of a file, and what doesn't:** a `#[cfg(test)]` immediately
//! followed by `mod ` ends it — that is a trailing test module, which can run thousands
//! of lines and contain `format!("…{x}…")`, and a brace counter let loose on that would
//! desync and silently reclassify test lines as production. A `#[cfg(test)]` on anything
//! else (a single `fn`, `impl`, …) does **not** end the scan: only that one item's span
//! is skipped — found by counting braces (ignoring `"…"` string contents and `//`
//! comments so a stray brace in either can't fool it), or by the item's own `;` if it
//! never opens a brace at all. Scanning resumes right after the item.
//!
//! This second case used to not exist: any `#[cfg(test)]` ended the scan, full stop. That
//! was a Critical review finding — `search.rs` gates `impl LineSource for mt_core::Term`
//! item-by-item, not inside a module, and everything below it up to the real `mod` (the
//! production `impl LineSource for Session`, `Scan`, `sweep`, `refresh_live`, …) was
//! invisible to this test. Proven with a planted `mt_core::Term` reference inside
//! `Scan::sync` that the old scan never saw.
//!
//! **Limitation:** the item-skip counter is not a real parser — raw strings (`r"…"`) and
//! block comments (`/* … */`) aren't recognised, so a brace inside either would desync
//! it. None of this codebase's `#[cfg(test)]` items use either today. And a `mod tests`
//! gated any other way (a differently named `cfg`, or no `#[cfg(test)]` at column zero)
//! is still invisible to this scan and would pass unguarded — unchanged from before.

use std::fs;
use std::path::Path;

fn production_lines(path: &Path) -> Vec<(usize, String)> {
    let text = fs::read_to_string(path).expect("read source");
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.trim_start().starts_with("#[cfg(test)]") {
            let mut next = i + 1;
            while next < lines.len() && lines[next].trim().is_empty() {
                next += 1;
            }
            if next < lines.len() && lines[next].trim_start().starts_with("mod ") {
                break;
            }
            i = skip_gated_item(&lines, i);
            continue;
        }
        out.push((i + 1, line.to_string()));
        i += 1;
    }
    out
}

/// The line past a `#[cfg(test)]`-gated single item, found by tracking brace depth from
/// `start` (the attribute's own line) onward. `"…"` string contents and `//` comments are
/// skipped char-by-char so a brace inside either can't end the item early or late; an
/// item that never opens a brace (`#[cfg(test)] use …;`) ends at its own top-level `;`.
fn skip_gated_item(lines: &[&str], start: usize) -> usize {
    let mut depth: i32 = 0;
    let mut opened = false;
    let mut in_string = false;
    let mut i = start;
    while i < lines.len() {
        let mut chars = lines[i].chars().peekable();
        while let Some(c) = chars.next() {
            if in_string {
                match c {
                    '\\' => {
                        chars.next(); // an escaped quote must not close the string early
                    }
                    '"' => in_string = false,
                    _ => {}
                }
                continue;
            }
            match c {
                '"' => in_string = true,
                '/' if chars.peek() == Some(&'/') => break, // line comment: rest is text
                '{' => {
                    depth += 1;
                    opened = true;
                }
                '}' => {
                    depth -= 1;
                    if opened && depth == 0 {
                        return i + 1;
                    }
                }
                ';' if !opened && depth == 0 => return i + 1,
                _ => {}
            }
        }
        i += 1;
    }
    // Never balanced — conservatively skip to EOF rather than guess. Hasn't happened for
    // any item in this codebase; if it ever does, this scan goes blind for the rest of
    // the file, same failure mode as the old whole-file cutoff, not a new one.
    lines.len()
}

#[test]
fn production_code_does_not_reach_through_session_into_term() {
    let mut offenders = Vec::new();
    // `../mt-shell/src`: cargo runs an integration test's binary with its crate root
    // (`crates/mt-gpu`) as the working directory, so mt-shell is a sibling step up.
    for dir in ["src", "../mt-shell/src"] {
        for entry in walk(dir) {
            for (line_no, line) in production_lines(&entry) {
                if line.contains(".term()") || line.contains(".term_mut()") {
                    offenders.push(format!("{}:{line_no}: {}", entry.display(), line.trim()));
                }
                if line.contains("mt_core::Term") {
                    offenders.push(format!("{}:{line_no}: {}", entry.display(), line.trim()));
                }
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
