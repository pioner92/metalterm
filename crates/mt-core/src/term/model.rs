use super::*;

/// A transparent background means "the grid clear already painted this".
pub(super) const DEFAULT_BG: u32 = 0;

/// How many characters a printable run may collect before it is written out anyway.
///
/// A bound on memory, not on correctness — see [`TermState::print_run`]. Twenty rows of a
/// wide terminal, which is far past the length at which the per-run work has paid for
/// itself, so the cap costs throughput nothing and stops a program that never sends a
/// control byte from buying a `char` for every byte it prints.
pub(super) const PRINT_RUN_CAP: usize = 4096;

/// Decodes standard base64, rejecting anything malformed rather than guessing.
///
/// Written out rather than pulled in: it is twenty lines, it is on the path of data an
/// arbitrary program can write to the tty, and a dependency here would be a dependency
/// in the crate that is deliberately free of them.
pub(super) fn decode_base64(input: &[u8]) -> Option<String> {
    const INVALID: u8 = 0xff;
    let value = |b: u8| match b {
        b'A'..=b'Z' => b - b'A',
        b'a'..=b'z' => b - b'a' + 26,
        b'0'..=b'9' => b - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => INVALID,
    };

    let trimmed: Vec<u8> = input.iter().copied().filter(|b| *b != b'=').collect();
    let mut out = Vec::with_capacity(trimmed.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for byte in trimmed {
        let v = value(byte);
        if v == INVALID {
            return None;
        }
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    String::from_utf8(out).ok()
}

/// Which palette entry an SGR named, when it named one rather than an RGB triple. Kept beside
/// the resolved colour so DECRQSS can report the parameters the program actually sent — defect
/// I9-a. Both spellings are kept because both round-trip and they are not interchangeable in
/// the answer: `38;5;9` must not come back as `91`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum IndexedColour {
    /// `30..=37` / `40..=47`, and their bright `90..=97` / `100..=107` forms.
    Ansi(u8),
    /// `38;5;n` / `48;5;n`, for any `n` — including `n < 16`, which names an ANSI slot but was
    /// not spelled as one.
    Cube(u8),
}

impl IndexedColour {
    /// The SGR parameters that reproduce this colour, given the base — `30` for a foreground,
    /// `40` for a background.
    pub(super) fn sgr(self, base: u16) -> String {
        match self {
            Self::Ansi(i @ 0..=7) => format!("{}", base + u16::from(i)),
            // 8..=15 is the bright form, 60 above the base.
            Self::Ansi(i) => format!("{}", base + 60 + u16::from(i) - 8),
            Self::Cube(n) => format!("{};5;{n}", base + 8),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Pen {
    pub(super) fg: u32,
    pub(super) bg: u32,
    /// The palette entry behind `fg`/`bg`, when an SGR named one. Read **only** by
    /// [`TermState::sgr_report`] — it never affects what is painted, so a wrong value here
    /// cannot corrupt the screen, only a DECRQSS answer.
    ///
    /// One caveat for anyone adding a comparison: the derived `PartialEq` covers these two
    /// fields, so two pens holding the same colour under different spellings (`31` against a
    /// truecolour SGR that resolves to the same value) are no longer `==`. Nothing in
    /// production compares pens today — only tests do — but a coalescing check that started to
    /// would be reading provenance as if it were appearance.
    pub(super) fg_index: Option<IndexedColour>,
    pub(super) bg_index: Option<IndexedColour>,
    pub(super) attrs: u16,
    /// Blink and conceal, which have no bit left in `attrs`; see
    /// [`ext_flags`](crate::screen::ext_flags).
    pub(super) ext: u8,
    /// Set by SGR 7; swaps fg and bg at write time.
    pub(super) inverse: bool,
    /// SGR 58's underline colour, resolved, or [`NO_UL_COLOUR`] for "the underline follows
    /// the foreground" — SGR 59, and the state every pen starts in.
    ///
    /// On the pen rather than in a side structure, which is what makes DECSC/DECRC, the
    /// alternate-screen swap and `SGR 0` correct for free: both per-screen
    /// [`SavedCursor`] slots copy a whole `Pen`, and `SGR 0` replaces it with `Pen::new`.
    /// A field added here is saved, restored and reset by that machinery without a line of
    /// new code — and one added anywhere else would have had to be threaded through all
    /// three, which is the shape of bug that goes unnoticed until a program restores its
    /// cursor and keeps a colour it had cleared.
    pub(super) ul_colour: u32,
    /// The palette entry behind `ul_colour`, when an SGR named one. Read **only** by
    /// [`TermState::sgr_report`], on the same terms as `fg_index`/`bg_index` above.
    pub(super) ul_index: Option<IndexedColour>,
}

impl Pen {
    pub(super) fn new(theme: &Theme) -> Self {
        Self {
            fg: theme.fg,
            bg: DEFAULT_BG,
            fg_index: None,
            bg_index: None,
            attrs: flags::DEFAULT_FG,
            ext: 0,
            inverse: false,
            ul_colour: NO_UL_COLOUR,
            ul_index: None,
        }
    }

    /// Every write to `fg`/`bg` in this file goes through the five methods below, so the
    /// remembered spelling cannot drift away from the colour it claims to describe. A pen that
    /// paints the wrong colour is visible; one that *reports* a colour it is not holding is
    /// not, and DECRQSS hands the answer back to a program that will replay it.
    pub(super) fn set_fg(&mut self, colour: u32, index: Option<IndexedColour>) {
        self.fg = colour;
        self.fg_index = index;
        self.attrs &= !flags::DEFAULT_FG;
    }

    pub(super) fn set_default_fg(&mut self, theme_fg: u32) {
        self.fg = theme_fg;
        self.fg_index = None;
        self.attrs |= flags::DEFAULT_FG;
    }

    pub(super) fn set_bg(&mut self, colour: u32, index: Option<IndexedColour>) {
        self.bg = colour;
        self.bg_index = index;
    }

    pub(super) fn set_default_bg(&mut self) {
        self.bg = DEFAULT_BG;
        self.bg_index = None;
    }

    /// SGR 58. The remembered spelling goes with the colour, for `set_fg`'s reason.
    pub(super) fn set_ul_colour(&mut self, colour: u32, index: Option<IndexedColour>) {
        self.ul_colour = colour;
        self.ul_index = index;
    }

    /// SGR 59: back to the foreground. The one state a fresh pen is already in, which is why
    /// nothing else has to call this.
    pub(super) fn clear_ul_colour(&mut self) {
        self.ul_colour = NO_UL_COLOUR;
        self.ul_index = None;
    }

    /// Follows a theme change, for a pen still on the default foreground. The spelling is
    /// untouched on purpose: a default foreground has no index to report either way.
    pub(super) fn retint_default_fg(&mut self, colour: u32) {
        if self.attrs & flags::DEFAULT_FG != 0 {
            self.fg = colour;
        }
    }

    /// The attributes a cell written with this pen carries.
    ///
    /// [`flags::DEFAULT_FG`] is dropped under SGR 7, because an inverse cell's *fill* is
    /// the default foreground and its ink is the background: the bit means "the `fg`
    /// field follows the palette", and after the swap it does not.
    pub(super) fn write_attrs(self) -> u16 {
        if self.inverse {
            self.attrs & !flags::DEFAULT_FG
        } else {
            self.attrs
        }
    }

    /// What a blanking operation under this pen leaves behind.
    ///
    /// Carries the attributes as well as the background, and `Screen` decides which of its
    /// primitives keeps them: a scroll does, an erase does not
    /// ([`Blank::background_only`]). That split is measured — B5 in
    /// `oracle-divergences.md` — and it is not the split the plan described, which said the
    /// reference engines carry attributes onto blanked cells generally.
    pub(super) fn blank(self, theme: &Theme) -> Blank {
        Blank::new(self.resolved(theme).1, self.write_attrs(), self.ext)
    }

    pub(super) fn resolved(self, theme: &Theme) -> (u32, u32) {
        if self.inverse {
            // An inverse cell needs an opaque background, so substitute the theme's.
            let bg = if self.bg == 0 { theme.bg } else { self.bg };
            (bg, self.fg)
        } else {
            (self.fg, self.bg)
        }
    }
}

/// A designation that can occupy one ISO 2022 graphical-character-set slot.
#[cfg_attr(test, derive(Clone, Copy, Debug, Eq, PartialEq))]
#[cfg_attr(not(test), allow(dead_code))]
#[repr(u8)]
pub(super) enum Charset {
    DecSpecial = 0,
    British = 1,
    Ascii = 2,
    Utf8 = 3,
}

/// One of the four graphical-character-set slots.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, Eq, PartialEq))]
#[repr(u8)]
pub(super) enum CharsetSlot {
    G0,
    G1,
    G2,
    G3,
}

/// Four G0-G3 designations, GL/GR, and one pending single shift in two bytes.
///
/// S050 mutates designations and mirrors the established G0/G1 GL path. S051 owns the
/// sequences and translation semantics that invoke G2/G3, GR, or a single shift.
#[cfg_attr(test, derive(Clone, Copy, Debug, Eq, PartialEq))]
#[repr(transparent)]
pub(super) struct CharsetState(u16);

impl CharsetState {
    const FIELD_MASK: u16 = 0b11;
    const GL_SHIFT: u32 = 8;
    const GR_SHIFT: u32 = 10;
    #[cfg(test)]
    const SINGLE_SHIFT: u32 = 12;
    #[cfg(test)]
    const SINGLE_MASK: u16 = 0b111 << Self::SINGLE_SHIFT;
    pub(super) const DEFAULT: Self =
        Self(((Charset::Utf8 as u16) * 0b0101_0101) | ((CharsetSlot::G2 as u16) << Self::GR_SHIFT));

    #[cfg(test)]
    const fn designation_shift(slot: CharsetSlot) -> u32 {
        (slot as u32) * 2
    }

    #[cfg(test)]
    pub(super) const fn designation(self, slot: CharsetSlot) -> Charset {
        match (self.0 >> Self::designation_shift(slot)) & Self::FIELD_MASK {
            0 => Charset::DecSpecial,
            1 => Charset::British,
            2 => Charset::Ascii,
            3 => Charset::Utf8,
            _ => unreachable!(),
        }
    }

    #[cfg(test)]
    pub(super) fn designate(&mut self, slot: CharsetSlot, charset: Charset) {
        self.designate_raw(slot as u8, charset as u8);
    }

    #[inline(always)]
    pub(super) fn designate_raw(&mut self, slot: u8, charset: u8) {
        debug_assert!(slot <= CharsetSlot::G3 as u8);
        debug_assert!(charset < 4);
        let shift = u32::from(slot) * 2;
        self.0 = (self.0 & !(Self::FIELD_MASK << shift)) | (u16::from(charset) << shift);
    }

    #[cfg(test)]
    pub(super) const fn gl(self) -> CharsetSlot {
        Self::slot((self.0 >> Self::GL_SHIFT) & Self::FIELD_MASK)
    }

    #[cfg(test)]
    pub(super) const fn gr(self) -> CharsetSlot {
        Self::slot((self.0 >> Self::GR_SHIFT) & Self::FIELD_MASK)
    }

    #[cfg(test)]
    pub(super) const fn single_shift(self) -> Option<CharsetSlot> {
        match (self.0 >> Self::SINGLE_SHIFT) & 0b111 {
            0 => None,
            value @ 1..=4 => Some(Self::slot(value - 1)),
            _ => None,
        }
    }

    #[inline(always)]
    pub(super) fn set_gl(&mut self, slot: CharsetSlot) {
        self.0 =
            (self.0 & !(Self::FIELD_MASK << Self::GL_SHIFT)) | ((slot as u16) << Self::GL_SHIFT);
    }

    #[cfg(test)]
    pub(super) fn set_gr(&mut self, slot: CharsetSlot) {
        self.0 =
            (self.0 & !(Self::FIELD_MASK << Self::GR_SHIFT)) | ((slot as u16) << Self::GR_SHIFT);
    }

    #[cfg(test)]
    pub(super) fn set_single_shift(&mut self, slot: Option<CharsetSlot>) {
        let value = slot.map_or(0, |slot| (slot as u16) + 1);
        self.0 = (self.0 & !Self::SINGLE_MASK) | (value << Self::SINGLE_SHIFT);
    }

    #[cfg(test)]
    const fn slot(value: u16) -> CharsetSlot {
        match value {
            0 => CharsetSlot::G0,
            1 => CharsetSlot::G1,
            2 => CharsetSlot::G2,
            3 => CharsetSlot::G3,
            _ => unreachable!(),
        }
    }
}

impl Default for CharsetState {
    fn default() -> Self {
        Self::DEFAULT
    }
}

const SAVED_ORIGIN: u8 = 1 << 0;
const SAVED_PENDING_WRAP: u8 = 1 << 1;
const SAVED_G0_DEC_GRAPHICS: u8 = 1 << 2;
const SAVED_G1_DEC_GRAPHICS: u8 = 1 << 3;
const SAVED_SHIFTED_OUT: u8 = 1 << 4;

/// The complete DECSC slot for one screen.
///
/// Ghostty's pinned slot is per primary/alternate screen and saves position, rendition,
/// pending wrap, origin mode and charset state. MetalTerm supports G0/G1 designation plus
/// GL invocation, so those are the charset leaves represented here. Cursor shape,
/// visibility and DECAWM deliberately stay out: post-restore Ghostty probes show all three
/// retain the value set after the save.
///
/// Fixed-size and `Copy` by construction: save/restore is a handful of register copies,
/// with no allocation or lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SavedCursor {
    pub(super) pen: Pen,
    pub(super) col: u16,
    pub(super) row: u16,
    flags: u8,
}

impl SavedCursor {
    #[inline(always)]
    pub(super) fn new(theme: &Theme) -> Self {
        Self {
            pen: Pen::new(theme),
            col: 0,
            row: 0,
            flags: 0,
        }
    }

    #[inline(always)]
    pub(super) fn origin_mode(self) -> bool {
        self.flags & SAVED_ORIGIN != 0
    }

    #[inline(always)]
    pub(super) fn pending_wrap(self) -> bool {
        self.flags & SAVED_PENDING_WRAP != 0
    }

    #[inline(always)]
    pub(super) fn g0_is_dec_graphics(self) -> bool {
        self.flags & SAVED_G0_DEC_GRAPHICS != 0
    }

    #[inline(always)]
    pub(super) fn g1_is_dec_graphics(self) -> bool {
        self.flags & SAVED_G1_DEC_GRAPHICS != 0
    }

    #[inline(always)]
    pub(super) fn shifted_out(self) -> bool {
        self.flags & SAVED_SHIFTED_OUT != 0
    }

    pub(super) fn set_pending_wrap(&mut self, pending: bool) {
        if pending {
            self.flags |= SAVED_PENDING_WRAP;
        } else {
            self.flags &= !SAVED_PENDING_WRAP;
        }
    }

    #[inline(always)]
    pub(super) fn capture(state: &TermState) -> Self {
        let flags = if state.origin_mode { SAVED_ORIGIN } else { 0 }
            | if state.wrap_pending {
                SAVED_PENDING_WRAP
            } else {
                0
            }
            | if state.g0_is_dec_graphics {
                SAVED_G0_DEC_GRAPHICS
            } else {
                0
            }
            | if state.g1_is_dec_graphics {
                SAVED_G1_DEC_GRAPHICS
            } else {
                0
            }
            | if state.shifted_out {
                SAVED_SHIFTED_OUT
            } else {
                0
            };
        Self {
            pen: state.pen,
            col: state.col,
            row: state.row,
            flags,
        }
    }
}

/// Mutable terminal state, separate from the parser so `vte` can borrow it.
/// Decodes `%XX` escapes in an OSC 7 path.
///
/// Shells percent-encode anything outside the unreserved set, so a directory with a
/// space arrives as `%20` and would otherwise be shown, and used, verbatim. Invalid
/// escapes are left as written rather than dropped — a path is more useful slightly
/// wrong than silently shortened.
pub(super) fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push((hi * 16 + lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Caret shape an application asked for with DECSCUSR.
///
/// Duplicated rather than shared with `mt_gpu::motion::CursorShape`: `mt-core` is the
/// model and owns no Apple dependency, and the renderer's enum carries presentation
/// concerns this one has no business knowing. The renderer maps between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Underline,
    Bar,
}

/// The kitty keyboard protocol's five flag bits, as all three lineages spell them:
/// `rio-vt-0.5.24/src/ansi/mod.rs:86-101`, `wezterm-input-types/src/lib.rs:2035-2042`
/// and `libghostty-vt-sys-0.2.1/src/bindings.rs:74-80` agree bit for bit, including
/// ghostty's `KITTY_KEY_ALL = 31`.
pub mod kitty {
    /// `Esc`, and every `ctrl`/`alt` combination, come back as `CSI … u` instead of the
    /// legacy byte a program cannot tell apart from a real escape.
    pub const DISAMBIGUATE: u8 = 1;
    /// Key release and repeat are reported as well as press.
    pub const REPORT_EVENT_TYPES: u8 = 2;
    /// The shifted key and the base-layout key ride along as sub-parameters.
    pub const REPORT_ALTERNATE_KEYS: u8 = 4;
    /// Every key becomes an escape sequence, including plain text keys.
    pub const REPORT_ALL_AS_ESCAPE: u8 = 8;
    /// The text a key would have produced rides along after the modifiers.
    pub const REPORT_ASSOCIATED_TEXT: u8 = 16;
    /// Every bit the protocol defines.
    pub const ALL: u8 = 31;

    /// The bits this terminal will actually let a program set.
    ///
    /// Not `ALL`, and every omission is a capability the shell cannot reach today.
    /// Accepting a bit and dropping what it asks for would answer the query with a
    /// capability we do not have — the same reason DA1 declines sixel (`\e[?62;22c`) and
    /// the terminfo declines `Setulc`. A program that sets 31 reads back 17 and knows
    /// exactly where it stands.
    ///
    /// - `REPORT_EVENT_TYPES` needs key-*up* events, and `mt_shell::view` implements
    ///   `keyDown:` only.
    /// - `REPORT_ALTERNATE_KEYS` needs the base-layout key behind the one macOS reports.
    /// - `REPORT_ALL_AS_ESCAPE` is **encoded** by `keys::kitty_sequence` and still not
    ///   offered, because an unmodified text key never reaches that encoder: AppKit routes
    ///   it to the input method, and `view.rs`'s `insertText:` writes it to the pty
    ///   itself. Advertising the bit would promise `CSI 97;1u` for `a` and deliver `a`.
    ///   The encoder is ready; the route is the row (`INBOX-R7-02a.md`, `R7-02a-02`).
    pub const SUPPORTED: u8 = DISAMBIGUATE | REPORT_ASSOCIATED_TEXT;
}

/// How deep the flag stack goes before the oldest entry is dropped.
///
/// The two lineages differ and both are bounded: rio takes 8
/// (`rio-vt-0.5.24/src/crosswords/mod.rs:424`), wezterm 128
/// (`wezterm/term/src/terminalstate/performer.rs:553-555`). An unbounded stack is a
/// memory bug wearing a feature's clothes — a program in a loop pushing without popping
/// would grow it forever — so this is 8, rio's number, at one byte a level.
pub(super) const KITTY_STACK_DEPTH: usize = 8;

/// The keyboard-protocol state: the kitty flag stack, and xterm's `modifyOtherKeys`
/// level beside it.
///
/// Both are *input* modes. Nothing in here changes a cell; what they change is the bytes
/// the key encoder produces, and that encoder is `mt_shell::keys`, one crate up. This is
/// the same split `application_keypad` and `newline_mode` already have — the model owns
/// the bit because the sequence that sets it arrives in the byte stream, and the shell
/// reads it back through [`TermState::keyboard_protocol`].
///
/// The stack is per screen, as it is in both lineages — wezterm hangs it off `Screen`
/// (`term/src/screen.rs:38`), rio keeps an `inactive_keyboard_mode_stack` it swaps
/// (`crosswords/mod.rs:480`). A full-screen program that pushes flags and dies without
/// popping them must not leave the shell underneath it in a protocol the shell never
/// asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyboardProtocol {
    /// Level 0 is the base and is never popped; `depth` counts the pushes above it.
    stack: [u8; KITTY_STACK_DEPTH],
    depth: usize,
    /// The screen that is not showing keeps its own stack, swapped on `?1049` and its
    /// two siblings.
    inactive: [u8; KITTY_STACK_DEPTH],
    inactive_depth: usize,
    /// xterm's `modifyOtherKeys` level: 0 off, 1 all but the well-known keys, 2 every
    /// modified key. `CSI > 4 ; Pv m`.
    pub(super) modify_other_keys: u8,
}

impl Default for KeyboardProtocol {
    fn default() -> Self {
        Self {
            stack: [0; KITTY_STACK_DEPTH],
            depth: 0,
            inactive: [0; KITTY_STACK_DEPTH],
            inactive_depth: 0,
            modify_other_keys: 0,
        }
    }
}

impl KeyboardProtocol {
    /// The flags in effect — the top of the stack, or none at all when it is empty.
    pub fn kitty_flags(&self) -> u8 {
        if self.depth == 0 {
            0
        } else {
            self.stack[self.depth - 1]
        }
    }

    /// xterm's `modifyOtherKeys` level, 0 when the mode is off.
    pub fn modify_other_keys(&self) -> u8 {
        self.modify_other_keys
    }

    /// `CSI > flags u`. A push past the limit drops the *oldest* level rather than
    /// refusing the push, which is wezterm's choice
    /// (`terminalstate/performer.rs:553-555`) and the only one of the two that keeps the
    /// flags currently in effect correct: rio's ring wraps its index instead
    /// (`crosswords/mod.rs:3943-3947`), so its ninth push overwrites the base level and
    /// its pop-past-empty lands on a stale entry.
    pub(super) fn push(&mut self, flags: u8) {
        if self.depth == KITTY_STACK_DEPTH {
            self.stack.copy_within(1.., 0);
            self.depth -= 1;
        }
        self.stack[self.depth] = flags & kitty::SUPPORTED;
        self.depth += 1;
    }

    /// `CSI < number u`. Popping more levels than exist empties the stack and leaves the
    /// flags at zero, which is the state a program that never spoke the protocol sees.
    pub(super) fn pop(&mut self, count: u16) {
        self.depth = self.depth.saturating_sub(usize::from(count));
    }

    /// `CSI = flags ; mode u`, where mode is 1 replace, 2 set the named bits, 3 clear
    /// them. Both lineages read anything else as replace
    /// (`rio .../handler.rs:1501-1506`, `wezterm .../performer.rs:529-533`), and a set
    /// with an empty stack writes the base level rather than pushing one.
    pub(super) fn set(&mut self, flags: u8, mode: u16) {
        let flags = flags & kitty::SUPPORTED;
        let current = self.kitty_flags();
        let next = match mode {
            2 => current | flags,
            3 => current & !flags,
            _ => flags,
        };
        if self.depth == 0 {
            self.depth = 1;
        }
        self.stack[self.depth - 1] = next;
    }

    /// The screens change places; so do their stacks.
    pub(super) fn swap_screens(&mut self) {
        std::mem::swap(&mut self.stack, &mut self.inactive);
        std::mem::swap(&mut self.depth, &mut self.inactive_depth);
    }
}

/// Columns between two power-on tab stops.
pub(super) const TAB_INTERVAL: u16 = 8;

/// The stop table a terminal powers on with: every eighth column, starting at column 8.
///
/// Column 0 carries no stop — `HT` only ever moves *forward*, so a stop there could never
/// be landed on — and neither does the last column, which is where a tab with nothing ahead
/// of it stops anyway. Both match the three oracles' tables exactly, so the boundary cases
/// (`\t` on an empty row, `CBT` from column 0) need no special-casing on either side.
pub(super) fn default_tab_stops(cols: u16) -> Vec<bool> {
    let mut stops = vec![false; usize::from(cols)];
    // `u32` because the last stop of a 65 535-column grid is 65 528: the next step past it
    // overflows a `u16` before the loop condition gets to reject it.
    let mut col = u32::from(TAB_INTERVAL);
    while col + 1 < u32::from(cols) {
        stops[col as usize] = true;
        col += u32::from(TAB_INTERVAL);
    }
    stops
}

/// Reads a 256-colour or 24-bit colour from an SGR 38/48 sequence.
///
/// Both the colon form (`38:2::r:g:b`, all in one parameter) and the legacy semicolon
/// form (`38;2;r;g;b`, spread across parameters) appear in the wild.
pub(super) fn extended_colour(
    param: &[u16],
    iter: &mut vte::ParamsIter<'_>,
    ansi: &[u32; 16],
    theme: &Theme,
) -> Option<(u32, Option<IndexedColour>)> {
    let mut sub = param.iter().skip(1).copied();
    let mut next = || {
        sub.next()
            .or_else(|| iter.next().and_then(|p| p.first().copied()))
    };

    match next()? {
        2 => {
            let mut r = next()?;
            let mut g = next()?;
            let mut b = next()?;
            // The colon form has an empty colour-space id at index 2: `38:2::r:g:b`.
            if let (0, Some(extra)) = (r, sub.next()) {
                r = g;
                g = b;
                b = extra;
            }
            Some((
                pack(r.min(255) as u8, g.min(255) as u8, b.min(255) as u8),
                None,
            ))
        }
        5 => {
            let n = next()?.min(255) as u8;
            Some((palette_colour(ansi, theme, n), Some(IndexedColour::Cube(n))))
        }
        _ => None,
    }
}

/// One pen colour, spelled the way the program that set it spelled it: the index if an SGR
/// named one, the resolved triple otherwise. The counterpart of [`extended_colour`], which
/// reads exactly these forms.
pub(super) fn colour_report(colour: u32, index: Option<IndexedColour>, base: u16) -> String {
    match index {
        Some(indexed) => indexed.sgr(base),
        None => format!(
            "{};2;{};{};{}",
            base + 8,
            (colour >> 24) & 0xff,
            (colour >> 16) & 0xff,
            (colour >> 8) & 0xff
        ),
    }
}

/// The colour behind a palette index — and the **only** place that decision is made, so
/// `SGR 38;5;n` and an `OSC 4` query cannot reach different conclusions about index `n`.
///
/// `n < 16` names an ANSI slot: the same one `30..=37`/`90..=97` read from `ansi`, which
/// `OSC 4` can retint per session — not the theme's own fixed table, or the two would
/// silently disagree the moment a program customizes the palette (`\e[38;5;1m` would still
/// draw the old red after `OSC 4;1;#ff0000` changed what `\e[31m` draws). The cube and
/// greyscale ramp (16-255) stay theme-derived: the design calls tinting them a bug.
pub(super) fn palette_colour(ansi: &[u32; 16], theme: &Theme, n: u8) -> u32 {
    if n < 16 {
        ansi[n as usize]
    } else {
        theme.xterm256(n)
    }
}

pub(super) const fn pack(r: u8, g: u8, b: u8) -> u32 {
    ((r as u32) << 24) | ((g as u32) << 16) | ((b as u32) << 8) | 0xff
}

/// The 31 VT100 "DEC Special Graphics" glyphs SCS designates onto G0 or G1 (`ESC ( 0`
/// / `ESC ) 0`) — what most curses programs actually draw pane borders with is `SCS`
/// alone on G0 (`xterm-256color`'s `smacs=\E(0`/`rmacs=\E(B`, no shift at all, since
/// G0 is already invoked), with `screen`/`tmux`'s G1 + `SO`/`SI` idiom as the less
/// common alternative. Only the printable ASCII range `` ` ``–`~` (0x60–0x7e) is
/// remapped; anything else, digits included, passes through unchanged, matching real
/// DEC terminals.
pub(super) fn dec_special_graphics(c: char) -> Option<char> {
    Some(match c {
        '`' => '\u{25c6}', // ◆
        'a' => '\u{2592}', // ▒
        'b' => '\u{2409}', // ␉ HT
        'c' => '\u{240c}', // ␌ FF
        'd' => '\u{240d}', // ␍ CR
        'e' => '\u{240a}', // ␊ LF
        'f' => '\u{00b0}', // °
        'g' => '\u{00b1}', // ±
        'h' => '\u{2424}', // ␤ NL
        'i' => '\u{240b}', // ␋ VT
        'j' => '\u{2518}', // ┘
        'k' => '\u{2510}', // ┐
        'l' => '\u{250c}', // ┌
        'm' => '\u{2514}', // └
        'n' => '\u{253c}', // ┼
        'o' => '\u{23ba}', // ⎺ scan line 1
        'p' => '\u{23bb}', // ⎻ scan line 3
        'q' => '\u{2500}', // ─ scan line 5
        'r' => '\u{23bc}', // ⎼ scan line 7
        's' => '\u{23bd}', // ⎽ scan line 9
        't' => '\u{251c}', // ├
        'u' => '\u{2524}', // ┤
        'v' => '\u{2534}', // ┴
        'w' => '\u{252c}', // ┬
        'x' => '\u{2502}', // │
        'y' => '\u{2264}', // ≤
        'z' => '\u{2265}', // ≥
        '{' => '\u{03c0}', // π
        '|' => '\u{2260}', // ≠
        '}' => '\u{00a3}', // £
        '~' => '\u{00b7}', // ·
        _ => return None,
    })
}

/// Parses an OSC colour-set spec: `#RRGGBB`, or the X11-style `rgb:R.../G.../B...`
/// where each channel is 1–4 hex digits. Shared by OSC 4/10/11/12 so there is exactly
/// one place that understands the wire format, not one copy per sequence.
pub(super) fn parse_colour_spec(spec: &[u8]) -> Option<u32> {
    let text = std::str::from_utf8(spec).ok()?;
    if let Some(hex) = text.strip_prefix('#') {
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        return Some(pack(r, g, b));
    }
    let rest = text.strip_prefix("rgb:")?;
    let mut parts = rest.split('/');
    // xterm reads only the leading two hex digits of a channel that reports more, and
    // doubles a lone digit — `f`, `ff` and `ffff` all mean full intensity.
    let channel = |s: &str| -> Option<u8> {
        if s.is_empty() || s.len() > 4 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let two = if s.len() >= 2 {
            s[..2].to_string()
        } else {
            s.repeat(2)
        };
        u8::from_str_radix(&two, 16).ok()
    };
    let r = channel(parts.next()?)?;
    let g = channel(parts.next()?)?;
    let b = channel(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(pack(r, g, b))
}

/// Formats an OSC colour-query reply: `ESC ] <prefix> ; rgb:RRRR/GGGG/BBBB <terminator>`,
/// each byte doubled into the 16-bit-per-channel form xterm itself replies with. The
/// terminator echoes how the query itself arrived — a program that sent `ST` may not
/// expect (or parse) a `BEL`-terminated answer.
/// Appends a decimal number to a reply buffer without allocating.
///
/// Every existing reply in this file goes through `format!`, which builds and drops a
/// `String` per query; the arms added by `R7-02e` do not, because `?2048` fires on every
/// resize and a live window drag is a stream of them. Five digits covers `u16`.
/// A desktop notification a program asked for — `OSC 9` (growl) or `OSC 777 ; notify`.
///
/// The core's whole job is to produce this; posting it is the shell's, because
/// `UNUserNotificationCenter` is not something a terminal model can hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    /// `OSC 9` carries no title, so it is empty there — rio does the same
    /// (`performer/handler.rs:1165`, `desktop_notification(String::new(), body)`).
    pub title: String,
    pub body: String,
}

/// How many titles `CSI 22 t` may park before the oldest is dropped. rio's depth, from
/// `rio-vt-0.5.25/src/crosswords/mod.rs:421`.
pub(super) const TITLE_STACK_MAX_DEPTH: usize = 4096;

pub(super) fn push_num(out: &mut Vec<u8>, n: u16) {
    let mut buf = [0u8; 5];
    let mut i = buf.len();
    let mut n = n;
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.extend_from_slice(&buf[i..]);
}

pub(super) fn format_colour_reply(prefix: &str, colour: u32, bell_terminated: bool) -> Vec<u8> {
    let (r, g, b) = (
        (colour >> 24) & 0xff,
        (colour >> 16) & 0xff,
        (colour >> 8) & 0xff,
    );
    let terminator = if bell_terminated { "\x07" } else { "\x1b\\" };
    format!("\x1b]{prefix};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}{terminator}")
        .into_bytes()
}

/// How many payload bytes a DCS may carry before this terminal stops listening.
///
/// A program can open a DCS and never terminate it: `put` would then be called for every
/// byte it ever writes, and an unbounded accumulator turns that into a memory-exhaustion
/// path any process with a tty can trigger by accident. 1 KiB sits far above real
/// traffic — a DECRQSS payload is never more than three bytes, and the only payload that
/// grows is a multi-name XTGETTCAP, where each name hex-encodes to roughly ten bytes, so
/// this holds ~90 of them against the dozen a real client asks for.
pub(super) const DCS_PAYLOAD_LIMIT: usize = 1024;

/// Which DCS is currently being received.
///
/// `vte` parses the framing and hands the payload over byte by byte; this is the terminal
/// deciding, at `hook` time, what the bytes about to arrive *are*. The classification has
/// to happen there rather than at `unhook` because it is the intermediates and the final
/// character — which only `hook` sees — that name the sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Dcs {
    /// XTGETTCAP, `DCS + q <hex names> ST`: "do you have this terminfo capability?"
    GetTcap,
    /// DECRQSS, `DCS $ q <setting> ST`: "what is this setting set to?"
    Rqss,
    /// Recognised as a DCS and deliberately unanswered. The payload is consumed and
    /// dropped without being stored, which costs nothing and — the point of the variant —
    /// keeps it off the screen. See `Performer::hook` for what lands here and why.
    Ignored,
    /// The payload ran past [`DCS_PAYLOAD_LIMIT`]. Sticky for the rest of the sequence:
    /// once the terminal has stopped listening it must not start again, or a later byte
    /// would bring the length back under the ceiling and produce an answer to half a
    /// question.
    TooLong,
}

/// Decodes one hex-encoded XTGETTCAP capability name.
///
/// `None` for anything that is not a non-empty, even-length run of hex digits. Half of a
/// name is a *different* name — `Co` truncated to `C` is not a capability this terminal
/// has — so a malformed request is refused rather than guessed at, which is the same rule
/// the DA and DECRQM replies already follow.
pub(super) fn decode_hex(input: &[u8]) -> Option<Vec<u8>> {
    if input.is_empty() || !input.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(input.len() / 2);
    for pair in input.chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push((hi * 16 + lo) as u8);
    }
    Some(out)
}

/// Appends `value` to `out` as XTGETTCAP hex: two lowercase digits per byte.
pub(super) fn push_hex(value: &str, out: &mut Vec<u8>) {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    for byte in value.bytes() {
        out.push(DIGITS[(byte >> 4) as usize]);
        out.push(DIGITS[(byte & 0x0f) as usize]);
    }
}

/// The value this terminal answers for an XTGETTCAP capability name, or `None` to refuse.
///
/// The list is deliberately three entries long. XTGETTCAP's documented purpose is to let
/// a program read capabilities *without* a terminfo database, and xterm's own description
/// singles out exactly three names that are not key lookups — `Co`/`colors`, `TN`/`name`
/// and `RGB`. Everything else a program can ask for is a key capability (`kDC`, `kHOM`,
/// …) whose value would have to come from a termcap table this terminal does not ship;
/// inventing one would be the third instance of the bug this branch has already fixed
/// twice, and the fallback for a refusal is the terminfo entry itself, which is
/// authoritative and installed. A refusal costs the program one lookup, not a timeout.
///
/// - `Co`/`colors` → `256`. Honest: the whole 256-colour palette resolves through
///   `Theme::xterm256`, and `use=xterm-256color` declares the same number.
/// - `RGB` → `8`. The ncurses direct-colour extension, and genuinely implemented — SGR
///   `38;2`/`48;2` land in `extended_colour`. The value is the *numeric* form because
///   that is what the shipped entry declares (`RGB#8`); answering the `8/8/8` string form
///   would have this terminal contradict its own terminfo.
/// - `TN`/`name` is **refused**, and that is the interesting one. The honest value is the
///   `TERM` the child was actually given, which `pty::prepare_terminfo` decides at spawn
///   time — `pty::TERM_NAME` when the entry compiled into `~/.terminfo`,
///   `xterm-256color` when `tic` failed. That decision is not visible from the model, and answering the wrong
///   one sends a program looking up an entry that does not exist on the machine. A
///   program refused here reads `$TERM` instead, which is correct by construction.
pub(super) fn xtgettcap_value(name: &[u8]) -> Option<&'static str> {
    match name {
        b"Co" | b"colors" => Some("256"),
        b"RGB" => Some("8"),
        _ => None,
    }
}

