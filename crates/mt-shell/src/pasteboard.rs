//! What a pasteboard should put at a prompt.
//!
//! One reader serves both ways text arrives from outside the terminal — `⌘V` and a
//! drag-and-drop — because they are the same question asked twice. Ghostty reaches the
//! same conclusion and routes its paste, its services handler and its drop through one
//! function; this is that function.
//!
//! **The cost is one round trip to the pasteboard server, taken once, at the moment the
//! user acts.** Nothing here runs on the frame path, the input path, or while a drag is
//! merely hovering. `readObjectsForClasses:options:` is what buys that: it returns every
//! file on the pasteboard in a single call, where walking `pasteboardItems` and asking
//! each one for its types and value — the obvious implementation, and Ghostty's — costs
//! `2N+1` crossings for `N` files.

use objc2::ClassType;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardTypeString,
    NSPasteboardTypeTIFF, NSPasteboardURLReadingFileURLsOnlyKey,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSURL};

use crate::keys;

/// What was found, and how the caller must send it.
#[derive(Debug, PartialEq, Eq)]
pub enum PromptPaste {
    /// Filesystem paths, already escaped as shell words.
    ///
    /// Contains only printable text. The editor receives shell argument syntax;
    /// the user still decides when to submit the command.
    Words(String),
    /// Plain text, exactly as it sits on the pasteboard. The caller's ordinary paste
    /// handling applies, bracketing and line-ending normalisation included.
    Text(String),
    /// An image could not be saved, or a path cannot be quoted safely for this shell.
    ///
    /// Kept apart from "nothing to paste" so the caller can say so. Collapsing the two
    /// into `None` is what made a full or read-only temp directory look exactly like an
    /// empty clipboard: `⌘V` pressed, nothing happened, nothing said.
    Unwritable,
}

/// What became of whatever image the pasteboard was holding.
enum Materialised {
    /// No image data on the pasteboard at all.
    Absent,
    Written(std::path::PathBuf),
    Unwritable,
}

/// Whether the pasteboard advertises anything [`prompt_paste`] can consume.
///
/// This reads only the pasteboard's type metadata. In particular it does not pull a string across
/// the pasteboard server, decode an image, enumerate items, or materialise an image under
/// `$TMPDIR`. It is therefore cheap enough for the one validation pass made when a context menu
/// opens, while all payload work remains behind the user's Paste action.
#[must_use]
pub(crate) fn can_prompt_paste(pasteboard: &NSPasteboard) -> bool {
    // SAFETY: AppKit initializes these process-wide constants.
    let types = unsafe {
        NSArray::from_slice(&[
            NSPasteboardTypeFileURL,
            NSPasteboardTypeString,
            NSPasteboardTypePNG,
            NSPasteboardTypeTIFF,
        ])
    };
    pasteboard.availableTypeFromArray(&types).is_some()
}

/// Reads `pasteboard` in the order a terminal wants it.
///
/// 1. **Files.** Any file URL becomes its escaped filesystem path. This is what makes a
///    dropped or copied file land at the prompt as something you can run a command on.
/// 2. **Text**, verbatim.
/// 3. **An image**, and only when there is neither of the above: the data is written to a
///    file under `$TMPDIR` and its path is what goes in — a terminal has nowhere to put
///    pixels, and a path is the one form a command can take.
///
/// The order between 2 and 3 is deliberate and load-bearing. Copying formatted text out of
/// a word processor puts *both* a string and a rendered image on the pasteboard; ranking
/// the image first would turn an ordinary `⌘V` into a file written to disk.
pub fn prompt_paste(
    pasteboard: &NSPasteboard,
    shell: impl FnOnce() -> keys::ShellQuoting,
) -> Option<PromptPaste> {
    // Text-only paste never queries the process. Several files share one lookup.
    let shell = std::cell::LazyCell::new(shell);
    let mut append = |out: &mut String, path: &str| shell.push_word(out, path);
    match file_text(pasteboard, &mut append) {
        Ok(Some(words)) => return Some(PromptPaste::Words(words)),
        Err(()) => return Some(PromptPaste::Unwritable),
        Ok(None) => {}
    }
    // SAFETY: AppKit initializes this process-wide constant.
    let text = pasteboard.stringForType(unsafe { NSPasteboardTypeString });
    match text.map(|t| t.to_string()) {
        // The one case where a string does not win. A browser's "Copy Image" puts the
        // picture *and* its source address on the pasteboard, so ranking the string first
        // without qualification would make the ordinary way of copying an image insert a
        // link — which is what the *other* menu item, "Copy Image Address", is for. That
        // item leaves no picture behind, so honouring the difference is enough to make
        // both mean what they say.
        Some(address) if is_bare_url(&address) => {
            Some(match image_paste(pasteboard, &mut append) {
                Some(PromptPaste::Words(word)) => PromptPaste::Words(word),
                // The picture could not be written, but the address it came with still says
                // something — better than a beep and nothing.
                _ => PromptPaste::Text(address),
            })
        }
        Some(text) => Some(PromptPaste::Text(text)),
        None => image_paste(pasteboard, &mut append),
    }
}

