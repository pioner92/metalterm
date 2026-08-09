//! The terminal: cursor state, SGR, and the VT parser driving a [`Screen`].
//!
//! The parser is `vte`, which is the Paul Williams ANSI DFA that TERMINAL_CORE §2(b)
//! describes writing by hand. Damage tracking is not the parser's job — `Screen::put`
//! already diffs against the old cell, so morph and flash come out of a real terminal
//! session for free.

use std::collections::VecDeque;

use vte::{Params, Perform};

use crate::screen::{Screen, ScreenMode, flags};
use crate::semantic::{CommandBlock, SemanticPhase, SemanticPoint, SemanticTracker};
use crate::source::{GridSource, RowSemantic, SourceCell, row_flags};
use crate::theme::{Theme, default_theme};
use crate::mouse::Tracking;
use crate::width::char_width;

/// A transparent background means "the grid clear already painted this".
const DEFAULT_BG: u32 = 0;

/// Decodes standard base64, rejecting anything malformed rather than guessing.
///
/// Written out rather than pulled in: it is twenty lines, it is on the path of data an
/// arbitrary program can write to the tty, and a dependency here would be a dependency
/// in the crate that is deliberately free of them.
fn decode_base64(input: &[u8]) -> Option<String> {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pen {
    fg: u32,
    bg: u32,
    attrs: u16,
    /// Set by SGR 7; swaps fg and bg at write time.
    inverse: bool,
}

impl Pen {
    fn new(theme: &Theme) -> Self {
        Self {
            fg: theme.fg,
            bg: DEFAULT_BG,
            attrs: 0,
            inverse: false,
        }
    }

    fn resolved(self, theme: &Theme) -> (u32, u32) {
        if self.inverse {
            // An inverse cell needs an opaque background, so substitute the theme's.
            let bg = if self.bg == 0 { theme.bg } else { self.bg };
            (bg, self.fg)
        } else {
            (self.fg, self.bg)
        }
    }
}

/// Mutable terminal state, separate from the parser so `vte` can borrow it.
pub struct TermState {
    pub screen: Screen,
    pub theme: Theme,
    ansi: [u32; 16],
    /// Saved primary-screen contents while the alternate screen is active.
    saved_primary: Option<Screen>,
    col: u16,
    row: u16,
    saved_cursor: (u16, u16),
    /// Cursor restored when leaving the alternate screen. Kept separate from DECSC /
    /// DECRC: an application may use ESC 7/8 while the alternate screen is active.
    alternate_cursor: Option<(u16, u16)>,
    /// DECSC/DECRC state belonging to the primary screen while the alternate one has
    /// its own save slot.
    primary_dec_saved: Option<((u16, u16), Pen)>,
    pen: Pen,
    saved_pen: Pen,
    /// DECSTBM scroll region, inclusive.
    scroll_top: u16,
    scroll_bottom: u16,
    /// DECAWM. Deferred wrap: the cursor sits on the last column until one more
    /// character arrives, which is what stops a full-width line from scrolling early.
    wrap_pending: bool,
    autowrap: bool,
    pub cursor_visible: bool,
    /// Which pointer events the child has asked to see. Inactive almost always, and
    /// that is what leaves selection and wheel-scrolling to the terminal.
    pub mouse: Tracking,
    /// The most recent OSC 52 clipboard request, for the shell to act on.
    pub clipboard_request: Option<String>,
    /// The hyperlink OSC 8 last opened, or `None` between links.
    ///
    /// Tracked but not yet stored per cell: that needs an id in `Cell` or a side table
    /// that moves with scrolling the way combining marks do, and without it there is
    /// nothing to hit-test a click against. Parsing it here at least keeps the sequence
    /// from being mistaken for text.
    pub link: Option<String>,
    pub bracketed_paste: bool,
    /// DECCKM: cursor keys use SS3 instead of CSI while set.
    pub application_cursor: bool,
    pub title: String,
    title_revision: u64,
    semantic: SemanticTracker,
    /// Absolute logical line represented by visible row zero on the primary screen.
    viewport_line: u64,
    pub bell: bool,
    now_ms: u32,
}

impl TermState {
    pub fn new(cols: u16, rows: u16) -> Self {
        Self::with_theme(cols, rows, default_theme())
    }

    pub fn with_theme(cols: u16, rows: u16, theme: Theme) -> Self {
        Self {
            screen: Screen::new(cols.max(1), rows.max(1), theme.fg),
            theme,
            ansi: theme.ansi(),
            saved_primary: None,
            col: 0,
            row: 0,
            saved_cursor: (0, 0),
            alternate_cursor: None,
            primary_dec_saved: None,
            pen: Pen::new(&theme),
            saved_pen: Pen::new(&theme),
            scroll_top: 0,
            scroll_bottom: rows.saturating_sub(1),
            wrap_pending: false,
            autowrap: true,
            cursor_visible: true,
            mouse: Tracking::default(),
            clipboard_request: None,
            link: None,
            bracketed_paste: false,
            application_cursor: false,
            title: String::new(),
            title_revision: 0,
            semantic: SemanticTracker::default(),
            viewport_line: 0,
            bell: false,
            now_ms: 0,
        }
    }

    pub fn cursor(&self) -> (u16, u16) {
        (self.col, self.row)
    }

    fn semantic_point(&self) -> SemanticPoint {
        SemanticPoint {
            line: self.viewport_line + u64::from(self.row),
            col: self.col,
        }
    }

    fn cols(&self) -> u16 {
        self.screen.cols()
    }

    fn rows(&self) -> u16 {
        self.screen.rows()
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let (cols, rows) = (cols.max(1), rows.max(1));

        // Keep the cursor's line. If it would fall outside the shorter grid, scroll the
        // content up by exactly the overflow instead of truncating the bottom.
        let drop_top = (self.row + 1).saturating_sub(rows);

        let primary = self.screen.mode() == ScreenMode::Primary;
        self.screen.resize_dropping(cols, rows, drop_top);
        if primary {
            self.viewport_line = self.viewport_line.saturating_add(u64::from(drop_top));
        }
        if let Some(saved) = &mut self.saved_primary {
            // The alternate screen is re-requested by the application, so it only needs
            // to be the right shape.
            saved.resize(cols, rows);
        }
        self.scroll_top = 0;
        self.scroll_bottom = rows - 1;
        self.col = self.col.min(cols - 1);
        self.row = (self.row - drop_top).min(rows - 1);
        self.wrap_pending = false;
    }

    fn line_feed(&mut self) {
        if self.row == self.scroll_bottom {
            let (top, bottom, bg) = (
                self.scroll_top,
                self.scroll_bottom,
                self.pen.resolved(&self.theme).1,
            );
            self.scroll_up(top, bottom, 1, bg);
        } else if self.row + 1 < self.rows() {
            self.row += 1;
        }
    }

    fn scroll_up(&mut self, top: u16, bottom: u16, count: u16, bg: u32) {
        self.screen.scroll_up(top, bottom, count, bg);
        if self.screen.mode() == ScreenMode::Primary
            && top == 0
            && bottom == self.rows().saturating_sub(1)
        {
            let moved = count.min(bottom.saturating_add(1));
            self.viewport_line = self.viewport_line.saturating_add(u64::from(moved));
        }
    }

    fn reverse_index(&mut self) {
        if self.row == self.scroll_top {
            let (top, bottom, bg) = (
                self.scroll_top,
                self.scroll_bottom,
                self.pen.resolved(&self.theme).1,
            );
            self.screen.scroll_down(top, bottom, 1, bg);
        } else if self.row > 0 {
            self.row -= 1;
        }
    }

    /// Applies the deferred wrap, if one is pending.
    fn flush_wrap(&mut self) {
        if self.wrap_pending {
            self.col = 0;
            self.line_feed();
            self.wrap_pending = false;
        }
    }

    /// Attaches a zero-width character to the cell the cursor last wrote.
    ///
    /// That is the column before the cursor — except with a wrap deferred, where the
    /// cursor is still sitting on the cell it wrote, and except after a double-width
    /// character, where the column before the cursor is a continuation and the mark
    /// belongs on the lead.
    fn add_combining(&mut self, mark: char) {
        let col = if self.wrap_pending {
            self.col
        } else {
            let Some(col) = self.col.checked_sub(1) else {
                return;
            };
            col
        };
        let col = if self
            .screen
            .cell(col, self.row)
            .is_some_and(|cell| cell.is_wide_trail())
        {
            match col.checked_sub(1) {
                Some(lead) => lead,
                None => return,
            }
        } else {
            col
        };
        self.screen.add_combining(col, self.row, mark);
    }

    fn enter_alternate(&mut self) {
        if self.saved_primary.is_some() {
            return;
        }
        let mut fresh = Screen::new(self.cols(), self.rows(), self.theme.fg);
        fresh.set_mode(ScreenMode::Alternate);
        self.saved_primary = Some(std::mem::replace(&mut self.screen, fresh));
        self.alternate_cursor = Some((self.col, self.row));
        self.primary_dec_saved = Some((self.saved_cursor, self.saved_pen));
        self.saved_cursor = (0, 0);
        self.saved_pen = self.pen;
        self.col = 0;
        self.row = 0;
        self.wrap_pending = false;
    }

    fn leave_alternate(&mut self) {
        let Some(mut primary) = self.saved_primary.take() else {
            return;
        };
        primary.mark_all_dirty();
        self.screen = primary;
        (self.col, self.row) = self.alternate_cursor.take().unwrap_or((0, 0));
        if let Some((cursor, pen)) = self.primary_dec_saved.take() {
            self.saved_cursor = cursor;
            self.saved_pen = pen;
        }
        self.col = self.col.min(self.cols().saturating_sub(1));
        self.row = self.row.min(self.rows().saturating_sub(1));
        self.wrap_pending = false;
    }

    fn apply_sgr(&mut self, params: &Params) {
        let mut iter = params.iter();
        if params.is_empty() {
            self.pen = Pen::new(&self.theme);
            return;
        }
        while let Some(p) = iter.next() {
            match p.first().copied().unwrap_or(0) {
                0 => self.pen = Pen::new(&self.theme),
                1 => self.pen.attrs |= flags::BOLD,
                3 => self.pen.attrs |= flags::ITALIC,
                4 => self.pen.attrs |= flags::UNDERLINE,
                7 => self.pen.inverse = true,
                9 => self.pen.attrs |= flags::STRIKE,
                22 => self.pen.attrs &= !flags::BOLD,
                23 => self.pen.attrs &= !flags::ITALIC,
                24 => self.pen.attrs &= !flags::UNDERLINE,
                27 => self.pen.inverse = false,
                29 => self.pen.attrs &= !flags::STRIKE,
                n @ 30..=37 => self.pen.fg = self.ansi[(n - 30) as usize],
                38 => {
                    if let Some(c) = extended_colour(p, &mut iter, &self.theme) {
                        self.pen.fg = c;
                    }
                }
                39 => self.pen.fg = self.theme.fg,
                n @ 40..=47 => self.pen.bg = self.ansi[(n - 40) as usize],
                48 => {
                    if let Some(c) = extended_colour(p, &mut iter, &self.theme) {
                        self.pen.bg = c;
                    }
                }
                49 => self.pen.bg = DEFAULT_BG,
                n @ 90..=97 => self.pen.fg = self.ansi[(n - 90 + 8) as usize],
                n @ 100..=107 => self.pen.bg = self.ansi[(n - 100 + 8) as usize],
                _ => {}
            }
        }
    }
}

/// Reads a 256-colour or 24-bit colour from an SGR 38/48 sequence.
///
/// Both the colon form (`38:2::r:g:b`, all in one parameter) and the legacy semicolon
/// form (`38;2;r;g;b`, spread across parameters) appear in the wild.
fn extended_colour(param: &[u16], iter: &mut vte::ParamsIter<'_>, theme: &Theme) -> Option<u32> {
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
            Some(pack(r.min(255) as u8, g.min(255) as u8, b.min(255) as u8))
        }
        5 => Some(theme.xterm256(next()?.min(255) as u8)),
        _ => None,
    }
}

