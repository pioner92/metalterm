//! File and directory links found under a held Command pointer.
//!
//! The terminal does not index output or mirror a directory tree. A request is built only
//! when the pointer crosses into a new text fragment, then one process-wide worker checks
//! the small candidate set against the filesystem. That keeps the idle/output/render paths
//! free of scans, syscalls and per-link storage while still accepting bare names such as
//! `Cargo.toml` and `src`.

use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};

use mt_core::GridSource;

use crate::detect::{Link, LinkKind};

/// At most seven non-separator fragments on either side of the pointer. The Cartesian
/// product is therefore bounded to 49 ranges, versus Warp's 32×32 terminal-hover cap.
/// Real paths containing spaces or diagnostic punctuation normally need two or three.
const MAX_SIDE_FRAGMENTS: usize = 7;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PathScan {
    /// The separator-free fragment which gates repeat scans while the pointer crosses it.
    pub(crate) boundary: (u16, u16, u16),
    text: String,
    candidates: Vec<Candidate>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Candidate {
    bytes: Range<usize>,
    link: Link,
    priority: (u8, u8, u8, usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedPath {
    pub(crate) link: Link,
    pub(crate) absolute_path: String,
}

#[derive(Debug)]
struct Request {
    generation: u64,
    active_generation: Arc<AtomicU64>,
    cwd: Option<PathBuf>,
    scan: PathScan,
    reply: mpsc::Sender<Response>,
}

#[derive(Debug)]
struct Response {
    generation: u64,
    path: Option<ResolvedPath>,
}

#[derive(Default)]
struct WorkerState {
    request: Mutex<Option<Request>>,
    ready: Condvar,
}

struct GlobalWorker {
    state: Arc<WorkerState>,
}

impl GlobalWorker {
    fn shared() -> Option<&'static Self> {
        static WORKER: OnceLock<Option<GlobalWorker>> = OnceLock::new();
        WORKER
            .get_or_init(|| {
                let state = Arc::new(WorkerState::default());
                let worker_state = Arc::clone(&state);
                // One worker for the whole app: there is one pointer and therefore only one
                // useful hover lookup at a time. A small explicit stack avoids the default
                // multi-megabyte reservation once per pane used by a per-hover thread.
                std::thread::Builder::new()
                    .name("metalterm-path-link".to_owned())
                    .stack_size(192 * 1024)
                    .spawn(move || worker(worker_state))
                    .ok()
                    .map(|_| Self { state })
            })
            .as_ref()
    }

    fn submit(&self, request: Request) {
        // Latest wins. The pointer may cross several words while a network mount is
        // answering; retaining a queue would spend memory on results nobody can see.
        *self.state.request.lock().expect("path-link request lock") = Some(request);
        self.state.ready.notify_one();
    }
}

/// Per-pane endpoint for the single process-wide filesystem worker.
pub(crate) struct PathLinkResolver {
    generation: u64,
    active_generation: Arc<AtomicU64>,
    reply_tx: mpsc::Sender<Response>,
    reply_rx: mpsc::Receiver<Response>,
}

impl std::fmt::Debug for PathLinkResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PathLinkResolver")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl PathLinkResolver {
    #[must_use]
    pub fn new() -> Self {
        let (reply_tx, reply_rx) = mpsc::channel();
        Self {
            generation: 0,
            active_generation: Arc::new(AtomicU64::new(0)),
            reply_tx,
            reply_rx,
        }
    }

    /// Returns false only if the OS could not create the one shared worker thread. Link
    /// detection is optional UI, so that resource failure must not take down a terminal.
    pub fn request(&mut self, cwd: Option<&str>, scan: PathScan) -> bool {
        self.bump_generation();
        let Some(worker) = GlobalWorker::shared() else {
            return false;
        };
        worker.submit(Request {
            generation: self.generation,
            active_generation: Arc::clone(&self.active_generation),
            cwd: cwd.map(PathBuf::from),
            scan,
            reply: self.reply_tx.clone(),
        });
        true
    }

    /// Invalidates both a queued request and a result already in flight.
    pub fn cancel(&mut self) {
        self.bump_generation();
        self.reply_rx.try_iter().for_each(drop);
    }

    /// Drains completed work and returns only the newest still-current answer.
    pub fn poll(&self) -> Option<Option<ResolvedPath>> {
        self.reply_rx
            .try_iter()
            .filter(|response| response.generation == self.generation)
            .map(|response| response.path)
            .last()
    }

    fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1).max(1);
        self.active_generation
            .store(self.generation, Ordering::Release);
    }
}

