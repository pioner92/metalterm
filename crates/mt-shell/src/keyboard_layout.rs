//! Current macOS keyboard-layout classification for shortcut matching.
//!
//! `NSEvent.charactersIgnoringModifiers` is enough for letters on most layouts, but not
//! for punctuation: Dvorak's physical Minus key produces `[`, while Russian's physical
//! Grave key also produces ASCII (`]`). The event alone cannot distinguish those cases.
//! We therefore sample the active Unicode layout only when the input source changes and
//! classify it by what its physical letter keys produce.

use std::ffi::{c_ulong, c_void};

use objc2_foundation::MainThreadMarker;

type TisInputSourceRef = *const c_void;
type CfStringRef = *const c_void;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    static kTISPropertyUnicodeKeyLayoutData: CfStringRef;

    fn TISCopyCurrentKeyboardLayoutInputSource() -> TisInputSourceRef;
    fn TISGetInputSourceProperty(
        input_source: TisInputSourceRef,
        property_key: CfStringRef,
    ) -> *const c_void;
    fn LMGetKbdType() -> u8;
    fn UCKeyTranslate(
        key_layout: *const c_void,
        virtual_key_code: u16,
        key_action: u16,
        modifier_key_state: u32,
        keyboard_type: u32,
        key_translate_options: u32,
        dead_key_state: *mut u32,
        max_string_length: c_ulong,
        actual_string_length: *mut c_ulong,
        unicode_string: *mut u16,
    ) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
    fn CFRelease(value: *const c_void);
}

/// Whether the active keyboard layout has a Latin/ASCII letter layer.
///
/// The marker is part of the contract because `LMGetKbdType` is documented as not thread
/// safe. Callers cache this result across ordinary key events and refresh it from the
/// AppKit input-source notification. Failure is conservative toward logical text: it
/// preserves Dvorak/custom-layout punctuation instead of silently turning it into QWERTY.
pub(crate) fn uses_ascii_letters(_mtm: MainThreadMarker) -> bool {
    const KEY_DOWN: u16 = 0;
    const LETTER_KEYS: [u16; 26] = [
        0x00, 0x0B, 0x08, 0x02, 0x0E, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2E, 0x2D, 0x1F,
        0x23, 0x0C, 0x0F, 0x01, 0x11, 0x20, 0x09, 0x0D, 0x07, 0x10, 0x06,
    ];

    // SAFETY: all functions are stable macOS Carbon/CoreFoundation APIs. The copied input
    // source is released exactly once; the property and CFData byte pointer are borrowed
    // from it and remain live until that release. Output buffers match UCKeyTranslate's
    // declared element/count types.
    unsafe {
        let source = TISCopyCurrentKeyboardLayoutInputSource();
        if source.is_null() {
            return true;
        }
        let data = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData);
        if data.is_null() {
            CFRelease(source);
            return true;
        }
        let layout = CFDataGetBytePtr(data).cast::<c_void>();
        if layout.is_null() {
            CFRelease(source);
            return true;
        }

        let keyboard_type = u32::from(LMGetKbdType());
        let mut ascii = false;
        for key_code in LETTER_KEYS {
            let mut dead_key_state = 0;
            let mut actual = 0;
            let mut output = [0u16; 4];
            let status = UCKeyTranslate(
                layout,
                key_code,
                KEY_DOWN,
                0,
                keyboard_type,
                0,
                &mut dead_key_state,
                output.len() as c_ulong,
                &mut actual,
                output.as_mut_ptr(),
            );
            if status == 0
                && actual == 1
                && char::from_u32(u32::from(output[0])).is_some_and(|c| c.is_ascii_alphabetic())
            {
                ascii = true;
                break;
            }
        }
        CFRelease(source);
        ascii
    }
}