pub(super) struct Performer<'a>(pub(super) &'a mut TermState, pub(super) usize);

/// How many parameters a CSI final takes when it is one of the fixed-arity control
/// functions [`Performer::csi_dispatch`] implements in its standard (no-intermediate) form —
/// `None` for everything else. `R4c-01`.
///
/// **The list is exactly the standard-form arms of that `match`, and it is a list rather than
/// a rule for a reason.** A final byte's arity belongs to the control function, not to the
/// byte: `T` is `SD` with one parameter and xterm's highlight-tracking request with five,
/// `S` is `SU` here and `XTSMGRAPHICS` behind a `?`, and `s` is either `SCOSC` or DECSLRM
/// depending on how many parameters arrive. Naming only what this terminal implements, and
/// only unprefixed, keeps the rejection from reaching a sequence whose arity we would be
/// guessing at.
///
/// Absent on purpose: `m` (`SGR`), `h`/`l` (`SM`/`RM`) and `s`/`u`. The first three are
/// variadic — a parameter *list* is the point — and `s` is the ambiguity above.
/// Whether `CSI ? u` is answered at all.
///
/// The query is how a program discovers the protocol, so it is the *advertisement*, and
/// it stayed `false` while the encoder still produced legacy bytes — a program that gets
/// an answer and pushes flags is worse off than one that was never offered the protocol.
/// It is `true` since `mt_shell::view`'s `keyDown:` passes
/// [`TermState::keyboard_protocol`] to `keys::encode_with_keyboard`, which is what makes
/// the answer true. **Do not flip this without following that call.**
pub(super) const KITTY_KEYBOARD_ADVERTISED: bool = true;