impl Default for PathLinkResolver {
    fn default() -> Self {
        Self::new()
    }
}

fn worker(state: Arc<WorkerState>) {
    loop {
        let request = {
            let mut slot = state.request.lock().expect("path-link request lock");
            while slot.is_none() {
                slot = state.ready.wait(slot).expect("path-link request wait");
            }
            slot.take().expect("request was present")
        };
        let path = resolve(&request);
        if request.active_generation.load(Ordering::Acquire) == request.generation {
            let _ = request.reply.send(Response {
                generation: request.generation,
                path,
            });
        }
    }
}

fn resolve(request: &Request) -> Option<ResolvedPath> {
    for candidate in &request.scan.candidates {
        if request.active_generation.load(Ordering::Acquire) != request.generation {
            return None;
        }
        let raw = request.scan.text.get(candidate.bytes.clone())?;
        for (path, has_location) in path_variants(raw) {
            let Some(expanded) = expand_path(&path, request.cwd.as_deref()) else {
                continue;
            };
            let Ok(metadata) = std::fs::metadata(&expanded) else {
                continue;
            };
            if !(metadata.is_file() || metadata.is_dir() && !has_location) {
                continue;
            }
            return Some(ResolvedPath {
                link: candidate.link,
                absolute_path: expanded.to_string_lossy().into_owned(),
            });
        }
    }
    None
}

/// Literal first (a colon and digits are legal in a Unix filename), then prose
/// punctuation, shell escaping, and finally diagnostic `line[:column]` suffixes.
fn path_variants(raw: &str) -> Vec<(String, bool)> {
    let mut variants = Vec::with_capacity(6);
    push_variant(&mut variants, raw.to_owned(), false);

    // `ls -F` appends `*` to executables and `@` to symlinks. Literal still wins for
    // legal filenames that genuinely end with either character.
    let trimmed = raw.trim_end_matches(['.', ',', ';', '!', '?', '*', '@']);
    if trimmed != raw {
        push_variant(&mut variants, trimmed.to_owned(), false);
    }

    if raw.contains('\\') {
        push_variant(&mut variants, unescape_posix(raw), false);
    }

    for (base, _) in [raw, trimmed].into_iter().filter_map(strip_location_suffix) {
        push_variant(&mut variants, base.to_owned(), true);
        if base.contains('\\') {
            push_variant(&mut variants, unescape_posix(base), true);
        }
    }
    variants
}

fn push_variant(out: &mut Vec<(String, bool)>, path: String, location: bool) {
    if !path.is_empty() && !out.iter().any(|(old, _)| old == &path) {
        out.push((path, location));
    }
}

