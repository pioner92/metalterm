//! Finder Services advertised by the application bundle.
//!
//! A Service request crosses processes through an `NSPasteboard`. Finder normally sends
//! file URLs (and older macOS releases also advertise `NSFilenamesPboardType`), while
//! callers such as `NSPerformService` are allowed to send a plain filesystem path. Keep
//! all three spellings at this boundary; the terminal-opening code receives only exact,
//! absolute directories.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::{CStr, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{ClassType, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSPasteboard, NSPasteboardTypeString, NSPasteboardURLReadingFileURLsOnlyKey,
};
use objc2_foundation::{MainThreadMarker, NSArray, NSDictionary, NSNumber, NSString, NSURL};

use crate::view::guard_with;

const NO_DIRECTORY: &str = "Metalterm could not read a file or folder from the Service request.";
const OPEN_FAILED: &str = "Metalterm could not open a terminal for the requested folder.";

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the provider owns no ivars.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTServiceProvider"]
    struct ServiceProvider;

    unsafe impl NSObjectProtocol for ServiceProvider {}

    impl ServiceProvider {
        /// Implements the selector formed from `NSMessage = openTab` in Info.plist.
        #[unsafe(method(openTab:userData:error:))]
        fn open_tab(
            &self,
            pasteboard: &NSPasteboard,
            _user_data: Option<&NSString>,
            error: Option<&mut *mut NSString>,
        ) {
            perform_service(
                pasteboard,
                error,
                "openTab:userData:error:",
                crate::app::open_service_tabs,
            );
        }

        /// Implements the selector formed from `NSMessage = openWindow` in Info.plist.
        #[unsafe(method(openWindow:userData:error:))]
        fn open_window(
            &self,
            pasteboard: &NSPasteboard,
            _user_data: Option<&NSString>,
            error: Option<&mut *mut NSString>,
        ) {
            perform_service(
                pasteboard,
                error,
                "openWindow:userData:error:",
                crate::app::open_service_windows,
            );
        }
    }
);

type ServiceAction = fn(MainThreadMarker, &[PathBuf]) -> bool;

/// Decodes and reports failures for both Service selectors through one boundary.
fn perform_service(
    pasteboard: &NSPasteboard,
    error: Option<&mut *mut NSString>,
    operation: &'static str,
    action: ServiceAction,
) {
    let result = guard_with(operation, Err(String::from(OPEN_FAILED)), || {
        let directories =
            directories_from_pasteboard(pasteboard).ok_or_else(|| String::from(NO_DIRECTORY))?;
        let Some(mtm) = MainThreadMarker::new() else {
            return Err(String::from(OPEN_FAILED));
        };
        action(mtm, &directories)
            .then_some(())
            .ok_or_else(|| String::from(OPEN_FAILED))
    });
    if let (Err(message), Some(slot)) = (result, error) {
        *slot = Retained::autorelease_ptr(NSString::from_str(&message));
    }
}

thread_local! {
    /// AppKit currently retains `servicesProvider`, but an explicit owner makes the
    /// Objective-C lifetime independent of that property annotation and mirrors the app
    /// delegate's ownership rule.
    static PROVIDER: RefCell<Option<Retained<ServiceProvider>>> = const { RefCell::new(None) };
}

/// Registers the one provider object that implements every Service the bundle advertises.
///
/// Called only after the GPU context exists: AppKit may deliver a request immediately from
/// `setServicesProvider:`, and a provider must be ready before it is registered.
pub(crate) fn install(mtm: MainThreadMarker, app: &NSApplication) {
    let provider = PROVIDER.with_borrow_mut(|slot| {
        slot.get_or_insert_with(|| unsafe { msg_send![ServiceProvider::alloc(mtm), init] })
            .clone()
    });
    // SAFETY: `provider` is an NSObject on the main thread and stays retained in PROVIDER.
    unsafe { app.setServicesProvider(Some(&provider)) };
}