/// One whitespace-free token carrying a scheme.
///
/// This is the shape a browser writes beside a copied image, and nothing like the prose a
/// word processor writes beside a rendered one — which is what keeps formatted text from
/// being mistaken for an image and written to disk.
fn is_bare_url(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty()
        && !text.contains(char::is_whitespace)
        && text.split_once("://").is_some_and(|(scheme, rest)| {
            !rest.is_empty()
                && !scheme.is_empty()
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        })
}

/// Every file on the pasteboard, in one crossing.
///
/// `append` encodes a path for the receiving shell or inserts it verbatim in a
/// panel. A refusal discards the entire list, including any preceding paths.
fn file_text(
    pasteboard: &NSPasteboard,
    mut append: impl FnMut(&mut String, &str) -> bool,
) -> Result<Option<String>, ()> {
    let classes = NSArray::from_slice(&[NSURL::class()]);
    let yes = NSNumber::new_bool(true);
    // Without this option `NSURL` also accepts a web address, and `path` on one yields the
    // URL's path component — so a link dragged out of a browser would arrive at the prompt
    // as a filesystem path that has never existed. With it, `NSURL` declines the item and
    // it falls through to the text branch, which is where a link belongs.
    let files_only = NSDictionary::from_slices(
        // SAFETY: AppKit initializes this process-wide constant.
        &[unsafe { NSPasteboardURLReadingFileURLsOnlyKey }],
        &[&yes as &AnyObject],
    );
    // SAFETY: the class array holds classes and the options are the documented keys.
    let Some(objects) =
        (unsafe { pasteboard.readObjectsForClasses_options(&classes, Some(&files_only)) })
    else {
        return Ok(None);
    };

    let mut words = String::new();
    for object in objects.iter() {
        let Some(url) = object.downcast_ref::<NSURL>() else {
            continue;
        };
        let Some(path) = url.path() else { continue };
        if !append(&mut words, &path.to_string()) {
            return Err(());
        }
    }
    Ok((!words.is_empty()).then_some(words))
}

/// Writes image bytes to `$TMPDIR` and returns the real path.
///
/// PNG is tried before TIFF because a screenshot carries both, and taking the PNG means
/// the bytes reach disk exactly as they arrived — no decode and no re-encode, so no
/// `NSBitmapImageRep` in the path at all.
///
/// Returns the path rather than the finished shell word so that what it produces can be
/// handed to the filesystem — by a caller or by a test — without having to guess its way
/// back through the escaping.
fn image_file(pasteboard: &NSPasteboard) -> Materialised {
    image_file_in(pasteboard, &std::env::temp_dir())
}

/// The body of [`image_file`], with the directory named rather than read from the
/// environment — so a test can point one call at a directory that denies writes without
/// setting `$TMPDIR` for every other test running beside it.
fn image_file_in(pasteboard: &NSPasteboard, dir: &std::path::Path) -> Materialised {
    let Some((data, extension)) = [
        // SAFETY: AppKit initializes these process-wide constants.
        (unsafe { NSPasteboardTypePNG }, "png"),
        (unsafe { NSPasteboardTypeTIFF }, "tiff"),
    ]
    .into_iter()
    .find_map(|(kind, extension)| pasteboard.dataForType(kind).map(|d| (d, extension))) else {
        return Materialised::Absent;
    };

    let path = image_path(dir, extension);
    // SAFETY: nothing mutates the data between here and the write — this is the only
    // reference to it, and the write does not call back into AppKit. Taking the slice
    // rather than `to_vec` is what keeps a screenshot from being copied a second time.
    let bytes = unsafe { data.as_bytes_unchecked() };
    if write_new(&path, bytes) {
        Materialised::Written(path)
    } else {
        Materialised::Unwritable
    }
}

/// The shell word naming `path`, or `None` when the path cannot be spelled for a shell.
///
/// A lossy conversion is the wrong answer here: it substitutes replacement characters and
/// hands back the name of a file that does not exist, which is worse than saying nothing —
/// the caller can beep, but it cannot un-paste a broken path.
fn word_for(
    path: &std::path::Path,
    append: &mut impl FnMut(&mut String, &str) -> bool,
) -> Option<String> {
    let text = path.to_str()?;
    let mut word = String::new();
    append(&mut word, text).then_some(word)
}