const fn pack(r: u8, g: u8, b: u8) -> u32 {
    ((r as u32) << 24) | ((g as u32) << 16) | ((b as u32) << 8) | 0xff
}

struct Performer<'a>(&'a mut TermState);

impl Perform for Performer<'_> {
    fn print(&mut self, c: char) {
        let t = &mut *self.0;

        // A combining mark claims no column. Writing one into its own cell is what
        // pushes the remainder of an accented line one column right of where the
        // program that drew it believes it is.
        if char_width(c) == 0 {
            t.add_combining(c);
            return;
        }

        t.flush_wrap();
        let wide = char_width(c) == 2;

        // A double-width character cannot straddle the right margin. Wrap first, or —
        // with autowrap off — refuse it, exactly as the cursor would refuse to advance.
        if wide && t.col + 1 >= t.cols() {
            if !t.autowrap {
                return;
            }
            // Blank the odd column left over, so the row does not keep whatever the
            // shell last drew there.
            let (fg, bg) = t.pen.resolved(&t.theme);
            let (col, row, now) = (t.col, t.row, t.now_ms);
            t.screen.put(col, row, ' ', fg, bg, 0, now);
            t.wrap_pending = true;
            t.flush_wrap();
        }

        let (fg, bg) = t.pen.resolved(&t.theme);
        let (col, row, attrs, now) = (t.col, t.row, t.pen.attrs, t.now_ms);
        if wide {
            t.screen.put_wide(col, row, c, fg, bg, attrs, now);
        } else {
            t.screen.put(col, row, c, fg, bg, attrs, now);
        }

        let advance = if wide { 2 } else { 1 };
        if t.col + advance < t.cols() {
            t.col += advance;
        } else {
            // Defer: the cursor stays put until the next character actually arrives.
            t.col = t.cols().saturating_sub(1);
            t.wrap_pending = t.autowrap;
        }
    }

    fn execute(&mut self, byte: u8) {
        let t = &mut *self.0;
        match byte {
            b'\n' | 0x0b | 0x0c => {
                // A control character cancels deferred autowrap. Flushing it first and
                // then applying LF moved two rows after an exactly full line.
                t.wrap_pending = false;
                t.line_feed();
            }
            b'\r' => {
                t.col = 0;
                t.wrap_pending = false;
            }
            0x08 => {
                if t.wrap_pending {
                    t.wrap_pending = false;
                } else if t.col > 0 {
                    t.col -= 1;
                }
            }
            b'\t' => {
                t.wrap_pending = false;
                let next = ((u32::from(t.col) / 8) + 1) * 8;
                t.col = (next.min(u32::from(t.cols().saturating_sub(1)))) as u16;
            }
            0x07 => t.bell = true,
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], _ignore: bool, action: char) {
        let t = &mut *self.0;
        let arg = |n: usize, default: u16| -> u16 {
            params
                .iter()
                .nth(n)
                .and_then(|p| p.first().copied())
                .filter(|&v| v != 0)
                .unwrap_or(default)
        };
        let private = intermediates.first() == Some(&b'?');
        let bg = t.pen.resolved(&t.theme).1;

        match action {
            'A' => {
                t.row = t.row.saturating_sub(arg(0, 1));
                t.wrap_pending = false;
            }
            'B' | 'e' => {
                t.row = t
                    .row
                    .saturating_add(arg(0, 1))
                    .min(t.rows().saturating_sub(1));
                t.wrap_pending = false;
            }
            'C' | 'a' => {
                t.col = t
                    .col
                    .saturating_add(arg(0, 1))
                    .min(t.cols().saturating_sub(1));
                t.wrap_pending = false;
            }
            'D' => {
                t.col = t.col.saturating_sub(arg(0, 1));
                t.wrap_pending = false;
            }
            'G' | '`' => {
                t.col = (arg(0, 1) - 1).min(t.cols().saturating_sub(1));
                t.wrap_pending = false;
            }
            'd' => {
                t.row = (arg(0, 1) - 1).min(t.rows().saturating_sub(1));
                t.wrap_pending = false;
            }
            'H' | 'f' => {
                t.row = (arg(0, 1) - 1).min(t.rows().saturating_sub(1));
                t.col = (arg(1, 1) - 1).min(t.cols().saturating_sub(1));
                t.wrap_pending = false;
            }
            'J' => {
                let (cols, rows, row, col) = (t.cols(), t.rows(), t.row, t.col);
                match params
                    .iter()
                    .next()
                    .and_then(|p| p.first().copied())
                    .unwrap_or(0)
                {
                    0 => {
                        t.screen.erase_cells(row, col, cols, bg);
                        for r in row + 1..rows {
                            t.screen.erase_cells(r, 0, cols, bg);
                        }
                    }
                    1 => {
                        for r in 0..row {
                            t.screen.erase_cells(r, 0, cols, bg);
                        }
                        t.screen.erase_cells(row, 0, col + 1, bg);
                    }
                    2 => {
                        for r in 0..rows {
                            t.screen.erase_cells(r, 0, cols, bg);
                        }
                    }
                    // ED 3 erases scrollback. There is no scrollback model yet, so it
                    // must not destroy the visible display. Unknown modes are ignored.
                    _ => {}
                }
            }
            'K' => {
                let (cols, row, col) = (t.cols(), t.row, t.col);
                match params
                    .iter()
                    .next()
                    .and_then(|p| p.first().copied())
                    .unwrap_or(0)
                {
                    0 => t.screen.erase_cells(row, col, cols, bg),
                    1 => t.screen.erase_cells(row, 0, col + 1, bg),
                    2 => t.screen.erase_cells(row, 0, cols, bg),
                    _ => {}
                }
            }
            'L' => {
                let (top, bottom, row, n) = (t.scroll_top, t.scroll_bottom, t.row, arg(0, 1));
                if row >= top && row <= bottom {
                    t.screen.scroll_down(row, bottom, n, bg);
                }
            }
            'M' => {
                let (top, bottom, row, n) = (t.scroll_top, t.scroll_bottom, t.row, arg(0, 1));
                if row >= top && row <= bottom {
                    t.scroll_up(row, bottom, n, bg);
                }
            }
            'P' => {
                let (row, col, n) = (t.row, t.col, arg(0, 1));
                t.screen.delete_cells(row, col, n, bg);
            }
            '@' => {
                let (row, col, n) = (t.row, t.col, arg(0, 1));
                t.screen.insert_cells(row, col, n, bg);
            }
            'X' => {
                let (row, col, n, cols) = (t.row, t.col, arg(0, 1), t.cols());
                t.screen
                    .erase_cells(row, col, col.saturating_add(n).min(cols), bg);
            }
            'S' => {
                let (top, bottom, n) = (t.scroll_top, t.scroll_bottom, arg(0, 1));
                t.scroll_up(top, bottom, n, bg);
            }
            'T' => {
                let (top, bottom, n) = (t.scroll_top, t.scroll_bottom, arg(0, 1));
                t.screen.scroll_down(top, bottom, n, bg);
            }
            'r' => {
                let rows = t.rows();
                let top = arg(0, 1) - 1;
                let bottom = params
                    .iter()
                    .nth(1)
                    .and_then(|p| p.first().copied())
                    .filter(|&v| v != 0)
                    .map_or(rows - 1, |v| v - 1);
                if top < bottom && bottom < rows {
                    t.scroll_top = top;
                    t.scroll_bottom = bottom;
                    // DECSTBM homes the cursor.
                    t.col = 0;
                    t.row = top;
                }
            }
            'm' => t.apply_sgr(params),
            'h' | 'l' if private => {
                let set = action == 'h';
                for p in params.iter() {
                    match p.first().copied().unwrap_or(0) {
                        1 => t.application_cursor = set,
                        7 => t.autowrap = set,
                        25 => t.cursor_visible = set,
                        2004 => t.bracketed_paste = set,
                        code if t.mouse.set_mode(code, set) => {}
                        1047 | 1049 => {
                            if set {
                                t.enter_alternate();
                            } else {
                                t.leave_alternate();
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, _intermediates: &[u8], _ignore: bool, byte: u8) {
        let t = &mut *self.0;
        match byte {
            b'7' => {
                t.saved_cursor = (t.col, t.row);
                t.saved_pen = t.pen;
            }
            b'8' => {
                (t.col, t.row) = t.saved_cursor;
                t.pen = t.saved_pen;
                t.col = t.col.min(t.cols().saturating_sub(1));
                t.row = t.row.min(t.rows().saturating_sub(1));
            }
            b'M' => t.reverse_index(),
            b'D' => t.line_feed(),
            b'E' => {
                t.col = 0;
                t.line_feed();
            }
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        let t = &mut *self.0;
        let Some(kind) = params.first() else { return };
        match *kind {
            b"0" | b"1" | b"2" => {
                if let Some(title) = params.get(1) {
                    let title = String::from_utf8_lossy(title);
                    if t.title != title {
                        t.title.clear();
                        t.title.push_str(&title);
                        t.title_revision = t.title_revision.wrapping_add(1);
                    }
                }
            }
            b"8" => {
                // `OSC 8 ; params ; uri ST`. The uri is remembered as the pen's link
                // and cleared by an empty one, exactly like an SGR attribute — which is
                // what makes it survive line wraps and scrolling for free.
                let uri = params.get(2).map(|u| String::from_utf8_lossy(u).into_owned());
                t.link = uri.filter(|u| !u.is_empty());
            }
            b"52" => {
                // `OSC 52 ; selection ; base64`. Only a *set* is honoured here; a read
                // (`?`) would let any program that can write to the tty exfiltrate the
                // clipboard, which is why it stays unimplemented rather than gated.
                if let Some(data) = params.get(2)
                    && *data != b"?"
                    && let Some(text) = decode_base64(data)
                {
                    t.clipboard_request = Some(text);
                }
            }
            b"133" => {
                let marker = match params.get(1).copied() {
                    Some(b"A") => b'A',
                    Some(b"B") => b'B',
                    Some(b"C") => b'C',
                    Some(b"D") => b'D',
                    _ => return,
                };
                let status = params
                    .get(2)
                    .and_then(|value| std::str::from_utf8(value).ok())
                    .and_then(|value| value.parse::<i32>().ok());
                let point = t.semantic_point();
                t.semantic.marker(marker, point, t.now_ms, status);
            }
            _ => {}
        }
    }
}

/// A terminal: the parser plus the state it drives.
pub struct Term {
    parser: vte::Parser,
    pub state: TermState,
}

impl Term {
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            parser: vte::Parser::new(),
            state: TermState::new(cols, rows),
        }
    }

    pub fn with_theme(cols: u16, rows: u16, theme: Theme) -> Self {
        Self {
            parser: vte::Parser::new(),
            state: TermState::with_theme(cols, rows, theme),
        }
    }

    /// Feeds bytes from the pty.
    pub fn advance(&mut self, bytes: &[u8], now_ms: u32) {
        self.state.now_ms = now_ms;
        let mut performer = Performer(&mut self.state);
        self.parser.advance(&mut performer, bytes);
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.state.resize(cols, rows);
    }

    pub fn cursor(&self) -> (u16, u16) {
        self.state.cursor()
    }

    pub fn title_revision(&self) -> u64 {
        self.state.title_revision
    }

    pub fn semantic_revision(&self) -> u64 {
        self.state.semantic.revision()
    }

    pub fn semantic_phase(&self) -> SemanticPhase {
        self.state.semantic.phase()
    }

    pub fn command_blocks(&self) -> &VecDeque<CommandBlock> {
        self.state.semantic.blocks()
    }
}

impl GridSource for Term {
    fn cols(&self) -> u16 {
        self.state.screen.cols()
    }

    fn rows(&self) -> u16 {
        self.state.screen.rows()
    }

    fn cell(&self, col: u16, row: u16) -> Option<SourceCell> {
        self.state.screen.cell(col, row)
    }

    fn row_semantic(&self, row: u16) -> RowSemantic {
        if row >= self.rows() || self.state.screen.mode() == ScreenMode::Alternate {
            return RowSemantic::default();
        }
        let line = self.state.viewport_line + u64::from(row);
        let Some(block) = self
            .command_blocks()
            .iter()
            .rev()
            .find(|block| block.prompt_start.line <= line)
        else {
            return RowSemantic::default();
        };
        let cursor = self.state.semantic_point();
        let end = block.finished_at.unwrap_or(cursor);
        if line > end.line {
            return RowSemantic::default();
        }
        // `B` is emitted immediately after the prompt, before the user has entered
        // anything. Treat that zero-length input range as idle so an empty terminal
        // does not show a command gutter beside the prompt.
        if !block.is_complete() && block.output_start.is_none() && block.input_start == Some(cursor)
        {
            return RowSemantic::default();
        }

        let mut flags = 0;
        if line == block.prompt_start.line {
            flags |= row_flags::PROMPT;
        }
        if block.input_start.is_some_and(|start| line >= start.line) {
            flags |= row_flags::INPUT;
        }
        if block.output_start.is_some_and(|start| line >= start.line) {
            flags |= row_flags::OUTPUT;
        }
        if block.is_complete() {
            flags |= row_flags::COMPLETE;
            if block.exit_code.is_some_and(|code| code != 0) {
                flags |= row_flags::FAILED;
            }
        } else if block.output_start.is_some() {
            flags |= row_flags::RUNNING;
        }
        RowSemantic {
            block: block.id,
            flags,
        }
    }
}

#[cfg(test)]
mod osc_and_mouse_tests {
    use super::*;

    fn feed(t: &mut Term, text: &str) {
        t.advance(text.as_bytes(), 1000);
    }

    #[test]
    fn the_three_mouse_modes_are_set_and_cleared_independently() {
        let mut t = Term::new(20, 5);
        assert!(!t.state.mouse.active());

        feed(&mut t, "\x1b[?1000h\x1b[?1006h");
        assert!(t.state.mouse.buttons && t.state.mouse.sgr);
        assert!(!t.state.mouse.drag);

        feed(&mut t, "\x1b[?1002h");
        assert!(t.state.mouse.drag);

        feed(&mut t, "\x1b[?1002l");
        assert!(!t.state.mouse.drag);
        assert!(t.state.mouse.buttons, "1002l must not clear 1000");
        assert!(t.state.mouse.sgr);
    }

    /// The modes arrive in one sequence in practice, and a private-mode list must not
    /// stop at the first parameter it does not recognize.
    #[test]
    fn a_combined_mode_sequence_sets_every_mode_in_it() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "\x1b[?1000;1002;1006h");
        assert!(t.state.mouse.buttons && t.state.mouse.drag && t.state.mouse.sgr);
    }

    #[test]
    fn osc_52_decodes_a_clipboard_write() {
        let mut t = Term::new(20, 5);
        // "hello" in base64.
        feed(&mut t, "\x1b]52;c;aGVsbG8=\x07");
        assert_eq!(t.state.clipboard_request.as_deref(), Some("hello"));
    }

    /// A read request would let anything that can write to the tty exfiltrate the
    /// clipboard, so it is not answered.
    #[test]
    fn osc_52_does_not_answer_a_read_request() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "\x1b]52;c;?\x07");
        assert_eq!(t.state.clipboard_request, None);
    }

    #[test]
    fn osc_52_rejects_payloads_that_are_not_base64() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "\x1b]52;c;not base64!!\x07");
        assert_eq!(t.state.clipboard_request, None);
    }

    #[test]
    fn osc_8_opens_and_closes_a_link_without_printing_it() {
        let mut t = Term::new(40, 5);
        feed(&mut t, "\x1b]8;;https://example.com\x07text\x1b]8;;\x07");

        assert_eq!(t.state.link, None, "the empty uri closes the link");
        let line: String = (0..4)
            .map(|c| t.cell(c, 0).map_or(' ', |x| x.ch))
            .collect();
        assert_eq!(line, "text", "the uri leaked into the grid");
    }

    #[test]
    fn osc_8_remembers_the_uri_while_the_link_is_open() {
        let mut t = Term::new(40, 5);
        feed(&mut t, "\x1b]8;;https://example.com\x07");
        assert_eq!(t.state.link.as_deref(), Some("https://example.com"));
    }
}