fn unescape_posix(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn strip_location_suffix(raw: &str) -> Option<(&str, &str)> {
    fn digits(text: &str) -> bool {
        !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
    }

    if let Some(open) = raw.rfind(['[', '(']) {
        let close = if raw.as_bytes().get(open) == Some(&b'[') {
            ']'
        } else {
            ')'
        };
        if raw.ends_with(close) {
            let inside = &raw[open + 1..raw.len() - 1];
            let mut parts = inside.split(',').map(str::trim);
            let line = parts.next()?;
            let column = parts.next();
            if digits(line) && column.is_none_or(digits) && parts.next().is_none() {
                return Some((&raw[..open], &raw[open..]));
            }
        }
    }

    let (before_last, last) = raw.rsplit_once(':')?;
    if !digits(last) {
        return None;
    }
    if let Some((before_line, line)) = before_last.rsplit_once(':')
        && digits(line)
        && !before_line.is_empty()
    {
        return Some((before_line, &raw[before_line.len()..]));
    }
    (!before_last.is_empty()).then_some((before_last, &raw[before_last.len()..]))
}

fn expand_path(raw: &str, cwd: Option<&Path>) -> Option<PathBuf> {
    let path = if let Some(rest) = raw.strip_prefix("~/") {
        PathBuf::from(std::env::var_os("HOME")?).join(rest)
    } else {
        PathBuf::from(raw)
    };
    if path.is_absolute() {
        Some(path)
    } else {
        Some(cwd?.join(path))
    }
}

#[derive(Debug)]
struct Grapheme {
    ch: char,
    byte_start: usize,
    byte_end: usize,
    first_col: u16,
    last_col: u16,
}

#[derive(Debug)]
struct Fragment {
    grapheme_start: usize,
    grapheme_end: usize,
    separator: bool,
}

/// Builds the bounded set of possible paths which contain `col` on `row`.
///
/// This follows Warp's useful idea — separators can be part of a filename, so candidates
/// expand across nearby fragments — without storing detected links for the screen or
/// allocating one string per candidate.
#[must_use]
pub(crate) fn candidates_at(source: &dyn GridSource, row: u16, col: u16) -> Option<PathScan> {
    if row >= source.rows() || col >= source.cols() {
        return None;
    }
    let (text, graphemes) = row_graphemes(source, row);
    let grapheme_at = graphemes
        .iter()
        .position(|grapheme| col >= grapheme.first_col && col <= grapheme.last_col)?;
    let fragments = fragments(&graphemes);
    let center = fragments.iter().position(|fragment| {
        grapheme_at >= fragment.grapheme_start && grapheme_at < fragment.grapheme_end
    })?;

    let boundary = &fragments[center];
    let boundary = (
        row,
        graphemes[boundary.grapheme_start].first_col,
        graphemes[boundary.grapheme_end - 1].last_col,
    );

    let mut starts = [0usize; MAX_SIDE_FRAGMENTS];
    let mut start_count = 0;
    for (index, fragment) in fragments[..=center].iter().enumerate().rev() {
        if !fragment.separator {
            starts[start_count] = index;
            start_count += 1;
            if start_count == starts.len() {
                break;
            }
        }
    }
    let mut ends = [0usize; MAX_SIDE_FRAGMENTS];
    let mut end_count = 0;
    for (index, fragment) in fragments.iter().enumerate().skip(center) {
        if !fragment.separator {
            ends[end_count] = index;
            end_count += 1;
            if end_count == ends.len() {
                break;
            }
        }
    }
    let mut candidates = Vec::with_capacity(start_count * end_count);
    for &start in &starts[..start_count] {
        for &end in &ends[..end_count] {
            if start > center || end < center || start > end {
                continue;
            }
            let first = &graphemes[fragments[start].grapheme_start];
            let last = &graphemes[fragments[end].grapheme_end - 1];
            let bytes = first.byte_start..last.byte_end;
            let raw = &text[bytes.clone()];
            if raw.is_empty() || raw.chars().all(|ch| ch.is_ascii_digit()) {
                continue;
            }
            let location_parts = strip_location_suffix(raw).map_or(0, |(_, suffix)| {
                if suffix.starts_with(['[', '(']) {
                    1 + u8::from(suffix.contains(','))
                } else {
                    suffix.bytes().filter(|byte| *byte == b':').count() as u8
                }
            });
            let crosses_column_gap = graphemes
                [fragments[start].grapheme_start..fragments[end].grapheme_end]
                .split(|grapheme| !grapheme.ch.is_whitespace())
                .any(|gap| gap.len() >= 2);
            let direct = start == center && end == center;
            candidates.push(Candidate {
                bytes,
                link: Link {
                    row,
                    first_col: first.first_col,
                    last_col: last.last_col,
                    kind: LinkKind::Path,
                },
                priority: (
                    u8::from(location_parts == 0),
                    u8::MAX - location_parts,
                    if location_parts > 0 || !crosses_column_gap {
                        0
                    } else if direct {
                        1
                    } else {
                        2
                    },
                    usize::MAX - raw.len(),
                ),
            });
        }
    }
    candidates.sort_by_key(|candidate| candidate.priority);
    candidates.dedup_by(|left, right| left.bytes == right.bytes);
    (!candidates.is_empty()).then_some(PathScan {
        boundary,
        text,
        candidates,
    })
}

/// Finds the separator-free fragment under the pointer without constructing the row
/// text or candidate list. Pointer samples inside the same word use this before the
/// allocating scan, which is the overwhelmingly common mouse-move path.
#[must_use]
pub(crate) fn boundary_at(source: &dyn GridSource, row: u16, col: u16) -> Option<(u16, u16, u16)> {
    if row >= source.rows() || col >= source.cols() {
        return None;
    }

    let lead_at = |mut candidate: u16| {
        while candidate > 0
            && source
                .cell(candidate, row)
                .is_some_and(|cell| cell.is_wide_trail())
        {
            candidate -= 1;
        }
        candidate
    };
    let separator_at = |candidate: u16| {
        source.cell(candidate, row).is_none_or(|cell| {
            let cluster = source.cluster(cell.cluster);
            is_separator(cluster.first().copied().unwrap_or(cell.ch))
        })
    };
    let cell_end = |lead: u16| {
        let mut end = lead;
        while end + 1 < source.cols()
            && source
                .cell(end + 1, row)
                .is_some_and(|cell| cell.is_wide_trail())
        {
            end += 1;
        }
        end
    };

    let center = lead_at(col);
    if separator_at(center) {
        return Some((row, center, cell_end(center)));
    }

    let mut first = center;
    while first > 0 {
        let previous = lead_at(first - 1);
        if separator_at(previous) {
            break;
        }
        first = previous;
    }

    let mut last = cell_end(center);
    while last + 1 < source.cols() {
        let next = last + 1;
        if separator_at(next) {
            break;
        }
        last = cell_end(next);
    }
    Some((row, first, last))
}

/// Identity of the row/cwd request without constructing row text or candidates. Used
/// for rebuilds and click validation, where the common answer is "nothing changed".
pub(crate) fn fingerprint_at(
    source: &dyn GridSource,
    row: u16,
    boundary: (u16, u16, u16),
    cwd: Option<&str>,
) -> u64 {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    boundary.hash(&mut hash);
    cwd.hash(&mut hash);
    for col in 0..source.cols() {
        let Some(cell) = source.cell(col, row) else {
            ' '.hash(&mut hash);
            continue;
        };
        if cell.is_wide_trail() {
            continue;
        }
        let cluster = source.cluster(cell.cluster);
        if cluster.is_empty() {
            cell.ch.hash(&mut hash);
            for &mark in cell.marks.iter().take_while(|mark| **mark != '\0') {
                mark.hash(&mut hash);
            }
        } else {
            for ch in cluster {
                ch.hash(&mut hash);
            }
        }
    }
    hash.finish()
}

fn row_graphemes(source: &dyn GridSource, row: u16) -> (String, Vec<Grapheme>) {
    let mut text = String::with_capacity(usize::from(source.cols()));
    let mut graphemes: Vec<Grapheme> = Vec::with_capacity(usize::from(source.cols()));
    for col in 0..source.cols() {
        let Some(cell) = source.cell(col, row) else {
            let byte_start = text.len();
            text.push(' ');
            graphemes.push(Grapheme {
                ch: ' ',
                byte_start,
                byte_end: text.len(),
                first_col: col,
                last_col: col,
            });
            continue;
        };
        if cell.is_wide_trail() {
            if let Some(previous) = graphemes.last_mut() {
                previous.last_col = col;
            }
            continue;
        }
        let cluster = source.cluster(cell.cluster);
        let byte_start = text.len();
        if cluster.is_empty() {
            text.push(cell.ch);
            for &mark in cell.marks.iter().take_while(|mark| **mark != '\0') {
                text.push(mark);
            }
        } else {
            for &ch in cluster {
                text.push(ch);
            }
        }
        // One record per displayed grapheme, not per Unicode scalar. A combining
        // mark inherits its base cell's separator class; treating it as a new fragment
        // made `space + combining mark` leak the space into the following path.
        graphemes.push(Grapheme {
            ch: cluster.first().copied().unwrap_or(cell.ch),
            byte_start,
            byte_end: text.len(),
            first_col: col,
            last_col: col,
        });
    }
    (text, graphemes)
}

fn fragments(graphemes: &[Grapheme]) -> Vec<Fragment> {
    let mut out = Vec::new();
    let mut start = 0;
    while start < graphemes.len() {
        let separator = is_separator(graphemes[start].ch);
        let mut end = start + 1;
        if !separator {
            while end < graphemes.len() && !is_separator(graphemes[end].ch) {
                end += 1;
            }
        }
        out.push(Fragment {
            grapheme_start: start,
            grapheme_end: end,
            separator,
        });
        start = end;
    }
    out
}

fn is_separator(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '(' | ')'
                | ':'
                | '\\'
                | ','
                | '"'
                | '\''
                | '['
                | ']'
                | '{'
                | '}'
                | '<'
                | '>'
                | ';'
                | '|'
                | '`'
                | '='
                | '│'
                | '├'
                | '└'
                | '─'
                | '┬'
                | '┴'
                | '┼'
                | '║'
                | '╠'
                | '╚'
                | '═'
                | '╦'
                | '╩'
                | '╬'
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_core::{StaticGrid, Term};

    fn grid(text: &str) -> StaticGrid {
        StaticGrid::new(
            &[text.to_owned()],
            text.chars().count() as u16,
            1,
            0xff_ff_ff_ff,
        )
    }

    #[test]
    fn bare_file_and_folder_are_candidates() {
        let source = grid("Cargo.toml src ordinary prose");
        let file = candidates_at(&source, 0, 3).unwrap();
        assert!(
            file.candidates
                .iter()
                .any(|candidate| { &file.text[candidate.bytes.clone()] == "Cargo.toml" })
        );
        let folder = candidates_at(&source, 0, 12).unwrap();
        assert!(
            folder
                .candidates
                .iter()
                .any(|candidate| { &folder.text[candidate.bytes.clone()] == "src" })
        );
    }

    #[test]
    fn location_suffix_is_kept_in_the_link_candidate() {
        let source = grid("src/render.rs:42:18");
        let scan = candidates_at(&source, 0, 5).unwrap();
        let first = &scan.candidates[0];
        assert_eq!(&scan.text[first.bytes.clone()], "src/render.rs:42:18");
        assert_eq!((first.link.first_col, first.link.last_col), (0, 18));
    }

    #[test]
    fn nearby_fragments_allow_spaces_in_a_path() {
        let source = grid("open My Folder/read me.md now");
        let scan = candidates_at(&source, 0, 12).unwrap();
        assert!(
            scan.candidates
                .iter()
                .any(|candidate| { &scan.text[candidate.bytes.clone()] == "My Folder/read me.md" })
        );
    }

    #[test]
    fn cheap_boundary_matches_the_allocating_scan() {
        for text in ["Cargo.toml src", "Screen Studio Projects", "src/main.rs:42"] {
            let source = grid(text);
            for col in 0..source.cols() {
                let Some(scan) = candidates_at(&source, 0, col) else {
                    continue;
                };
                assert_eq!(
                    boundary_at(&source, 0, col),
                    Some(scan.boundary),
                    "{text} at {col}"
                );
            }
        }
    }

    #[test]
    fn cheap_boundary_matches_wide_and_combining_cells() {
        for text in [
            "猫の写真/file.txt",
            "cafe\u{301}/notes.md",
            "x \u{301}path-after-marked-space",
        ] {
            let mut source = Term::new(40, 1);
            source.advance(text.as_bytes(), 0);
            for col in 0..source.cols() {
                let Some(scan) = candidates_at(&source, 0, col) else {
                    continue;
                };
                assert_eq!(
                    boundary_at(&source, 0, col),
                    Some(scan.boundary),
                    "{text} at {col}"
                );
            }
        }
    }

    #[test]
    fn candidate_count_is_strictly_bounded() {
        let line = "a ".repeat(300);
        let source = grid(&line);
        let scan = candidates_at(&source, 0, 300).unwrap();
        assert!(scan.candidates.len() <= MAX_SIDE_FRAGMENTS * MAX_SIDE_FRAGMENTS);
    }

    #[test]
    fn varied_unicode_rows_keep_candidate_ranges_and_columns_valid() {
        const ALPHABET: [char; 16] = [
            'a', 'Z', '9', ' ', '/', '.', ':', '\\', '(', ')', '[', ']', '@', '猫', 'é', '\u{301}',
        ];
        let mut state = 0x9e37_79b9_u32;
        for _ in 0..128 {
            let mut text = String::new();
            for _ in 0..48 {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                text.push(ALPHABET[state as usize % ALPHABET.len()]);
            }
            let mut source = Term::new(100, 1);
            source.advance(text.as_bytes(), 0);
            for col in 0..source.cols() {
                let Some(scan) = candidates_at(&source, 0, col) else {
                    continue;
                };
                let cheap = boundary_at(&source, 0, col);
                if cheap != Some(scan.boundary) {
                    let cells: Vec<_> = (col.saturating_sub(3)..(col + 4).min(source.cols()))
                        .map(|at| {
                            source.cell(at, 0).map(|cell| {
                                (
                                    at,
                                    cell.ch,
                                    cell.is_wide_trail(),
                                    source.cluster(cell.cluster).to_vec(),
                                )
                            })
                        })
                        .collect();
                    panic!(
                        "{text:?} at {col}: cheap={cheap:?}, full={:?}, cells={cells:?}",
                        scan.boundary
                    );
                }
                assert!(scan.candidates.len() <= MAX_SIDE_FRAGMENTS * MAX_SIDE_FRAGMENTS);
                for candidate in &scan.candidates {
                    assert!(scan.text.get(candidate.bytes.clone()).is_some());
                    assert!((candidate.link.first_col..=candidate.link.last_col).contains(&col));
                }
            }
        }
    }

    #[test]
    fn resolves_files_directories_and_numeric_suffixes() {
        let dir = std::env::temp_dir().join(format!(
            "metalterm-path-link-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("Downloads")).unwrap();
        std::fs::create_dir_all(dir.join("Studio")).unwrap();
        std::fs::create_dir_all(dir.join("Screen Studio")).unwrap();
        std::fs::create_dir_all(dir.join("Screen Studio Projects")).unwrap();
        std::fs::create_dir_all(dir.join("Applications    Downloads    Music")).unwrap();
        std::fs::write(dir.join("Cargo.toml"), "[package]\n").unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(dir.join("session.vim"), "set number\n").unwrap();
        std::fs::write(dir.join("run-me"), "#!/bin/sh\n").unwrap();
        std::fs::write(dir.join("shortcut"), "target\n").unwrap();

        for (text, col, expected) in [
            ("Cargo.toml", 3, "Cargo.toml"),
            ("src", 1, "src"),
            ("src/main.rs:12:4", 5, "src/main.rs"),
            ("Applications    Downloads    Music", 18, "Downloads"),
            (
                "Music    Screen Studio Projects    WebstormProjects",
                19,
                "Screen Studio Projects",
            ),
            ("myenv    session.vim    Sites", 15, "session.vim"),
            ("run-me*", 2, "run-me"),
            ("shortcut@", 3, "shortcut"),
        ] {
            let scan = candidates_at(&grid(text), 0, col).unwrap();
            let (reply, _rx) = mpsc::channel();
            let active = Arc::new(AtomicU64::new(1));
            let request = Request {
                generation: 1,
                active_generation: active,
                cwd: Some(dir.clone()),
                scan,
                reply,
            };
            let found = resolve(&request).expect(text);
            assert_eq!(
                Path::new(&found.absolute_path).file_name().unwrap(),
                Path::new(expected).file_name().unwrap()
            );
        }

        // An unknown cwd must not let an earlier relative combination prevent the
        // absolute candidate under the pointer from being checked.
        let absolute = dir.join("Cargo.toml");
        let text = format!("missing {}", absolute.display());
        let scan = candidates_at(&grid(&text), 0, 10).unwrap();
        let (reply, _rx) = mpsc::channel();
        let request = Request {
            generation: 1,
            active_generation: Arc::new(AtomicU64::new(1)),
            cwd: None,
            scan,
            reply,
        };
        assert_eq!(resolve(&request).unwrap().absolute_path, absolute);

        std::fs::remove_dir_all(dir).unwrap();
    }
}