/// The materialised image as something [`prompt_paste`] can return.
fn image_paste(
    pasteboard: &NSPasteboard,
    append: &mut impl FnMut(&mut String, &str) -> bool,
) -> Option<PromptPaste> {
    match image_file(pasteboard) {
        Materialised::Absent => None,
        Materialised::Unwritable => Some(PromptPaste::Unwritable),
        Materialised::Written(path) => match word_for(&path, append) {
            Some(word) => Some(PromptPaste::Words(word)),
            // Nothing will ever point at this file, so take it back rather than leave it
            // in the temp directory forever.
            None => {
                let _ = std::fs::remove_file(&path);
                Some(PromptPaste::Unwritable)
            }
        },
    }
}

/// What a pasteboard should put into an open panel's text field.
///
/// The same files and the same text as [`prompt_paste`], with one difference that matters:
/// the paths are **not** shell-escaped. A fuzzy-find field has no shell in it, and
/// backslashes in front of the spaces would stop the query matching the very name it was
/// taken from.
///
/// Image data is skipped rather than materialised. A panel has nothing to do with a file
/// that did not exist until the drop, and writing one to answer a search box would be a
/// side effect nobody asked for.
pub fn panel_paste(pasteboard: &NSPasteboard) -> Option<String> {
    if let Ok(Some(paths)) = file_text(pasteboard, |out, path| {
        keys::push_word(out, path, false);
        true
    }) {
        return Some(paths);
    }
    // SAFETY: AppKit initializes this process-wide constant.
    pasteboard
        .stringForType(unsafe { NSPasteboardTypeString })
        .map(|text| text.to_string())
}

/// A fresh path under `$TMPDIR` for one materialised image.
///
/// The clock alone cannot name these. `SystemTime` moves in microseconds on macOS, so two
/// images written in the same tick were given the same name — and because `fs::write`
/// overwrites, that made two different pastes quietly refer to one file. The counter is
/// what makes the name unique; the stamp is what keeps it readable, and the pid is what
/// separates two terminals racing in a shared `/tmp`.
fn image_path(dir: &std::path::Path, extension: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let serial = NEXT.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    dir.join(format!(
        "metalterm-paste-{stamp}-{pid}-{serial}.{extension}"
    ))
}

/// Writes `bytes` to a path that must not exist yet.
///
/// `create_new` is the point. `fs::write` truncates straight through an existing symlink,
/// and `temp_dir()` falls back to the world-writable `/tmp` when `TMPDIR` is unset — so
/// between them a planted link could have a paste overwrite a file the user owns.
fn write_new(path: &std::path::Path, bytes: &[u8]) -> bool {
    use std::io::Write as _;

    let Ok(mut file) = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    else {
        return false;
    };
    if file.write_all(bytes).is_ok() {
        return true;
    }
    // `create_new` has already made the file, and a short write leaves it holding a
    // fragment of an image. Nothing will ever point at it — the name carries a serial, so
    // the next attempt picks a different one — and it would sit in the temp directory for
    // as long as the system keeps one.
    drop(file);
    let _ = std::fs::remove_file(path);
    false
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::ops::Deref;
    use std::sync::atomic::{AtomicU64, Ordering};

    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{NSPasteboard, NSPasteboardWriting};
    use objc2_foundation::{NSArray, NSString};

    static NEXT_PASTEBOARD: AtomicU64 = AtomicU64::new(0);

    /// An isolated named pasteboard owned by one test fixture.
    ///
    /// `pasteboardWithUniqueName` can return the same name and object to concurrent Rust
    /// test workers. An explicit process-local serial avoids that AppKit allocator race
    /// without serializing otherwise independent tests or touching the general pasteboard.
    pub(crate) struct ScratchPasteboard {
        pasteboard: Retained<NSPasteboard>,
    }

    impl Deref for ScratchPasteboard {
        type Target = NSPasteboard;

        fn deref(&self) -> &Self::Target {
            &self.pasteboard
        }
    }

    impl ScratchPasteboard {
        pub(crate) fn object_address(&self) -> usize {
            Retained::as_ptr(&self.pasteboard) as usize
        }
    }

    impl Drop for ScratchPasteboard {
        fn drop(&mut self) {
            self.pasteboard.clearContents();
            // SAFETY: this fixture always creates a private named pasteboard, and no
            // reference escapes its lifetime. Releasing it removes the server-side name.
            unsafe {
                let _: () = objc2::msg_send![&*self.pasteboard, releaseGlobally];
            }
        }
    }

    pub(crate) fn scratch_pasteboard() -> ScratchPasteboard {
        let serial = NEXT_PASTEBOARD.fetch_add(1, Ordering::Relaxed);
        let name = NSString::from_str(&format!(
            "com.metalterm.tests.pasteboard.{}.{}",
            std::process::id(),
            serial
        ));
        let pasteboard = NSPasteboard::pasteboardWithName(&name);
        pasteboard.clearContents();
        ScratchPasteboard { pasteboard }
    }

    pub(crate) fn write_objects(
        pasteboard: &NSPasteboard,
        objects: &NSArray<ProtocolObject<dyn NSPasteboardWriting>>,
    ) {
        assert!(
            pasteboard.writeObjects(objects),
            "AppKit refused to write named pasteboard {}",
            pasteboard.name().to_string()
        );
    }
}