/// One kitty flag parameter, truncated as both lineages truncate it — the defined bits
/// of the low byte, `KeyboardModes::from_bits_truncate(param as u8)` at
/// `rio-vt-0.5.24/src/performer/handler.rs:1500`.
pub(super) const fn kitty_flag_arg(value: u16) -> u8 {
    (value as u8) & kitty::ALL
}

pub(super) const fn fixed_arity(action: char) -> Option<usize> {
    Some(match action {
        // `Pn`. `CUU`/`CUD`/`CUF`/`CUB`, `CHA`/`HPA`/`VPA`, `ED`/`EL`, `IL`/`DL`, `DCH`/`ICH`,
        // `ECH`, `SU`/`SD`, `REP`, `TBC`, `CHT`/`CBT`, `DA`, `DSR`.
        'A' | 'B' | 'C' | 'D' | 'E' | 'F' | 'G' | 'I' | 'J' | 'K' | 'L' | 'M' | 'P' | 'S' | 'T'
        | 'X' | 'Z' | '@' | '`' | 'a' | 'b' | 'c' | 'd' | 'e' | 'g' | 'n' => 1,
        // `Pn ; Pn`. `CUP`/`HVP`, and `DECSTBM`.
        'H' | 'f' | 'r' => 2,
        _ => return None,
    })
}
