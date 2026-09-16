//! The bundle's Info.plist: usage descriptions, Finder Services, tab links and Sparkle keys.

use super::*;

/// The strings macOS shows when a program *inside* Metalterm asks for something guarded.
///
/// A terminal is the parent process, so the prompt names this bundle, not the command the
/// user actually ran — "Metalterm would like to use the microphone" is baffling on its
/// own. Ghostty and Warp both solve it the same way, by saying a program inside the
/// terminal is asking, and that phrasing is copied here for the same reason.
///
/// For the hard services (microphone, camera, contacts, calendars, photos) a missing
/// string is not a bad prompt but a kill: the OS terminates the process rather than
/// prompt without one. Documents, Desktop and Downloads are deliberately absent — neither
/// Ghostty nor Warp declares them, and macOS presents its own prompt for those.
pub(super) fn usage_descriptions() -> String {
    [
        ("NSAppleEventsUsageDescription", "use AppleScript"),
        ("NSBluetoothAlwaysUsageDescription", "use Bluetooth"),
        ("NSCalendarsFullAccessUsageDescription", "access your calendar"),
        ("NSCalendarsUsageDescription", "access your calendar"),
        ("NSCameraUsageDescription", "use the camera"),
        ("NSContactsUsageDescription", "access your contacts"),
        ("NSLocalNetworkUsageDescription", "access the local network"),
        ("NSLocationUsageDescription", "access your location"),
        ("NSMicrophoneUsageDescription", "use your microphone"),
        ("NSPhotoLibraryUsageDescription", "access your photo library"),
        ("NSRemindersFullAccessUsageDescription", "access your reminders"),
        ("NSRemindersUsageDescription", "access your reminders"),
        ("NSSpeechRecognitionUsageDescription", "use speech recognition"),
        ("NSSystemAdministrationUsageDescription", "have elevated privileges"),
    ]
    .iter()
    .map(|(key, what)| {
        format!("    <key>{key}</key><string>A program running in {APP_NAME} wants to {what}.</string>\n")
    })
    .collect()
}

/// The Finder-facing Services implemented by `mt_shell::services`.
///
/// `NSSendFileTypes` is the modern file-selection contract used by Terminal.app;
/// `NSFilenamesPboardType` keeps Finder compatibility with the established Services
/// pasteboard, and `public.plain-text` supports `NSPerformService` callers. The runtime
/// reader accepts all three representations and reduces them to absolute directories.
pub(super) fn finder_service(menu_item: &str, message: &str) -> String {
    format!(
        r#"        <dict>
            <key>NSMenuItem</key>
            <dict>
                <key>default</key><string>{menu_item}</string>
            </dict>
            <key>NSMessage</key><string>{message}</string>
            <key>NSRequiredContext</key>
            <dict>
                <key>NSTextContent</key><string>FilePath</string>
            </dict>
            <key>NSSendFileTypes</key>
            <array>
                <string>public.directory</string>
                <string>com.apple.resolvable</string>
            </array>
            <key>NSSendTypes</key>
            <array>
                <string>NSFilenamesPboardType</string>
                <string>public.plain-text</string>
            </array>
        </dict>
"#
    )
}

pub(super) fn finder_services() -> String {
    format!(
        r#"    <key>NSServices</key>
    <array>
{tab}{window}    </array>
"#,
        tab = finder_service("New Metalterm Tab Here", "openTab"),
        window = finder_service("New Metalterm Window Here", "openWindow"),
    )
}

pub(super) fn info_plist(build: &str, version: &str, number: &str, flavor: BundleFlavor) -> String {
    let app_name = flavor.app_name();
    let bundle_id = flavor.bundle_id();
    let services = if flavor == BundleFlavor::Production {
        finder_services()
    } else {
        String::new()
    };
    let sparkle = if flavor == BundleFlavor::Production {
        sparkle_keys()
    } else {
        String::new()
    };
    let tab_links = if flavor == BundleFlavor::Production {
        format!(
            "    <key>CFBundleURLTypes</key>\n\
             <array><dict>\n\
             <key>CFBundleURLName</key><string>{bundle_id}.tab</string>\n\
             <key>CFBundleTypeRole</key><string>Viewer</string>\n\
             <key>CFBundleURLSchemes</key><array><string>metalterm</string></array>\n\
             </dict></array>\n"
        )
    } else {
        String::new()
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>{app_name}</string>
    <key>CFBundleDisplayName</key><string>{app_name}</string>
    <key>CFBundleExecutable</key><string>{app_name}</string>
    <key>CFBundleIdentifier</key><string>{bundle_id}</string>
    <key>CFBundleIconFile</key><string>{ICON_NAME}</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>{version}</string>
    <key>CFBundleVersion</key><string>{number}</string>
    <key>MTBuildCommit</key><string>{build}</string>
    <key>LSMinimumSystemVersion</key><string>{MACOS_MIN}</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
{services}{tab_links}{sparkle}{usage}</dict>
</plist>
"#,
        version = version,
        build = build,
        number = number,
        services = services,
        tab_links = tab_links,
        sparkle = sparkle,
        usage = usage_descriptions()
    )
}

/// Sparkle's keys, emitted only when there is a public key to check signatures against.
///
/// All or nothing, and never the feed alone: `mt_shell::updater` requires both keys before
/// it will so much as load the framework, so a plist carrying a feed and no key would
/// describe an updater that never runs. Better to emit neither and have the menu item grey
/// itself out honestly.
pub(super) fn sparkle_keys() -> String {
    if SPARKLE_PUBLIC_KEY.is_empty() {
        return String::new();
    }
    format!(
        "    <key>SUFeedURL</key><string>{FEED_URL}</string>\n\
             <key>SUPublicEDKey</key><string>{SPARKLE_PUBLIC_KEY}</string>\n\
             <key>SUEnableAutomaticChecks</key><true/>\n"
    )
}