#[cfg(test)]
mod tests {
    fn prompt_paste(pb: &objc2_app_kit::NSPasteboard) -> Option<super::PromptPaste> {
        super::prompt_paste(pb, || crate::keys::ShellQuoting::BashZsh)
    }

    use super::*;
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{
        NSPasteboardItem, NSPasteboardType, NSPasteboardTypeFileURL, NSPasteboardWriting,
    };
    use objc2_foundation::{NSData, NSString};

    /// A directory of its own, emptied on the way in rather than on the way out.
    ///
    /// Cleanup at the end of a test is skipped by a panic — and for these tests the
    /// leftovers are exactly what makes the *next* run fail: `write_new` refuses a path
    /// that exists, and `symlink` refuses to plant one twice. Removing first is what keeps
    /// one red from turning the suite permanently red on that machine.
    fn scratch_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("mt-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// Undoes [`keys::push_word`]'s backslash form, so a test can reach the file a
    /// shell word names. Enough for a path under `$TMPDIR`, which never needs the `$'…'`
    /// branch — and the reason the tests do not simply treat a word as a path: on a
    /// `$TMPDIR` containing a space they are not the same string.
    fn unescape(word: &str) -> String {
        let mut out = String::with_capacity(word.len());
        let mut chars = word.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => out.extend(chars.next()),
                _ => out.push(ch),
            }
        }
        out
    }

    /// A pasteboard of its own, so no test touches the user's clipboard and two can run at
    /// once.
    fn scratch() -> super::test_support::ScratchPasteboard {
        super::test_support::scratch_pasteboard()
    }

    fn item(
        kind: &NSPasteboardType,
        value: &str,
    ) -> Retained<ProtocolObject<dyn NSPasteboardWriting>> {
        let it = NSPasteboardItem::new();
        it.setString_forType(&NSString::from_str(value), kind);
        ProtocolObject::from_retained(it)
    }

    fn data_item(
        kind: &NSPasteboardType,
        bytes: &[u8],
    ) -> Retained<ProtocolObject<dyn NSPasteboardWriting>> {
        let it = NSPasteboardItem::new();
        it.setData_forType(&NSData::with_bytes(bytes), kind);
        ProtocolObject::from_retained(it)
    }

    fn write(
        pasteboard: &NSPasteboard,
        items: &[Retained<ProtocolObject<dyn NSPasteboardWriting>>],
    ) {
        super::test_support::write_objects(pasteboard, &NSArray::from_retained_slice(items));
    }

    /// Keep every board alive until all workers have written and read. This reproduces the
    /// workload where AppKit's unique-name allocator returned one name and object to two
    /// workers, and verifies the explicit test-fixture names remain isolated instead.
    #[test]
    fn unique_named_pasteboards_are_isolated_across_parallel_workers() {
        const WORKERS: usize = 16;
        const ROUNDS: usize = 16;

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(WORKERS));
        let identities = std::sync::Arc::new(std::sync::Mutex::new(
            (0..ROUNDS)
                .map(|_| Vec::<(usize, String, usize)>::with_capacity(WORKERS))
                .collect::<Vec<_>>(),
        ));
        let workers = (0..WORKERS)
            .map(|worker| {
                let barrier = std::sync::Arc::clone(&barrier);
                let identities = std::sync::Arc::clone(&identities);
                std::thread::spawn(move || {
                    let mut observations = Vec::with_capacity(ROUNDS);
                    for round in 0..ROUNDS {
                        let setup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            let pasteboard = scratch();
                            let name = pasteboard.name().to_string();
                            let expected = format!("pasteboard-worker-{worker}-round-{round}");
                            let objects =
                                NSArray::from_retained_slice(&[item(string_type(), &expected)]);
                            let wrote = pasteboard.writeObjects(&objects);
                            let address = pasteboard.object_address();
                            (pasteboard, name, address, expected, wrote)
                        }));
                        if let Ok((_, name, address, ..)) = &setup {
                            identities.lock().unwrap()[round].push((
                                worker,
                                name.clone(),
                                *address,
                            ));
                        }

                        // Do not assert before every worker arrives: a write failure is
                        // evidence this test must report, not a reason to strand peers in
                        // the barrier forever.
                        barrier.wait();
                        let duplicate = {
                            let identities = identities.lock().unwrap();
                            let mut names = std::collections::HashSet::with_capacity(WORKERS);
                            let mut addresses = std::collections::HashSet::with_capacity(WORKERS);
                            identities[round].iter().any(|(_, name, address)| {
                                !names.insert(name) || !addresses.insert(address)
                            })
                        };
                        if duplicate && worker == 0 {
                            eprintln!(
                                "round {round} returned duplicate named pasteboards: {:?}",
                                identities.lock().unwrap()[round]
                            );
                        }
                        let actual = (!duplicate).then(|| {
                            setup.as_ref().ok().map(|(pasteboard, ..)| {
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    pasteboard
                                        .stringForType(string_type())
                                        .map(|value| value.to_string())
                                }))
                            })
                        });
                        barrier.wait();
                        observations.push(match (setup, actual) {
                            (Ok((_, name, address, expected, wrote)), Some(Some(Ok(actual)))) => {
                                Ok((round, name, address, expected, wrote, Some(actual)))
                            }
                            (Err(_), _) => Err(format!(
                                "worker {worker} round {round} panicked while creating or writing"
                            )),
                            (Ok(_), Some(Some(Err(_)))) => Err(format!(
                                "worker {worker} round {round} panicked while reading"
                            )),
                            (Ok((_, name, address, expected, wrote)), None) => {
                                Ok((round, name, address, expected, wrote, None))
                            }
                            (Ok(_), Some(None)) => {
                                unreachable!("successful setup has a read result")
                            }
                        });
                    }
                    observations
                })
            })
            .collect::<Vec<_>>();

        let mut names = std::collections::HashSet::with_capacity(WORKERS * ROUNDS);
        let mut addresses_by_round = (0..ROUNDS)
            .map(|_| std::collections::HashSet::with_capacity(WORKERS))
            .collect::<Vec<_>>();
        for (worker, handle) in workers.into_iter().enumerate() {
            for observation in handle.join().expect("pasteboard worker panicked") {
                let (round, name, address, expected, wrote, actual) =
                    observation.unwrap_or_else(|failure| panic!("{failure}"));
                assert!(
                    wrote,
                    "worker {worker} round {round} failed to write {name}"
                );
                assert_eq!(
                    actual,
                    Some(Some(expected)),
                    "worker {worker} round {round} read another board through {name}"
                );
                assert!(
                    names.insert(name.clone()),
                    "worker {worker} round {round} reused named pasteboard {name}"
                );
                assert!(
                    addresses_by_round[round].insert(address),
                    "worker {worker} round {round} reused named pasteboard object {address:#x}"
                );
            }
        }
    }

    fn file_url_type() -> &'static NSPasteboardType {
        unsafe { NSPasteboardTypeFileURL }
    }

    fn string_type() -> &'static NSPasteboardType {
        unsafe { NSPasteboardTypeString }
    }

    fn png_type() -> &'static NSPasteboardType {
        unsafe { NSPasteboardTypePNG }
    }

    fn tiff_type() -> &'static NSPasteboardType {
        unsafe { NSPasteboardTypeTIFF }
    }

    #[test]
    fn context_validation_reads_supported_types_without_a_payload() {
        let pb = scratch();
        assert!(!can_prompt_paste(&pb), "an empty pasteboard enabled Paste");

        for (kind, bytes) in [
            (string_type(), b"text".as_slice()),
            (file_url_type(), b"file:///tmp/item".as_slice()),
            (png_type(), b"png".as_slice()),
            (tiff_type(), b"tiff".as_slice()),
        ] {
            pb.clearContents();
            write(&pb, &[data_item(kind, bytes)]);
            assert!(
                can_prompt_paste(&pb),
                "a supported pasteboard type did not enable Paste: {kind:?}"
            );
        }
    }

    #[test]
    fn a_file_url_arrives_as_its_filesystem_path() {
        let pb = scratch();
        write(
            &pb,
            &[item(file_url_type(), "file:///Users/test/document.txt")],
        );
        assert_eq!(
            prompt_paste(&pb),
            Some(PromptPaste::Words("/Users/test/document.txt".into()))
        );
    }

    #[test]
    fn nushell_files_use_one_lazy_shell_query_and_text_uses_none() {
        let pb = scratch();
        write(&pb, &[item(string_type(), "unchanged text")]);
        assert_eq!(
            super::prompt_paste(&pb, || panic!("text queried shell")),
            Some(PromptPaste::Text("unchanged text".into()))
        );
        pb.clearContents();
        write(
            &pb,
            &[
                item(file_url_type(), "file:///tmp/a%20b.txt"),
                item(file_url_type(), "file:///tmp/a%0A(print%20BAD).txt"),
            ],
        );
        let queries = std::cell::Cell::new(0);
        let result = super::prompt_paste(&pb, || {
            queries.set(queries.get() + 1);
            keys::ShellQuoting::Nushell
        });
        assert_eq!(queries.get(), 1);
        assert_eq!(
            result,
            Some(PromptPaste::Words(
                "\"/tmp/a b.txt\" \"/tmp/a\\u{a}(print BAD).txt\"".into()
            ))
        );
        assert_eq!(
            panel_paste(&pb),
            Some("/tmp/a b.txt /tmp/a\n(print BAD).txt".into())
        );
    }

    #[test]
    fn an_unknown_shell_refuses_the_entire_file_list_if_one_path_is_unsafe() {
        let pb = scratch();
        write(
            &pb,
            &[
                item(file_url_type(), "file:///tmp/first.txt"),
                item(file_url_type(), "file:///tmp/it%27s.txt"),
            ],
        );
        assert_eq!(
            super::prompt_paste(&pb, || keys::ShellQuoting::Portable),
            Some(PromptPaste::Unwritable)
        );
    }

    #[test]
    fn images_use_the_same_shell_encoder_and_failed_encoding_removes_the_file() {
        let pb = scratch();
        let pixels = b"\x89PNG\r\n\x1a\npixels";
        write(&pb, &[data_item(png_type(), pixels)]);
        let mut saved = None;
        let pasted = image_paste(&pb, &mut |out, path| {
            saved = Some(std::path::PathBuf::from(path));
            keys::ShellQuoting::Nushell.push_word(out, path)
        });
        let path = saved.unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(bytes, pixels);
        let mut expected = String::new();
        keys::ShellQuoting::Nushell.push_word(&mut expected, path.to_str().unwrap());
        assert_eq!(pasted, Some(PromptPaste::Words(expected)));

        let mut refused = None;
        let pasted = image_paste(&pb, &mut |_, path| {
            refused = Some(std::path::PathBuf::from(path));
            false
        });
        assert_eq!(pasted, Some(PromptPaste::Unwritable));
        assert!(
            !refused.unwrap().exists(),
            "failed paste must not orphan the image"
        );
    }

    /// The URL form percent-encodes a space; the shell wants it decoded and then escaped.
    #[test]
    fn a_file_url_is_percent_decoded_then_escaped() {
        let pb = scratch();
        write(
            &pb,
            &[item(
                file_url_type(),
                "file:///Users/test/my%20file%20(1).txt",
            )],
        );
        assert_eq!(
            prompt_paste(&pb),
            Some(PromptPaste::Words(
                r"/Users/test/my\ file\ \(1\).txt".into()
            ))
        );
    }

    #[test]
    fn several_files_arrive_as_several_words() {
        let pb = scratch();
        write(
            &pb,
            &[
                item(file_url_type(), "file:///Users/test/a.txt"),
                item(file_url_type(), "file:///Users/test/b.txt"),
            ],
        );
        assert_eq!(
            prompt_paste(&pb),
            Some(PromptPaste::Words(
                "/Users/test/a.txt /Users/test/b.txt".into()
            ))
        );
    }

    #[test]
    fn plain_text_is_text_and_not_a_path() {
        let pb = scratch();
        write(&pb, &[item(string_type(), "hello world")]);
        assert_eq!(
            prompt_paste(&pb),
            Some(PromptPaste::Text("hello world".into()))
        );
    }

    /// The bug a single `readObjectsForClasses:` call walks straight into without the
    /// file-URLs-only option: `NSURL` accepts a web address, and `path` on it yields the
    /// URL's *path component*, so dragging a link out of a browser would insert a
    /// filesystem path that does not exist.
    #[test]
    fn a_web_address_stays_text_rather_than_becoming_a_path() {
        let pb = scratch();
        write(&pb, &[item(string_type(), "https://example.com/page")]);
        assert_eq!(
            prompt_paste(&pb),
            Some(PromptPaste::Text("https://example.com/page".into()))
        );
    }

    /// Finder puts both on the pasteboard when a file is copied. The path is the useful
    /// half.
    #[test]
    fn a_file_outranks_a_string_on_the_same_pasteboard() {
        let pb = scratch();
        write(
            &pb,
            &[
                item(file_url_type(), "file:///Users/test/a.txt"),
                item(string_type(), "a.txt"),
            ],
        );
        assert_eq!(
            prompt_paste(&pb),
            Some(PromptPaste::Words("/Users/test/a.txt".into()))
        );
    }

    /// Copying formatted text carries a rendered image alongside the words. Ranking the
    /// image first would write a file to disk on an ordinary `⌘V`.
    #[test]
    fn a_string_outranks_image_data() {
        let pb = scratch();
        write(
            &pb,
            &[
                data_item(png_type(), b"\x89PNG\r\n\x1a\n"),
                item(string_type(), "some text"),
            ],
        );
        assert_eq!(
            prompt_paste(&pb),
            Some(PromptPaste::Text("some text".into()))
        );
    }

    /// "Copy Image" in a browser puts the picture *and* its source address on the
    /// pasteboard. Ranking the string first without qualification would make the common
    /// way of copying an image insert a link instead — the very thing the *other* menu
    /// item, "Copy Image Address", exists to do.
    #[test]
    fn an_image_copied_from_a_browser_becomes_a_file_and_not_its_address() {
        let pb = scratch();
        write(
            &pb,
            &[
                data_item(png_type(), b"\x89PNG\r\n\x1a\npixels"),
                item(string_type(), "https://example.com/cat.png"),
            ],
        );
        let Some(PromptPaste::Words(word)) = prompt_paste(&pb) else {
            panic!("a copied image produced no path");
        };
        assert!(word.ends_with(".png"), "{word:?} is not a .png");
        let _ = std::fs::remove_file(unescape(&word));
    }

    /// "Copy Image Address" puts the address and no picture. It stays an address.
    #[test]
    fn an_address_with_no_image_beside_it_stays_text() {
        let pb = scratch();
        write(&pb, &[item(string_type(), "https://example.com/cat.png")]);
        assert_eq!(
            prompt_paste(&pb),
            Some(PromptPaste::Text("https://example.com/cat.png".into()))
        );
    }

    /// A screenshot is image bytes and nothing else. It becomes a real file, because a
    /// path is the only thing a command can be given.
    #[test]
    fn an_image_on_its_own_is_written_to_a_file_and_named_by_its_path() {
        let pb = scratch();
        let png = b"\x89PNG\r\n\x1a\nnot really a png, but bytes are bytes";
        write(&pb, &[data_item(png_type(), png)]);

        // Through `image_file`, which answers with the real path. Asserting against
        // `prompt_paste`'s word instead would be asserting against an *escaped* path, and
        // on any `$TMPDIR` holding a space the two are different strings — the test would
        // fail over a `\` while the code was doing exactly the right thing.
        let Materialised::Written(path) = image_file(&pb) else {
            panic!("image data produced no file");
        };
        assert_eq!(
            std::fs::read(&path).expect("the named file exists"),
            png,
            "the file holds the bytes that were on the pasteboard"
        );
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("png"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn an_empty_pasteboard_yields_nothing() {
        let pb = scratch();
        assert_eq!(prompt_paste(&pb), None);
    }

    /// A panel's field is not a shell. The escaping that makes a path survive the prompt is
    /// exactly what would stop the query matching the name it came from.
    #[test]
    fn a_panel_is_given_the_path_unescaped() {
        let pb = scratch();
        write(
            &pb,
            &[item(
                file_url_type(),
                "file:///Users/test/my%20file%20(1).txt",
            )],
        );
        assert_eq!(
            panel_paste(&pb),
            Some("/Users/test/my file (1).txt".to_string())
        );
    }

    #[test]
    fn a_panel_is_given_several_paths_separated_by_one_space() {
        let pb = scratch();
        write(
            &pb,
            &[
                item(file_url_type(), "file:///Users/test/a.txt"),
                item(file_url_type(), "file:///Users/test/b.txt"),
            ],
        );
        assert_eq!(
            panel_paste(&pb),
            Some("/Users/test/a.txt /Users/test/b.txt".to_string())
        );
    }

    #[test]
    fn a_panel_is_given_plain_text_unchanged() {
        let pb = scratch();
        write(&pb, &[item(string_type(), "hello world")]);
        assert_eq!(panel_paste(&pb), Some("hello world".to_string()));
    }

    /// Answering a search box by writing a file to disk would be a side effect nobody
    /// asked for.
    #[test]
    fn a_panel_is_given_nothing_for_image_data() {
        let pb = scratch();
        write(&pb, &[data_item(png_type(), b"\x89PNG\r\n\x1a\npixels")]);
        assert_eq!(panel_paste(&pb), None);
    }

    #[test]
    fn an_image_is_written_to_a_path_that_did_not_exist() {
        let dir = scratch_dir("write-new");
        let path = dir.join("fresh.png");

        assert!(write_new(&path, b"pixels"), "a fresh path is written");
        assert_eq!(std::fs::read(&path).expect("written"), b"pixels");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_path_that_is_valid_utf8_becomes_an_escaped_word() {
        let word = word_for(
            std::path::Path::new("/tmp/my file.png"),
            &mut |out, path| keys::ShellQuoting::BashZsh.push_word(out, path),
        )
        .expect("a word");
        assert_eq!(word, "/tmp/my\\ file.png");
    }

    /// A lossy conversion would hand the prompt the name of a file that does not exist.
    /// Saying nothing lets the caller beep instead.
    #[test]
    fn a_path_that_is_not_utf8_produces_no_word_at_all() {
        use std::os::unix::ffi::OsStrExt as _;

        let raw = std::ffi::OsStr::from_bytes(b"/tmp/\xff\xfe.png");
        assert_eq!(
            word_for(std::path::Path::new(raw), &mut |out, path| {
                keys::ShellQuoting::BashZsh.push_word(out, path)
            }),
            None
        );
    }

    /// The property the filesystem tests rest on: a panic skips their cleanup, so the one
    /// that matters has to happen on the way in.
    #[test]
    fn a_scratch_directory_starts_empty_even_after_a_run_that_left_one_behind() {
        let dir = scratch_dir("self-healing");
        std::fs::write(dir.join("leftover.txt"), b"from a run that panicked").expect("leftover");

        let again = scratch_dir("self-healing");

        assert_eq!(again, dir, "the same test names the same directory");
        assert!(
            !again.join("leftover.txt").exists(),
            "a leftover survived into the next run"
        );
        let _ = std::fs::remove_dir_all(&again);
    }

    /// A screenshot pasted into a terminal whose temp directory will not take it must not
    /// look like an empty clipboard. `Unwritable` is what lets the caller say something.
    ///
    /// The directory is a parameter rather than `$TMPDIR` on purpose: setting that env var
    /// would change it for every other test running beside this one.
    #[test]
    fn an_image_that_cannot_be_written_is_reported_rather_than_swallowed() {
        use std::os::unix::fs::PermissionsExt as _;

        let pb = scratch();
        write(&pb, &[data_item(png_type(), b"\x89PNG\r\n\x1a\npixels")]);
        let dir = scratch_dir("readonly");
        let mut perms = std::fs::metadata(&dir).expect("metadata").permissions();
        perms.set_mode(0o500);
        std::fs::set_permissions(&dir, perms).expect("chmod");

        let materialised = image_file_in(&pb, &dir);

        let mut perms = std::fs::metadata(&dir).expect("metadata").permissions();
        perms.set_mode(0o700);
        let _ = std::fs::set_permissions(&dir, perms);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(
            matches!(materialised, Materialised::Unwritable),
            "a directory that denies writes must not read as an absent image"
        );
    }

    /// The clock is not fine-grained enough to name files by itself. `SystemTime` on macOS
    /// moves in microseconds, so two images materialised in the same tick were handed the
    /// same path — and `fs::write` overwrote rather than complained, which is how two
    /// different pastes came to name one file.
    #[test]
    fn two_images_materialised_together_do_not_share_a_path() {
        let mut seen = std::collections::HashSet::new();
        let dir = std::env::temp_dir();
        for _ in 0..100 {
            assert!(
                seen.insert(image_path(&dir, "png")),
                "a path repeated within one clock tick"
            );
        }
    }

    /// `fs::write` truncates straight through a symlink. With `temp_dir()` falling back to
    /// a world-writable `/tmp` when `TMPDIR` is unset, that is enough for a planted link to
    /// turn a screenshot paste into "overwrite this file of mine".
    #[test]
    fn a_planted_symlink_is_refused_rather_than_followed() {
        let dir = scratch_dir("symlink");
        let victim = dir.join("precious.txt");
        std::fs::write(&victim, b"do not clobber").expect("victim");
        let planted = dir.join("planted.png");
        std::os::unix::fs::symlink(&victim, &planted).expect("symlink");

        assert!(!write_new(&planted, b"pixels"), "the link is refused");
        assert_eq!(
            std::fs::read(&victim).expect("victim survives"),
            b"do not clobber",
            "the file the link pointed at is untouched"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
