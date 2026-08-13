//! A log a tester can find, and a crash report they can send.
//!
//! Everything this app says about itself goes to stderr, and a `.app` launched from Finder
//! throws stderr away. So a tester who hits the class of bug `view::guard` swallows returns
//! *nothing*: no exception name, no count, nothing to correlate. This mirrors those lines
//! into `~/Library/Logs/Metalterm/`, which is where macOS users and Console.app already
//! look, and writes a separate report when the process actually dies.
//!
//! Bounded on purpose. A terminal can run for days, and `guard` can fire once a frame; an
//! unbounded log would be the second bug. The file is rotated once at [`MAX_BYTES`] and
//! only one previous generation is kept, so the directory has a ceiling of about 4 MiB
//! whatever happens.
//!
//! Writing is best-effort throughout: a diagnostic channel that can fail the app it is
//! diagnosing is worse than no channel. Every error here is dropped deliberately.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Rotate at this size, keeping one previous generation.
const MAX_BYTES: u64 = 2 * 1024 * 1024;

static SINK: Mutex<Option<File>> = Mutex::new(None);

/// `~/Library/Logs/Metalterm`, created if it is not there yet.
fn directory() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let dir = PathBuf::from(home).join("Library/Logs/Metalterm");
    fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Opens the log and installs the panic hook. Safe to call more than once.
///
/// The hook *chains* to the previous one rather than replacing it: the default hook prints
/// the location and, with `RUST_BACKTRACE` set, the trace, and losing that to gain a file
/// would be a poor trade for anyone running from a terminal.
pub fn init() {
    let Some(dir) = directory() else {
        return;
    };
    let path = dir.join("metalterm.log");
    if fs::metadata(&path).is_ok_and(|meta| meta.len() > MAX_BYTES) {
        let _ = fs::rename(&path, dir.join("metalterm.log.1"));
    }
    if let Ok(file) = OpenOptions::new().create(true).append(true).open(&path)
        && let Ok(mut sink) = SINK.lock()
    {
        *sink = Some(file);
    }

    log(format_args!(
        "--- {} {} started, pid {} ---",
        env!("CARGO_PKG_NAME"),
        build_id(),
        std::process::id()
    ));

    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        previous(info);
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "Box<dyn Any>".to_owned());
        let where_ = info
            .location()
            .map_or_else(|| "unknown location".to_owned(), ToString::to_string);
        log(format_args!("PANIC at {where_}: {message}"));
        write_crash_report(&where_, &message);
    }));
}

/// Which build this is, so a report names a binary.
///
/// `cargo xtask bundle` writes the short commit hash into the bundle's `MTBuildCommit`,
/// which is where a real `.app` carries it; `MT_BUILD` overrides that for a `cargo run`,
/// which has no bundle at all. A build with neither says so rather than claiming a version
/// it cannot back up — matching a report to a binary by hand across four candidate
/// `target/` directories already cost a session once.
fn build_id() -> String {
    let stamp = std::env::var("MT_BUILD")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(bundle_commit)
        .unwrap_or_else(|| "unstamped build".to_owned());
    format!("{} ({stamp})", env!("CARGO_PKG_VERSION"))
}

/// `MTBuildCommit` from the running bundle's `Info.plist`, when there is a bundle.
fn bundle_commit() -> Option<String> {
    let bundle = objc2_foundation::NSBundle::mainBundle();
    let key = objc2_foundation::NSString::from_str("MTBuildCommit");
    // SAFETY: reading an Info.plist value; the key is a plain string and the result is
    // either an `NSString` or nil.
    let value = unsafe { bundle.objectForInfoDictionaryKey(&key) }?;
    let text = value.downcast::<objc2_foundation::NSString>().ok()?.to_string();
    (!text.is_empty()).then_some(text)
}

/// Appends one timestamped line to the log and to stderr.
///
/// Both, not either: a developer running from a terminal should not have to tail a file,
/// and a tester on a Finder launch has nothing but the file.
pub fn log(args: fmt::Arguments) {
    let line = format!("{} {args}", timestamp());
    eprintln!("{line}");
    if let Ok(mut sink) = SINK.lock()
        && let Some(file) = sink.as_mut()
    {
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
    }
}

/// Writes everything [`crate::view::guard`] has swallowed since the last call.
///
/// `guard` keeps the app alive through a failure, which is the right call and also the
/// reason a tester never notices one. This is what turns that silence into a line they can
/// send. Call it where a session ends or a window closes — anywhere the count could
/// otherwise be lost with the process.
pub fn flush_guard_failures() {
    let failures = crate::view::drain_guard_failures();
    if failures.is_empty() {
        return;
    }
    let total = crate::view::guard_failures();
    log(format_args!(
        "{} guard failure(s) recorded, {total} counted in total",
        failures.len()
    ));
    for failure in failures {
        log(format_args!(
            "  [{}] {}: {}",
            failure.kind, failure.what, failure.message
        ));
    }
}