/// Directories represented by the request, in pasteboard order with duplicates removed.
fn directories_from_pasteboard(pasteboard: &NSPasteboard) -> Option<Vec<PathBuf>> {
    let classes = NSArray::from_slice(&[NSURL::class()]);
    let yes = NSNumber::new_bool(true);
    let files_only = NSDictionary::from_slices(
        // SAFETY: AppKit initializes this process-wide constant.
        &[unsafe { NSPasteboardURLReadingFileURLsOnlyKey }],
        &[&yes as &AnyObject],
    );
    // SAFETY: the class array contains NSURL and the options dictionary uses AppKit's
    // documented URL-reading key.
    let objects = unsafe { pasteboard.readObjectsForClasses_options(&classes, Some(&files_only)) };

    let mut directories = Vec::new();
    let mut seen = HashSet::new();
    if let Some(objects) = objects {
        for object in objects.iter() {
            let Some(url) = object.downcast_ref::<NSURL>() else {
                continue;
            };
            push_directory(&mut directories, &mut seen, path_from_file_url(url));
        }
    }

    // `NSPerformService` callers often provide only public.plain-text. NSURL normally
    // accepts that pasteboard representation, but the explicit fallback keeps the
    // contract stable if a caller supplies a minimal pasteboard item that it declines.
    if directories.is_empty()
        && let Some(path) = pasteboard.stringForType(unsafe { NSPasteboardTypeString })
    {
        push_directory(&mut directories, &mut seen, PathBuf::from(path.to_string()));
    }

    (!directories.is_empty()).then_some(directories)
}

fn path_from_file_url(url: &NSURL) -> PathBuf {
    // `NSString::to_string` cannot preserve an unusual non-UTF-8 filename. The filesystem
    // representation is a borrowed C path, copied before the URL goes away, and reaches
    // `chdir` byte-for-byte.
    let representation = url.fileSystemRepresentation();
    // SAFETY: NSURL promises a NUL-terminated filesystem representation that stays valid
    // for the lifetime of `url`; PathBuf copies its bytes here.
    let bytes = unsafe { CStr::from_ptr(representation.as_ptr()) }.to_bytes();
    PathBuf::from(OsStr::from_bytes(bytes))
}