#[cfg(test)]
mod unicode_tests {
    use super::*;
    use crate::screen::flags;

    fn feed(t: &mut Term, text: &str) {
        t.advance(text.as_bytes(), 1000);
    }

    /// The shell computes its own cursor arithmetic from the same widths. Disagree and
    /// every CJK line drifts against what the program thinks it drew.
    #[test]
    fn a_cjk_character_advances_the_cursor_by_two_columns() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "中");
        assert_eq!(t.cursor(), (2, 0));

        feed(&mut t, "文");
        assert_eq!(t.cursor(), (4, 0));
        assert_eq!(t.cell(0, 0).unwrap().ch, '中');
        assert_eq!(t.cell(2, 0).unwrap().ch, '文');
    }

    #[test]
    fn the_column_after_a_cjk_character_is_a_continuation() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "中x");
        let trail = t.cell(1, 0).expect("continuation");
        assert!(trail.is_wide_trail());
        assert_eq!(t.cell(2, 0).unwrap().ch, 'x', "the next glyph clears the pair");
    }

    #[test]
    fn mixed_width_text_keeps_ascii_on_its_own_columns() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "a中b");
        assert_eq!(t.cell(0, 0).unwrap().ch, 'a');
        assert_eq!(t.cell(1, 0).unwrap().ch, '中');
        assert!(t.cell(2, 0).unwrap().is_wide_trail());
        assert_eq!(t.cell(3, 0).unwrap().ch, 'b');
        assert_eq!(t.cursor(), (4, 0));
    }

    /// Half a glyph in the last column is worse than a wrap.
    #[test]
    fn a_cjk_character_that_does_not_fit_wraps_whole() {
        let mut t = Term::new(5, 3);
        feed(&mut t, "abcd中");
        assert_eq!(t.cell(4, 0), None, "the odd column is blanked, not half-drawn");
        assert_eq!(t.cell(0, 1).unwrap().ch, '中');
        assert!(t.cell(1, 1).unwrap().is_wide_trail());
        assert_eq!(t.cursor(), (2, 1));
    }

    #[test]
    fn a_full_width_cjk_line_wraps_after_the_last_pair_not_before() {
        let mut t = Term::new(4, 3);
        feed(&mut t, "中文");
        assert_eq!(t.cell(0, 0).unwrap().ch, '中');
        assert_eq!(t.cell(2, 0).unwrap().ch, '文');
        assert_eq!(t.cell(0, 1), None, "wrapped too early");

        feed(&mut t, "x");
        assert_eq!(t.cell(0, 1).unwrap().ch, 'x');
    }

    #[test]
    fn a_combining_mark_attaches_to_the_character_before_the_cursor() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "e\u{0301}");
        assert_eq!(t.cursor(), (1, 0), "a mark must not advance the cursor");

        let cell = t.cell(0, 0).unwrap();
        assert_eq!(cell.ch, 'e');
        assert_eq!(cell.marks[0], '\u{0301}');
        assert_eq!(t.cell(1, 0), None);
    }

    #[test]
    fn a_mark_after_a_cjk_pair_attaches_to_the_lead_not_the_continuation() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "中\u{0301}");
        assert_eq!(t.cell(0, 0).unwrap().marks[0], '\u{0301}');
        assert_eq!(t.cell(1, 0).unwrap().marks[0], '\0');
    }

    #[test]
    fn a_mark_on_the_last_column_attaches_before_the_pending_wrap() {
        let mut t = Term::new(3, 3);
        feed(&mut t, "abc\u{0301}");
        assert_eq!(t.cell(2, 0).unwrap().marks[0], '\u{0301}');
        assert_eq!(t.cell(0, 1), None, "the mark must not trigger the wrap");
    }

    #[test]
    fn a_mark_at_the_start_of_a_line_is_dropped_rather_than_placed() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "\u{0301}x");
        assert_eq!(t.cell(0, 0).unwrap().ch, 'x');
    }

    /// Emoji are outside the BMP: the model must carry the codepoint through intact,
    /// whatever the font can do with it.
    #[test]
    fn an_astral_codepoint_survives_the_parser() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "🚀ok");
        assert_eq!(t.cell(0, 0).unwrap().ch, '🚀');
        assert!(t.cell(1, 0).unwrap().is_wide_trail());
        assert_eq!(t.cell(2, 0).unwrap().ch, 'o');
    }

    #[test]
    fn backspacing_over_a_cjk_pair_lands_on_its_continuation_column() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "中");
        assert_eq!(t.cursor(), (2, 0));
        feed(&mut t, "\u{8}");
        assert_eq!(t.cursor(), (1, 0));
    }

    #[test]
    fn a_narrow_character_over_a_pair_removes_the_whole_pair() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "中\r");
        feed(&mut t, "x");
        assert_eq!(t.cell(0, 0).unwrap().ch, 'x');
        assert_eq!(t.cell(1, 0), None, "the orphaned continuation must be gone");
        assert_eq!(t.cell(0, 0).unwrap().flags & flags::WIDE, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(cols: u16, rows: u16) -> Term {
        Term::new(cols, rows)
    }

    /// The plain text of a row, trailing blanks trimmed.
    fn line(t: &Term, row: u16) -> String {
        let s: String = (0..t.cols())
            .map(|c| t.cell(c, row).map_or(' ', |x| x.ch))
            .collect();
        s.trim_end().to_string()
    }

    fn feed(t: &mut Term, bytes: &str) {
        t.advance(bytes.as_bytes(), 1000);
    }

    #[test]
    fn plain_text_lands_on_the_first_row() {
        let mut t = term(20, 5);
        feed(&mut t, "hello");
        assert_eq!(line(&t, 0), "hello");
        assert_eq!(t.cursor(), (5, 0));
    }

    #[test]
    fn carriage_return_and_line_feed_move_correctly() {
        let mut t = term(20, 5);
        feed(&mut t, "abc\r\ndef");
        assert_eq!(line(&t, 0), "abc");
        assert_eq!(line(&t, 1), "def");
    }

    /// Deferred wrap. Writing exactly `cols` characters must leave the cursor on the
    /// last column, not scroll — otherwise every full-width line eats a blank row.
    #[test]
    fn a_full_width_line_does_not_wrap_until_one_more_character() {
        let mut t = term(5, 3);
        feed(&mut t, "abcde");
        assert_eq!(line(&t, 0), "abcde");
        assert_eq!(line(&t, 1), "", "wrapped too early");
        feed(&mut t, "f");
        assert_eq!(line(&t, 1), "f");
    }

    #[test]
    fn line_feed_after_a_pending_wrap_moves_only_one_row() {
        let mut t = term(5, 4);
        feed(&mut t, "abcde\nX");
        assert_eq!(line(&t, 0), "abcde");
        assert_eq!(line(&t, 1), "    X");
        assert_eq!(
            line(&t, 2),
            "",
            "LF applied both deferred wrap and line feed"
        );
    }

    #[test]
    fn backspace_over_a_pending_wrap_stays_on_the_row() {
        let mut t = term(5, 3);
        feed(&mut t, "abcde\x08X");
        assert_eq!(
            line(&t, 0),
            "abcdX",
            "backspace after a full row misbehaved"
        );
        assert_eq!(line(&t, 1), "");
    }

    #[test]
    fn cursor_addressing_is_one_based() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[3;5HX");
        assert_eq!(t.cell(4, 2).unwrap().ch, 'X');
    }

    #[test]
    fn erase_in_line_clears_the_right_span() {
        let mut t = term(10, 3);
        feed(&mut t, "abcdefghij");
        feed(&mut t, "\x1b[1;4H\x1b[K"); // cursor to col 4, erase to end
        assert_eq!(line(&t, 0), "abc");
    }

    #[test]
    fn erase_in_display_clears_below() {
        let mut t = term(10, 3);
        feed(&mut t, "aaa\r\nbbb\r\nccc");
        feed(&mut t, "\x1b[2;1H\x1b[J");
        assert_eq!(line(&t, 0), "aaa");
        assert_eq!(line(&t, 1), "");
        assert_eq!(line(&t, 2), "");
    }

    #[test]
    fn erase_scrollback_does_not_clear_the_visible_display() {
        let mut t = term(10, 3);
        feed(&mut t, "visible");
        feed(&mut t, "\x1b[3J");
        assert_eq!(line(&t, 0), "visible");
    }

    #[test]
    fn unknown_erase_modes_are_ignored() {
        let mut t = term(10, 3);
        feed(&mut t, "visible");
        feed(&mut t, "\x1b[99J\x1b[99K");
        assert_eq!(line(&t, 0), "visible");
    }

    #[test]
    fn scrolling_at_the_bottom_shifts_content_up() {
        let mut t = term(10, 3);
        feed(&mut t, "one\r\ntwo\r\nthree\r\nfour");
        assert_eq!(line(&t, 0), "two");
        assert_eq!(line(&t, 1), "three");
        assert_eq!(line(&t, 2), "four");
    }

    /// DECSTBM. htop and tmux both depend on a scroll region confining the scroll.
    #[test]
    fn a_scroll_region_confines_scrolling() {
        let mut t = term(10, 5);
        feed(&mut t, "L0\r\nL1\r\nL2\r\nL3\r\nL4");
        // Region rows 2..4 (1-based), i.e. index 1..=3.
        feed(&mut t, "\x1b[2;4r");
        feed(&mut t, "\x1b[4;1H\n"); // at the region bottom, line feed
        assert_eq!(line(&t, 0), "L0", "row outside the region moved");
        assert_eq!(line(&t, 1), "L2");
        assert_eq!(line(&t, 2), "L3");
        assert_eq!(line(&t, 3), "");
        assert_eq!(line(&t, 4), "L4", "row below the region moved");
    }

    #[test]
    fn reverse_index_at_the_top_scrolls_down() {
        let mut t = term(10, 3);
        feed(&mut t, "a\r\nb\r\nc");
        feed(&mut t, "\x1b[1;1H\x1bM");
        assert_eq!(line(&t, 0), "");
        assert_eq!(line(&t, 1), "a");
        assert_eq!(line(&t, 2), "b");
    }

    #[test]
    fn insert_and_delete_characters_shift_the_row() {
        let mut t = term(10, 2);
        feed(&mut t, "abcdef");
        feed(&mut t, "\x1b[1;3H\x1b[2P"); // delete 2 at col 3
        assert_eq!(line(&t, 0), "abef");
        feed(&mut t, "\x1b[1;3H\x1b[2@"); // insert 2 at col 3
        assert_eq!(line(&t, 0), "ab  ef");
    }

    #[test]
    fn sgr_sets_and_resets_colour() {
        let mut t = term(10, 2);
        feed(&mut t, "\x1b[31mR\x1b[0mN");
        assert_eq!(t.cell(0, 0).unwrap().fg, default_theme().ansi()[1]);
        assert_eq!(t.cell(1, 0).unwrap().fg, default_theme().fg);
    }

    #[test]
    fn truecolor_sgr_is_understood_in_both_forms() {
        let mut t = term(10, 2);
        feed(&mut t, "\x1b[38;2;10;20;30mA");
        assert_eq!(t.cell(0, 0).unwrap().fg, pack(10, 20, 30));

        let mut t2 = term(10, 2);
        feed(&mut t2, "\x1b[38:2::40:50:60mB");
        assert_eq!(t2.cell(0, 0).unwrap().fg, pack(40, 50, 60));
    }

    #[test]
    fn out_of_range_sgr_colours_clamp_instead_of_wrapping() {
        let mut t = term(10, 2);
        feed(&mut t, "\x1b[38;2;999;300;256mX");
        assert_eq!(t.cell(0, 0).unwrap().fg, pack(255, 255, 255));
    }

    #[test]
    fn inverse_video_swaps_and_gives_the_background_a_colour() {
        let mut t = term(10, 2);
        feed(&mut t, "\x1b[7mX");
        let c = t.cell(0, 0).unwrap();
        assert_ne!(
            c.bg & 0xff,
            0,
            "inverse cell must have an opaque background"
        );
        assert_eq!(
            c.bg,
            default_theme().fg,
            "background should be the old foreground"
        );
    }

    #[test]
    fn bold_and_underline_reach_the_cell_flags() {
        let mut t = term(10, 2);
        feed(&mut t, "\x1b[1;4mX");
        let c = t.cell(0, 0).unwrap();
        assert_ne!(c.flags & flags::BOLD, 0);
        assert_ne!(c.flags & flags::UNDERLINE, 0);
    }

    #[test]
    fn save_and_restore_cursor_round_trips() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[3;7H\x1b7\x1b[1;1HX\x1b8Y");
        assert_eq!(t.cell(0, 0).unwrap().ch, 'X');
        assert_eq!(t.cell(6, 2).unwrap().ch, 'Y');
    }

    #[test]
    fn alternate_screen_cursor_does_not_clobber_dec_saved_cursor() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[2;3H\x1b7");
        feed(&mut t, "\x1b[4;5H\x1b[?1049h\x1b[1;1H\x1b7\x1b[?1049l");
        assert_eq!(
            t.cursor(),
            (4, 3),
            "alternate-screen cursor was not restored"
        );
        feed(&mut t, "\x1b8X");
        assert_eq!(t.cell(2, 1).unwrap().ch, 'X', "DECRC save was overwritten");
    }

    /// The alternate screen must not leak into the primary one, and coming back must
    /// restore what was there.
    #[test]
    fn the_alternate_screen_is_separate_and_restores() {
        let mut t = term(20, 3);
        feed(&mut t, "primary content");
        feed(&mut t, "\x1b[?1049h");
        assert_eq!(line(&t, 0), "", "alternate screen was not blank");
        feed(&mut t, "alt content");
        assert_eq!(line(&t, 0), "alt content");
        feed(&mut t, "\x1b[?1049l");
        assert_eq!(line(&t, 0), "primary content", "primary was not restored");
    }

    /// Spec §9.7: a redraw in the alternate screen must not scramble the whole screen.
    #[test]
    fn a_redraw_in_the_alternate_screen_does_not_re_animate_unchanged_cells() {
        let mut t = term(20, 3);
        feed(&mut t, "\x1b[?1049h");
        t.advance(b"\x1b[1;1H-- INSERT --", 1000);
        t.advance(b"\x1b[1;1H-- INSERT --", 5000);
        let c = t.cell(0, 0).unwrap();
        assert_eq!(c.birth_ms, 1000, "an identical redraw re-birthed the cell");
        assert_eq!(c.flags & flags::MORPH, 0);
        assert_eq!(c.flags & flags::MORPH_SHORT, 0);
    }

    #[test]
    fn osc_sets_the_window_title() {
        let mut t = term(20, 3);
        feed(&mut t, "\x1b]0;my title\x07");
        assert_eq!(t.state.title, "my title");
    }

    #[test]
    fn osc_133_tracks_command_boundaries_without_rendering_them() {
        let mut t = term(20, 3);
        t.advance(b"\x1b]133;A\x07", 100);
        t.advance(b"$ \x1b]133;B\x1b\\echo hi\r\n", 110);
        t.advance(b"\x1b]133;C\x07hi\r\n", 200);
        t.advance(b"\x1b]133;D;0\x07", 275);

        assert_eq!(line(&t, 0), "$ echo hi");
        assert_eq!(line(&t, 1), "hi");
        let block = t.command_blocks().back().unwrap();
        assert_eq!(block.prompt_start, SemanticPoint { line: 0, col: 0 });
        assert_eq!(block.input_start, Some(SemanticPoint { line: 0, col: 2 }));
        assert_eq!(block.output_start, Some(SemanticPoint { line: 1, col: 0 }));
        assert_eq!(block.exit_code, Some(0));
        assert_eq!(block.duration_ms(), Some(75));
        assert_eq!(t.semantic_phase(), SemanticPhase::Complete);
        assert_eq!(t.semantic_revision(), 4);
    }

    #[test]
    fn an_idle_prompt_does_not_fill_empty_rows_with_command_semantics() {
        let mut t = term(20, 4);
        t.advance(b"\x1b]133;A\x07$ \x1b]133;B\x07", 100);

        for row in 0..4 {
            assert_eq!(t.row_semantic(row), RowSemantic::default());
        }
    }

    #[test]
    fn an_active_command_block_stops_at_the_cursor_line() {
        let mut t = term(20, 4);
        t.advance(b"\x1b]133;A\x07$ \x1b]133;B\x07echo", 100);

        assert_ne!(t.row_semantic(0).block, 0);
        for row in 1..4 {
            assert_eq!(t.row_semantic(row), RowSemantic::default());
        }
    }

    #[test]
    fn osc_133_survives_parser_chunk_boundaries_and_bad_status() {
        let mut t = term(10, 2);
        t.advance(b"\x1b]13", 10);
        t.advance(b"3;A\x1b", 10);
        t.advance(b"\\\x1b]133;D;not-a-number\x07", 20);

        assert_eq!(t.command_blocks().len(), 1);
        assert_eq!(t.command_blocks()[0].exit_code, None);
        assert_eq!(t.cursor(), (0, 0));
        assert_eq!(line(&t, 0), "");
    }

    #[test]
    fn semantic_points_remain_absolute_after_visible_scrolling() {
        let mut t = term(10, 2);
        t.advance(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n", 100);
        t.advance(b"\x1b]133;C\x07out\r\n\x1b]133;D;3\x07", 150);

        let block = t.command_blocks().back().unwrap();
        assert_eq!(block.prompt_start.line, 0);
        assert_eq!(block.output_start.unwrap().line, 1);
        assert_eq!(block.finished_at.unwrap().line, 2);
    }

    #[test]
    fn private_modes_toggle_cursor_and_bracketed_paste() {
        let mut t = term(20, 3);
        assert!(t.state.cursor_visible);
        feed(&mut t, "\x1b[?25l");
        assert!(!t.state.cursor_visible);
        feed(&mut t, "\x1b[?25h");
        assert!(t.state.cursor_visible);

        assert!(!t.state.bracketed_paste);
        feed(&mut t, "\x1b[?2004h");
        assert!(t.state.bracketed_paste);
    }

    #[test]
    fn private_mode_one_toggles_application_cursor_keys() {
        let mut t = term(20, 3);
        assert!(!t.state.application_cursor);
        feed(&mut t, "\x1b[?1h");
        assert!(t.state.application_cursor);
        feed(&mut t, "\x1b[?1l");
        assert!(!t.state.application_cursor);
    }

    #[test]
    fn tabs_advance_to_eight_column_stops() {
        let mut t = term(40, 2);
        feed(&mut t, "a\tb\tc");
        assert_eq!(t.cell(0, 0).unwrap().ch, 'a');
        assert_eq!(t.cell(8, 0).unwrap().ch, 'b');
        assert_eq!(t.cell(16, 0).unwrap().ch, 'c');
    }

    #[test]
    fn a_scroll_keeps_moved_cells_from_re_animating() {
        // Scrolling moves content; it does not change it. Re-birthing on scroll would
        // make every screenful of output morph twice.
        let mut t = term(10, 3);
        t.advance(b"one\r\ntwo\r\nthree", 1000);
        let before = t.cell(0, 1).unwrap().birth_ms;
        t.advance(b"\r\nfour", 9000);
        // "two" moved from row 1 to row 0.
        assert_eq!(line(&t, 0), "two");
        assert_eq!(
            t.cell(0, 0).unwrap().birth_ms,
            before,
            "a scrolled cell was re-birthed"
        );
    }

    #[test]
    fn resize_clamps_the_cursor_into_the_new_grid() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[5;20H");
        t.resize(10, 2);
        let (c, r) = t.cursor();
        assert!(c < 10 && r < 2, "cursor {c},{r} outside the resized grid");
    }

    #[test]
    fn garbage_bytes_do_not_panic() {
        let mut t = term(20, 5);
        // Truncated sequences, invalid UTF-8, huge parameters.
        t.advance(b"\x1b[", 0);
        t.advance(b"\x1b[999999999;999999999H", 0);
        t.advance(&[0xff, 0xfe, 0x00, 0x1b, b'[', b'?'], 0);
        t.advance(b"\x1b]0;unterminated", 0);
        assert!(t.cursor().0 < 20);
    }

    #[test]
    fn maximum_csi_parameters_saturate_without_overflow() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[65535B\x1b[65535C\x1b[65535X");
        assert_eq!(t.cursor(), (19, 4));
    }

    #[test]
    fn tab_at_the_largest_grid_width_does_not_overflow() {
        let mut t = term(u16::MAX, 1);
        feed(&mut t, "\x1b[65535G\t");
        assert_eq!(t.cursor(), (u16::MAX - 1, 0));
    }
}

#[cfg(test)]
mod resize_tests {
    use super::*;

    fn line(t: &Term, row: u16) -> String {
        (0..t.cols())
            .map(|c| t.cell(c, row).map_or(' ', |x| x.ch))
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    /// The user-visible bug: after shrinking the window, the prompt appeared twice.
    ///
    /// Shrinking used to keep rows 0..n and discard the bottom, which threw away the
    /// cursor's line. The shell then redrew its prompt at the clamped row while the old
    /// one was still on screen.
    #[test]
    fn shrinking_keeps_the_cursor_line_and_drops_from_the_top() {
        let mut t = Term::new(20, 6);
        for i in 0..6 {
            t.advance(format!("line{i}\r\n").as_bytes(), 1000);
        }
        // After six lines with scrolling, the cursor is on the last row.
        let (_, row_before) = t.cursor();
        let cursor_line = line(&t, row_before);

        t.resize(20, 3);

        let (_, row_after) = t.cursor();
        assert!(
            row_after < 3,
            "cursor {row_after} outside the shrunken grid"
        );
        assert_eq!(
            line(&t, row_after),
            cursor_line,
            "the cursor's line did not survive the shrink"
        );
    }

    #[test]
    fn shrinking_discards_the_oldest_rows_not_the_newest() {
        let mut t = Term::new(20, 5);
        t.advance(b"aaa\r\nbbb\r\nccc\r\nddd\r\neee", 1000);
        t.resize(20, 2);
        // "eee" is the cursor's line and must remain; "aaa" is the oldest and must go.
        let visible: Vec<String> = (0..2).map(|r| line(&t, r)).collect();
        assert!(
            visible.contains(&"eee".to_string()),
            "newest row lost: {visible:?}"
        );
        assert!(
            !visible.contains(&"aaa".to_string()),
            "oldest row kept: {visible:?}"
        );
    }

    #[test]
    fn growing_keeps_content_anchored_at_the_top() {
        let mut t = Term::new(20, 3);
        t.advance(b"aaa\r\nbbb", 1000);
        t.resize(20, 6);
        assert_eq!(line(&t, 0), "aaa");
        assert_eq!(line(&t, 1), "bbb");
        let (_, row) = t.cursor();
        assert_eq!(row, 1, "cursor moved on grow");
    }

    #[test]
    fn a_cursor_already_inside_the_new_grid_does_not_move() {
        let mut t = Term::new(20, 10);
        t.advance(b"aaa\r\nbbb", 1000);
        let before = t.cursor();
        t.resize(20, 5);
        assert_eq!(t.cursor(), before, "cursor moved when it did not need to");
        assert_eq!(
            line(&t, 0),
            "aaa",
            "content scrolled when it did not need to"
        );
    }
}
