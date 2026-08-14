//! The seam: production code in this crate — and in `mt-shell`, which draws through it —
//! talks to `Session`, never to `mt_core::Term`.
//!
//! A migration to another engine is a change inside `mt-core` only for as long as this
//! holds. Tests may still build a `Term` as a `GridSource`/`LineSource` double — they
//! exercise the renderer, not the model.
//!
//! **Limitation:** "production" means "before the first line starting `#[cfg(test)]`" —
//! how the leak count that motivated this test was taken. A `mod tests` gated any other
//! way (a differently named `cfg`, or no `#[cfg(test)]` at column zero) is invisible to
//! this scan and would pass unguarded.

use std::fs;
use std::path::Path;

fn production_lines(path: &Path) -> Vec<(usize, String)> {
    let text = fs::read_to_string(path).expect("read source");
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim_start().starts_with("#[cfg(test)]") {
            break;
        }
        out.push((i + 1, line.to_string()));
    }
    out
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