fn push_directory(directories: &mut Vec<PathBuf>, seen: &mut HashSet<PathBuf>, path: PathBuf) {
    if !path.is_absolute() {
        return;
    }
    let directory = if path.is_dir() {
        path
    } else {
        let Some(parent) = path.parent() else { return };
        parent.to_path_buf()
    };
    if seen.insert(directory.clone()) {
        directories.push(directory);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStringExt;
    use std::ptr::NonNull;

    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{
        NSPasteboardItem, NSPasteboardType, NSPasteboardTypeFileURL, NSPasteboardWriting,
    };

    fn scratch() -> crate::pasteboard::test_support::ScratchPasteboard {
        crate::pasteboard::test_support::scratch_pasteboard()
    }

    fn item(
        kind: &NSPasteboardType,
        value: &str,
    ) -> Retained<ProtocolObject<dyn NSPasteboardWriting>> {
        let item = NSPasteboardItem::new();
        item.setString_forType(&NSString::from_str(value), kind);
        ProtocolObject::from_retained(item)
    }

    fn write(
        pasteboard: &NSPasteboard,
        items: &[Retained<ProtocolObject<dyn NSPasteboardWriting>>],
    ) {
        crate::pasteboard::test_support::write_objects(
            pasteboard,
            &NSArray::from_retained_slice(items),
        );
    }

    #[test]
    fn the_provider_exports_both_selectors_named_by_the_plist() {
        let class = ServiceProvider::class();
        assert!(
            class
                .instance_method(objc2::sel!(openTab:userData:error:))
                .is_some()
        );
        assert!(
            class
                .instance_method(objc2::sel!(openWindow:userData:error:))
                .is_some()
        );
    }

    #[test]
    fn a_folder_service_request_keeps_the_folder_it_names() {
        let root = std::env::temp_dir().join(format!(
            "mt-service-folder-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&root).expect("service fixture directory");
        let pb = scratch();
        let url = NSURL::fileURLWithPath(&NSString::from_str(&root.to_string_lossy()));
        write(&pb, &[ProtocolObject::from_retained(url)]);
        assert_eq!(directories_from_pasteboard(&pb), Some(vec![root.clone()]));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_selected_file_opens_its_parent_and_duplicate_parents_collapse() {
        let root = std::env::temp_dir().join(format!(
            "mt-service-files-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let first_dir = root.join("first");
        let second_dir = root.join("second");
        std::fs::create_dir_all(&first_dir).expect("first service fixture directory");
        std::fs::create_dir_all(&second_dir).expect("second service fixture directory");
        let first = first_dir.join("one.txt");
        let second = second_dir.join("two.txt");
        let duplicate = first_dir.join("three.txt");
        std::fs::write(&first, "one").expect("first service fixture");
        std::fs::write(&second, "two").expect("second service fixture");
        std::fs::write(&duplicate, "three").expect("duplicate-parent service fixture");
        let pb = scratch();
        let file_url = unsafe { NSPasteboardTypeFileURL };
        write(
            &pb,
            &[
                item(file_url, &format!("file://{}", first.to_string_lossy())),
                item(file_url, &format!("file://{}", second.to_string_lossy())),
                item(file_url, &format!("file://{}", duplicate.to_string_lossy())),
            ],
        );
        assert_eq!(
            directories_from_pasteboard(&pb),
            Some(vec![first_dir, second_dir])
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_plain_text_directory_is_not_mistaken_for_its_parent() {
        let root = std::env::temp_dir().join(format!(
            "mt-service-text-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&root).expect("service fixture directory");
        let pb = scratch();
        write(
            &pb,
            &[item(
                unsafe { NSPasteboardTypeString },
                &root.to_string_lossy(),
            )],
        );
        assert_eq!(directories_from_pasteboard(&pb), Some(vec![root.clone()]));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn file_url_conversion_preserves_non_utf8_path_bytes() {
        let mut name = format!("mt-service-non-utf8-{}-", std::process::id()).into_bytes();
        name.push(0xff);
        let root = std::env::temp_dir().join(std::ffi::OsString::from_vec(name));
        let c_path = CString::new(root.as_os_str().as_bytes()).expect("NUL-free fixture path");
        let pointer = NonNull::new(c_path.as_ptr().cast_mut()).expect("non-null fixture path");
        // SAFETY: `pointer` references a NUL-terminated CString that lives through this call.
        let url = unsafe {
            NSURL::fileURLWithFileSystemRepresentation_isDirectory_relativeToURL(
                pointer, true, None,
            )
        };
        assert_eq!(path_from_file_url(&url), root);
    }

    #[test]
    fn finders_legacy_filename_list_is_read_as_file_urls() {
        let root = std::env::temp_dir().join(format!(
            "mt-service-legacy-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&root).expect("service fixture directory");
        let pb = scratch();
        let legacy = NSString::from_str("NSFilenamesPboardType");
        let types = NSArray::from_slice(&[&*legacy]);
        // SAFETY: the owner is nil and the array contains the one declared pasteboard type.
        unsafe { pb.declareTypes_owner(&types, None) };
        let paths = NSArray::from_retained_slice(&[NSString::from_str(&root.to_string_lossy())]);
        // SAFETY: NSFilenamesPboardType's documented property list is an array of paths.
        assert!(unsafe { pb.setPropertyList_forType(&paths, &legacy) });
        assert_eq!(directories_from_pasteboard(&pb), Some(vec![root.clone()]));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_relative_or_empty_request_is_rejected() {
        let pb = scratch();
        write(
            &pb,
            &[item(unsafe { NSPasteboardTypeString }, "relative/path")],
        );
        assert_eq!(directories_from_pasteboard(&pb), None);
        pb.clearContents();
        assert_eq!(directories_from_pasteboard(&pb), None);
    }
}