/// One file per crash, named by the moment it happened, so a tester can attach it.
///
/// Separate from the rolling log because the log is where they *look* and this is what
/// they *send*: it carries the build, the location and the swallowed failures that led up
/// to the crash, which is exactly the correlation a bare stack trace cannot give.
fn write_crash_report(where_: &str, message: &str) {
    let Some(dir) = directory() else {
        return;
    };
    let stamp = timestamp().replace([' ', ':'], "-");
    let Ok(mut file) = File::create(dir.join(format!("crash-{stamp}.txt"))) else {
        return;
    };
    let _ = writeln!(file, "Metalterm {}", build_id());
    let _ = writeln!(file, "when:  {}", timestamp());
    let _ = writeln!(file, "where: {where_}");
    let _ = writeln!(file, "what:  {message}");
    let counted = crate::view::guard_failures();
    let _ = writeln!(file, "\nguard failures counted before this: {counted}");
    for failure in crate::view::drain_guard_failures() {
        let _ = writeln!(
            file,
            "  [{}] {}: {}",
            failure.kind, failure.what, failure.message
        );
    }
}

/// `YYYY-MM-DD HH:MM:SS` in UTC.
///
/// UTC and not local time: a report is read on a different machine than it was written on,
/// and a bare wall-clock time with no zone is worse than useless for ordering two of them.
fn timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (days, rest) = ((secs / 86_400) as i64, secs % 86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        rest / 3600,
        (rest % 3600) / 60,
        rest % 60
    )
}

/// Days since the epoch to a civil date (Howard Hinnant's `civil_from_days`).
///
/// Written out rather than pulled in: one date, once a line, is not worth a dependency in
/// a crate that currently has none for this.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The date arithmetic is the only part here with a right answer to check.
    #[test]
    fn civil_dates_round_trip_known_days() {
        assert_eq!(civil_from_days(0), (1970, 1, 1), "the epoch itself");
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        // A leap day, which is where a naive 365-day split goes wrong.
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        assert_eq!(civil_from_days(20_648), (2026, 7, 14));
    }

    /// A timestamp that cannot be sorted as text is useless for ordering two reports.
    #[test]
    fn timestamps_are_fixed_width_and_sortable() {
        let stamp = timestamp();
        assert_eq!(stamp.len(), 19, "{stamp}");
        assert!(stamp.is_char_boundary(10) && stamp.as_bytes()[10] == b' ', "{stamp}");
    }

    /// The crash file name is derived from the timestamp, so it must survive being used
    /// as one — a colon is legal on APFS but reads as a path separator in the Finder.
    #[test]
    fn a_crash_report_name_has_no_colon_or_space() {
        let name = format!("crash-{}.txt", timestamp().replace([' ', ':'], "-"));
        assert!(!name.contains(':') && !name.contains(' '), "{name}");
    }

    /// The crash path, exercised by a real panic rather than trusted.
    ///
    /// The unit tests above cover the *name* of a report; this covers that one is written
    /// at all, with the build in it. Nothing else in this session proved that — the hook
    /// had only ever been installed, never fired.
    ///
    /// `HOME` is redirected first so the developer's own log is untouched, and it is
    /// restored afterwards. Serialised against the other tests here by running everything
    /// that touches `HOME` inside this one.
    #[test]
    fn a_panic_writes_a_crash_report_naming_the_build() {
        let temp = std::env::temp_dir().join(format!("mt-diag-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp);
        fs::create_dir_all(&temp).expect("a writable temp dir");
        let previous_home = std::env::var_os("HOME");
        // SAFETY: single-threaded test, and every other test in this module reads `HOME`
        // only through `directory()`, which this one owns for its duration.
        unsafe {
            std::env::set_var("HOME", &temp);
            std::env::set_var("MT_BUILD", "deadbee");
        }

        init();
        let caught = std::panic::catch_unwind(|| panic!("a deliberate panic for the report"));
        assert!(caught.is_err(), "the panic must actually have happened");

        let dir = temp.join("Library/Logs/Metalterm");
        let reports: Vec<_> = fs::read_dir(&dir)
            .expect("the log directory")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("crash-"))
            .collect();
        // *A* report carrying this panic, not *the only* report: the hook is process-wide
        // while it is installed, and the other tests in this binary run in parallel — a
        // `#[should_panic]` firing in that window writes its own report here. Asserting a
        // count made this test fail on `cargo test --workspace` and pass under
        // `--test-threads=1`, which is a flake, not a finding.
        assert!(!reports.is_empty(), "no crash report written in {dir:?}");
        let body = reports
            .iter()
            .map(|entry| fs::read_to_string(entry.path()).unwrap_or_default())
            .find(|body| body.contains("a deliberate panic for the report"))
            .unwrap_or_else(|| panic!("no report carries this panic; {} written", reports.len()));
        assert!(body.contains("deadbee"), "report does not name the build:\n{body}");
        assert!(body.contains("diag.rs"), "report does not carry the location:\n{body}");

        let log = fs::read_to_string(dir.join("metalterm.log")).expect("a readable log");
        assert!(log.contains("PANIC at"), "the rolling log missed the panic:\n{log}");

        // `init` installs a *process-global* panic hook, and leaving it installed made
        // every later `#[should_panic]` test in this binary write a crash report into the
        // developer's real `~/Library/Logs/Metalterm` — found exactly that way. `take_hook`
        // reinstates the default one.
        let _ = std::panic::take_hook();

        // SAFETY: as above.
        unsafe {
            match previous_home {
                Some(home) => std::env::set_var("HOME", home),
                None => std::env::remove_var("HOME"),
            }
            std::env::remove_var("MT_BUILD");
        }
        let _ = fs::remove_dir_all(&temp);
    }
}
