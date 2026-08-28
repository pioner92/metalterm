//! Normalized snapshot adapter for pinned `libghostty-vt`.
//!
//! The binding deliberately exposes only the active page list. Consequently this reader
//! observes the active primary or alternate buffer and marks the inactive buffer unsupported;
//! switching screens merely to inspect hidden state would mutate the terminal being measured.

use std::cell::RefCell;
use std::rc::Rc;

use libghostty_vt::build_info;
use libghostty_vt::render::CursorVisualStyle;
use libghostty_vt::screen::{CellSemanticContent, CellWide, RowSemanticPrompt, Screen};
use libghostty_vt::style::{RgbColor, Style, StyleColor, Underline};
use libghostty_vt::terminal::{ClipboardLocation, Mode, Options, Point, PointCoordinate, Terminal};
use libghostty_vt::{Error, RenderState};
use mt_oracle::{
    BlinkStyle, CallbackKind, CellAttributesSnapshot, CellSnapshot, CharsetSnapshot, Color,
    CursorShape, EngineIdentity, HyperlinkSnapshot, InitialConfigurationSnapshot, MarginsSnapshot,
    MetadataEntry, MetadataSnapshot, ModeCoverage, ModeEntry, ModeId, ModeSetSnapshot, Observation,
    ObservationReason, Position, PtyReplyPolicy, ReasonCode, ReplyChannel, RowSnapshot,
    SNAPSHOT_VERSION, SavedCursorSnapshot, SavedStateSnapshot, ScreenBufferSnapshot, ScreenKind,
    ScreensSnapshot, SemanticSnapshot, SnapshotAdapter, TerminalEffect, TerminalReply,
    UnderlineStyle,
};

const ENGINE_NAME: &str = "libghostty-vt";

#[derive(Default)]
struct Captures {
    replies: Vec<TerminalReply>,
    effects: Vec<TerminalEffect>,
    failures: Vec<String>,
}

/// A live Ghostty terminal plus the state needed to read its normalized snapshot.
pub struct GhosttySnapshotReader {
    terminal: Terminal<'static, 'static>,
    render_state: RenderState<'static>,
    captures: Rc<RefCell<Captures>>,
    configuration: InitialConfigurationSnapshot,
}

impl GhosttySnapshotReader {
    /// Construct the library with only geometry, scrollback budget, and capture callbacks.
    /// No VT input is sent and mode 2027 is neither enabled nor disabled here.
    pub fn constructor_default(
        columns: u16,
        rows: u16,
        max_scrollback: usize,
    ) -> Result<Self, Error> {
        let captures = Rc::new(RefCell::new(Captures::default()));
        let mut terminal = Terminal::new(Options {
            cols: columns,
            rows,
            max_scrollback,
        })?;

        terminal.on_pty_write({
            let captures = Rc::clone(&captures);
            move |_terminal, bytes| {
                captures.borrow_mut().replies.push(TerminalReply {
                    channel: ReplyChannel::PrimaryPty,
                    bytes: bytes.to_vec(),
                });
            }
        })?;
        terminal.on_bell({
            let captures = Rc::clone(&captures);
            move |_terminal| captures.borrow_mut().effects.push(TerminalEffect::Bell)
        })?;
        terminal.on_title_changed({
            let captures = Rc::clone(&captures);
            move |terminal| match terminal.title() {
                Ok(title) => captures
                    .borrow_mut()
                    .effects
                    .push(TerminalEffect::Callback {
                        name: "title_changed".to_string(),
                        payload: title.as_bytes().to_vec(),
                    }),
                Err(error) => captures.borrow_mut().failures.push(format!(
                    "title callback could not read Terminal::title: {error}"
                )),
            }
        })?;
        terminal.on_pwd_changed({
            let captures = Rc::clone(&captures);
            move |terminal| match terminal.pwd() {
                Ok(pwd) => captures
                    .borrow_mut()
                    .effects
                    .push(TerminalEffect::Callback {
                        name: "pwd_changed".to_string(),
                        payload: pwd.as_bytes().to_vec(),
                    }),
                Err(error) => captures.borrow_mut().failures.push(format!(
                    "PWD callback could not read Terminal::pwd: {error}"
                )),
            }
        })?;
        terminal.on_clipboard_write({
            let captures = Rc::clone(&captures);
            move |_terminal, write| {
                let selection = clipboard_location(write.location());
                let mut capture = captures.borrow_mut();
                for content in write.contents() {
                    capture.effects.push(TerminalEffect::ClipboardWrite {
                        selection: format!("{selection};mime={}", content.mime),
                        bytes: content.data.as_bytes().to_vec(),
                    });
                }
                Ok(())
            }
        })?;

        let mut render_state = RenderState::new()?;
        let initial_cursor_style = {
            let render = render_state.update(&terminal)?;
            cursor_shape(render.cursor_visual_style())
        };
        let configuration = InitialConfigurationSnapshot {
            rows: Observation::Observed(u32::from(rows)),
            columns: Observation::Observed(u32::from(columns)),
            scrollback_limit: Observation::Observed(
                u64::try_from(max_scrollback).expect("usize fits in u64 on supported targets"),
            ),
            initial_screen: observe_result(
                "Terminal::active_screen at construction",
                terminal.active_screen(),
            )
            .map(screen_kind),
            grapheme_cluster_mode_2027: observe_result(
                "Terminal::mode(2027) at construction",
                terminal.mode(Mode::GRAPHEME_CLUSTER),
            ),
            default_foreground: observe_result(
                "Terminal::default_fg_color",
                terminal.default_fg_color(),
            )
            .map(default_color),
            default_background: observe_result(
                "Terminal::default_bg_color",
                terminal.default_bg_color(),
            )
            .map(default_color),
            default_cursor_color: observe_result(
                "Terminal::default_cursor_color",
                terminal.default_cursor_color(),
            )
            .map(default_color),
            cursor_style: initial_cursor_style,
            pixel_dimensions: unsupported(
                "libghostty-vt 0.2.1 exposes no terminal pixel-dimension getter",
            ),
            cell_dimensions: unsupported(
                "libghostty-vt 0.2.1 exposes no terminal cell-pixel-dimension getter",
            ),
            callbacks: Observation::Observed(vec![
                CallbackKind::Bell,
                CallbackKind::Clipboard,
                CallbackKind::Title,
                CallbackKind::WorkingDirectory,
                CallbackKind::Named("pty_write".to_string()),
            ]),
            pty_reply_policy: Observation::Observed(PtyReplyPolicy::Capture),
        };

        Ok(Self {
            terminal,
            render_state,
            captures,
            configuration,
        })
    }

    pub fn write(&mut self, bytes: &[u8]) {
        self.terminal.vt_write(bytes);
    }

    #[allow(dead_code)]
    pub fn resize(&mut self, columns: u16, rows: u16) -> Result<(), Error> {
        self.terminal.resize(columns, rows, 0, 0)
    }

    pub fn snapshot_now(&mut self) -> SemanticSnapshot {
        let mut snapshot = SemanticSnapshot::unavailable(
            ENGINE_NAME,
            runtime_reason("reader initialization sentinel; every leaf must be replaced"),
        );
        snapshot.schema_version = SNAPSHOT_VERSION;
        snapshot.engine = EngineIdentity {
            name: ENGINE_NAME.to_string(),
            version: observe_result("build_info::version_string", build_info::version_string())
                .map(str::to_string),
            build: observe_result("build_info::build_version", build_info::build_version())
                .map(str::to_string),
        };
        snapshot.configuration = self.configuration.clone();

        let active = observe_result("Terminal::active_screen", self.terminal.active_screen());
        snapshot.screens = match active.as_ref() {
            Observation::Observed(active_screen) => ScreensSnapshot {
                active: active.clone().map(screen_kind),
                primary: self.read_screen_buffer(Screen::Primary, *active_screen),
                alternate: self.read_screen_buffer(Screen::Alternate, *active_screen),
            },
            Observation::Unsupported(reason) => ScreensSnapshot {
                active: Observation::Unsupported(reason.clone()),
                primary: unavailable_buffer(reason.clone()),
                alternate: unavailable_buffer(reason.clone()),
            },
            Observation::Unavailable(reason) => ScreensSnapshot {
                active: Observation::Unavailable(reason.clone()),
                primary: unavailable_buffer(reason.clone()),
                alternate: unavailable_buffer(reason.clone()),
            },
        };

        snapshot.cursor.position = read_position(&self.terminal);
        snapshot.cursor.visible = observe_result(
            "Terminal::is_cursor_visible",
            self.terminal.is_cursor_visible(),
        );
        snapshot.cursor.pending_wrap = observe_result(
            "Terminal::is_cursor_pending_wrap",
            self.terminal.is_cursor_pending_wrap(),
        );
        match self.render_state.update(&self.terminal) {
            Ok(render) => {
                snapshot.cursor.shape = cursor_shape(render.cursor_visual_style());
                snapshot.cursor.blink =
                    observe_result("RenderState::cursor_blinking", render.cursor_blinking());
            }
            Err(error) => {
                let reason = runtime_reason(format!("RenderState::update failed: {error}"));
                snapshot.cursor.shape = Observation::Unavailable(reason.clone());
                snapshot.cursor.blink = Observation::Unavailable(reason);
            }
        }

        snapshot.saved_state = unsupported_saved_state();
        snapshot.margins = MarginsSnapshot {
            vertical: unsupported("libghostty-vt 0.2.1 exposes no vertical-margin reader"),
            horizontal: unsupported("libghostty-vt 0.2.1 exposes no horizontal-margin reader"),
        };
        snapshot.charsets = unsupported_charsets(
            "libghostty-vt 0.2.1 exposes no charset designation, GL/GR, or single-shift reader",
        );
        snapshot.tab_stops =
            unsupported("libghostty-vt 0.2.1 exposes no tab-stop enumeration reader");
        snapshot.modes = self.read_modes();
        snapshot.metadata = self.read_metadata();

        let captures = self.captures.borrow();
        snapshot.replies = Observation::Observed(captures.replies.clone());
        snapshot.effects = if captures.failures.is_empty() {
            Observation::Observed(captures.effects.clone())
        } else {
            Observation::Unavailable(runtime_reason(format!(
                "effect callback capture failed: {}",
                captures.failures.join("; ")
            )))
        };
        snapshot
    }

    fn read_screen_buffer(&self, requested: Screen, active: Screen) -> ScreenBufferSnapshot {
        if requested != active {
            return unsupported_buffer(format!(
                "libghostty-vt 0.2.1 grid_ref reads only the active screen; {requested:?} is inactive"
            ));
        }

        let columns = match self.terminal.cols() {
            Ok(value) => value,
            Err(error) => {
                return unavailable_buffer(runtime_reason(format!(
                    "Terminal::cols failed while reading {requested:?}: {error}"
                )));
            }
        };
        let rows = match self.terminal.rows() {
            Ok(value) => value,
            Err(error) => {
                return unavailable_buffer(runtime_reason(format!(
                    "Terminal::rows failed while reading {requested:?}: {error}"
                )));
            }
        };
        let viewport = read_rows(
            &self.terminal,
            columns,
            u32::from(rows),
            PointKind::Viewport,
        );
        let scrollback = match self.terminal.scrollback_rows() {
            Ok(history_rows) => read_rows(
                &self.terminal,
                columns,
                match u32::try_from(history_rows) {
                    Ok(value) => value,
                    Err(error) => {
                        return ScreenBufferSnapshot {
                            viewport,
                            scrollback: Observation::Unavailable(runtime_reason(format!(
                                "scrollback row count cannot fit schema coordinates: {error}"
                            ))),
                        };
                    }
                },
                PointKind::History,
            ),
            Err(error) => Observation::Unavailable(runtime_reason(format!(
                "Terminal::scrollback_rows failed while reading {requested:?}: {error}"
            ))),
        };
        ScreenBufferSnapshot {
            viewport,
            scrollback,
        }
    }

    fn read_modes(&self) -> ModeSetSnapshot {
        let supported = supported_modes();
        let ids = supported.iter().map(|(_, id)| id.clone()).collect();
        let entries = supported
            .into_iter()
            .map(|(mode, id)| ModeEntry {
                state: observe_result(
                    format!("Terminal::mode({:?} {})", mode.kind(), mode.value()),
                    self.terminal.mode(mode),
                ),
                id,
            })
            .collect();
        ModeSetSnapshot {
            coverage: Observation::Observed(ModeCoverage::Enumerated(ids)),
            entries: Observation::Observed(entries),
        }
    }

    fn read_metadata(&self) -> MetadataSnapshot {
        MetadataSnapshot {
            title: observe_result("Terminal::title", self.terminal.title()).map(empty_as_none),
            icon_title: unsupported(
                "libghostty-vt 0.2.1 exposes title but no separate icon-title reader",
            ),
            cwd: observe_result("Terminal::pwd", self.terminal.pwd()).map(empty_as_none),
            semantic: self.read_semantic_rows(),
            shell_integration: self.read_semantic_cells(),
        }
    }

    fn read_semantic_rows(&self) -> Observation<Vec<MetadataEntry>> {
        let total_rows = match self.terminal.total_rows() {
            Ok(value) => value,
            Err(error) => {
                return Observation::Unavailable(runtime_reason(format!(
                    "Terminal::total_rows failed for row semantic metadata: {error}"
                )));
            }
        };
        let mut entries = Vec::new();
        for y in 0..total_rows {
            let y = match u32::try_from(y) {
                Ok(value) => value,
                Err(error) => {
                    return Observation::Unavailable(runtime_reason(format!(
                        "semantic row coordinate cannot fit u32: {error}"
                    )));
                }
            };
            let row = match self
                .terminal
                .grid_ref(Point::Screen(PointCoordinate { x: 0, y }))
                .and_then(|grid| grid.row())
                .and_then(|row| row.semantic_prompt())
            {
                Ok(value) => value,
                Err(error) => {
                    return Observation::Unavailable(runtime_reason(format!(
                        "row {y} semantic_prompt read failed: {error}"
                    )));
                }
            };
            if row != RowSemanticPrompt::None {
                entries.push(MetadataEntry {
                    key: format!("screen.row.{y}.semantic_prompt"),
                    value: match row {
                        RowSemanticPrompt::None => "none",
                        RowSemanticPrompt::Prompt => "prompt",
                        RowSemanticPrompt::Continuation => "prompt_continuation",
                    }
                    .to_string(),
                });
            }
        }
        Observation::Observed(entries)
    }

    fn read_semantic_cells(&self) -> Observation<Vec<MetadataEntry>> {
        let columns = match self.terminal.cols() {
            Ok(value) => value,
            Err(error) => {
                return Observation::Unavailable(runtime_reason(format!(
                    "Terminal::cols failed for semantic cells: {error}"
                )));
            }
        };
        let total_rows = match self.terminal.total_rows() {
            Ok(value) => value,
            Err(error) => {
                return Observation::Unavailable(runtime_reason(format!(
                    "Terminal::total_rows failed for semantic cells: {error}"
                )));
            }
        };
        let mut entries = Vec::new();
        for y in 0..total_rows {
            let y = match u32::try_from(y) {
                Ok(value) => value,
                Err(error) => {
                    return Observation::Unavailable(runtime_reason(format!(
                        "semantic cell row cannot fit u32: {error}"
                    )));
                }
            };
            for x in 0..columns {
                let semantic = match self
                    .terminal
                    .grid_ref(Point::Screen(PointCoordinate { x, y }))
                    .and_then(|grid| grid.cell())
                    .and_then(|cell| cell.semantic_content())
                {
                    Ok(value) => value,
                    Err(error) => {
                        return Observation::Unavailable(runtime_reason(format!(
                            "cell ({x},{y}) semantic_content read failed: {error}"
                        )));
                    }
                };
                // `Output` is also Ghostty's untouched-cell default, so omitting it would turn
                // an API ambiguity into an apparently complete empty metadata observation.
                entries.push(MetadataEntry {
                    key: format!("screen.cell.{y}.{x}.semantic_content"),
                    value: match semantic {
                        CellSemanticContent::Output => "output",
                        CellSemanticContent::Input => "input",
                        CellSemanticContent::Prompt => "prompt",
                    }
                    .to_string(),
                });
            }
        }
        Observation::Observed(entries)
    }
}

impl SnapshotAdapter for GhosttySnapshotReader {
    fn snapshot(&mut self) -> SemanticSnapshot {
        self.snapshot_now()
    }
}

#[derive(Clone, Copy)]
enum PointKind {
    Viewport,
    History,
}

fn read_rows(
    terminal: &Terminal<'_, '_>,
    columns: u16,
    rows: u32,
    kind: PointKind,
) -> Observation<Vec<RowSnapshot>> {
    let mut out = Vec::with_capacity(rows as usize);
    for y in 0..rows {
        let point = |x| match kind {
            PointKind::Viewport => Point::Viewport(PointCoordinate { x, y }),
            PointKind::History => Point::History(PointCoordinate { x, y }),
        };
        let row_ref = match terminal.grid_ref(point(0)) {
            Ok(value) => value,
            Err(error) => {
                return Observation::Unavailable(runtime_reason(format!(
                    "grid_ref failed for row {y}: {error}"
                )));
            }
        };
        let wrapped = observe_result(
            format!("row {y} is_wrapped"),
            row_ref.row().and_then(|r| r.is_wrapped()),
        );
        let mut cells = Vec::with_capacity(usize::from(columns));
        for x in 0..columns {
            let grid = match terminal.grid_ref(point(x)) {
                Ok(value) => value,
                Err(error) => {
                    return Observation::Unavailable(runtime_reason(format!(
                        "grid_ref failed for cell ({x},{y}): {error}"
                    )));
                }
            };
            cells.push(read_cell(&grid, x, y));
        }
        out.push(RowSnapshot {
            wrapped,
            cells: Observation::Observed(cells),
        });
    }
    Observation::Observed(out)
}

fn read_cell(grid: &libghostty_vt::screen::GridRef<'_>, x: u16, y: u32) -> CellSnapshot {
    let cell = match grid.cell() {
        Ok(value) => value,
        Err(error) => return unavailable_cell(format!("cell ({x},{y}) read failed: {error}")),
    };
    let wide = cell.wide();
    let (width, spacer, continuation) = match wide {
        Ok(CellWide::Narrow) => (observed(1), observed(false), observed(false)),
        Ok(CellWide::Wide) => (observed(2), observed(false), observed(false)),
        Ok(CellWide::SpacerTail) => (observed(0), observed(true), observed(true)),
        Ok(CellWide::SpacerHead) => (observed(0), observed(true), observed(false)),
        Err(error) => {
            let reason = runtime_reason(format!("cell ({x},{y}) Cell::wide failed: {error}"));
            (
                Observation::Unavailable(reason.clone()),
                Observation::Unavailable(reason.clone()),
                Observation::Unavailable(reason),
            )
        }
    };

    CellSnapshot {
        grapheme: read_graphemes(grid, x, y),
        width,
        spacer,
        continuation,
        attributes: match grid.style() {
            Ok(style) => read_attributes(grid, style, x, y),
            Err(error) => {
                unavailable_attributes(format!("cell ({x},{y}) GridRef::style failed: {error}"))
            }
        },
        protected: observe_result(
            format!("cell ({x},{y}) Cell::is_protected"),
            cell.is_protected(),
        ),
    }
}

fn read_graphemes(
    grid: &libghostty_vt::screen::GridRef<'_>,
    x: u16,
    y: u32,
) -> Observation<String> {
    let mut buffer = vec!['\0'; 8];
    loop {
        match grid.graphemes(&mut buffer) {
            Ok(length) => return Observation::Observed(buffer[..length].iter().collect()),
            Err(Error::OutOfSpace { required }) => buffer.resize(required, '\0'),
            Err(error) => {
                return Observation::Unavailable(runtime_reason(format!(
                    "cell ({x},{y}) GridRef::graphemes failed: {error}"
                )));
            }
        }
    }
}

fn read_attributes(
    grid: &libghostty_vt::screen::GridRef<'_>,
    style: Style,
    x: u16,
    y: u32,
) -> CellAttributesSnapshot {
    CellAttributesSnapshot {
        bold: observed(style.bold),
        faint: observed(style.faint),
        italic: observed(style.italic),
        underline: observed(match style.underline {
            Underline::None => UnderlineStyle::None,
            Underline::Single => UnderlineStyle::Single,
            Underline::Double => UnderlineStyle::Double,
            Underline::Curly => UnderlineStyle::Curly,
            Underline::Dotted => UnderlineStyle::Dotted,
            Underline::Dashed => UnderlineStyle::Dashed,
            _ => {
                return unavailable_attributes(format!(
                    "cell ({x},{y}) returned an unknown underline style"
                ));
            }
        }),
        blink: if style.blink {
            unsupported("libghostty-vt Style::blink merges slow and rapid blink into one boolean")
        } else {
            observed(BlinkStyle::None)
        },
        inverse: observed(style.inverse),
        invisible: observed(style.invisible),
        strikethrough: observed(style.strikethrough),
        overline: observed(style.overline),
        foreground: observed(style_color(style.fg_color)),
        background: observed(style_color(style.bg_color)),
        underline_color: observed(style_color(style.underline_color)),
        hyperlink: HyperlinkSnapshot {
            identity: unsupported(
                "libghostty-vt 0.2.1 exposes hyperlink URI but no hyperlink identity",
            ),
            uri: read_hyperlink_uri(grid, x, y),
        },
    }
}

fn read_hyperlink_uri(
    grid: &libghostty_vt::screen::GridRef<'_>,
    x: u16,
    y: u32,
) -> Observation<Option<String>> {
    let mut buffer = vec![0; 64];
    loop {
        match grid.hyperlink_uri(&mut buffer) {
            Ok(0) => return Observation::Observed(None),
            Ok(length) => match std::str::from_utf8(&buffer[..length]) {
                Ok(uri) => return Observation::Observed(Some(uri.to_string())),
                Err(error) => {
                    return Observation::Unavailable(ObservationReason::new(
                        ReasonCode::InvalidData,
                        format!("cell ({x},{y}) hyperlink URI is not UTF-8: {error}"),
                    ));
                }
            },
            Err(Error::OutOfSpace { required }) => buffer.resize(required, 0),
            Err(error) => {
                return Observation::Unavailable(runtime_reason(format!(
                    "cell ({x},{y}) GridRef::hyperlink_uri failed: {error}"
                )));
            }
        }
    }
}

fn read_position(terminal: &Terminal<'_, '_>) -> Observation<Position> {
    match (terminal.cursor_x(), terminal.cursor_y()) {
        (Ok(column), Ok(row)) => observed(Position {
            row: u32::from(row),
            column: u32::from(column),
        }),
        (column, row) => Observation::Unavailable(runtime_reason(format!(
            "cursor position read failed: x={column:?}, y={row:?}"
        ))),
    }
}

fn supported_modes() -> Vec<(Mode, ModeId)> {
    let ansi = |mode: Mode| (mode, ModeId::Ansi(mode.value()));
    let dec = |mode: Mode| (mode, ModeId::DecPrivate(mode.value()));
    vec![
        ansi(Mode::KAM),
        ansi(Mode::INSERT),
        ansi(Mode::SRM),
        ansi(Mode::LINEFEED),
        dec(Mode::DECCKM),
        dec(Mode::_132_COLUMN),
        dec(Mode::SLOW_SCROLL),
        dec(Mode::REVERSE_COLORS),
        dec(Mode::ORIGIN),
        dec(Mode::WRAPAROUND),
        dec(Mode::AUTOREPEAT),
        dec(Mode::X10_MOUSE),
        dec(Mode::CURSOR_BLINKING),
        dec(Mode::CURSOR_VISIBLE),
        dec(Mode::ENABLE_MODE3),
        dec(Mode::REVERSE_WRAP),
        dec(Mode::ALT_SCREEN_LEGACY),
        dec(Mode::KEYPAD_KEYS),
        dec(Mode::LEFT_RIGHT_MARGIN),
        dec(Mode::NORMAL_MOUSE),
        dec(Mode::BUTTON_MOUSE),
        dec(Mode::ANY_MOUSE),
        dec(Mode::FOCUS_EVENT),
        dec(Mode::UTF8_MOUSE),
        dec(Mode::SGR_MOUSE),
        dec(Mode::ALT_SCROLL),
        dec(Mode::URXVT_MOUSE),
        dec(Mode::SGR_PIXELS_MOUSE),
        dec(Mode::NUMLOCK_KEYPAD),
        dec(Mode::ALT_ESC_PREFIX),
        dec(Mode::ALT_SENDS_ESC),
        dec(Mode::REVERSE_WRAP_EXT),
        dec(Mode::ALT_SCREEN),
        dec(Mode::SAVE_CURSOR),
        dec(Mode::ALT_SCREEN_SAVE),
        dec(Mode::BRACKETED_PASTE),
        dec(Mode::SYNC_OUTPUT),
        dec(Mode::GRAPHEME_CLUSTER),
        dec(Mode::COLOR_SCHEME_REPORT),
        dec(Mode::IN_BAND_RESIZE),
    ]
}

fn observe_result<T>(field: impl Into<String>, result: Result<T, Error>) -> Observation<T> {
    match result {
        Ok(value) => Observation::Observed(value),
        Err(error) => {
            Observation::Unavailable(runtime_reason(format!("{} failed: {error}", field.into())))
        }
    }
}

trait ObservationMap<T> {
    fn map<U>(self, f: impl FnOnce(T) -> U) -> Observation<U>;
}

impl<T> ObservationMap<T> for Observation<T> {
    fn map<U>(self, f: impl FnOnce(T) -> U) -> Observation<U> {
        match self {
            Observation::Observed(value) => Observation::Observed(f(value)),
            Observation::Unsupported(reason) => Observation::Unsupported(reason),
            Observation::Unavailable(reason) => Observation::Unavailable(reason),
        }
    }
}

fn observed<T>(value: T) -> Observation<T> {
    Observation::Observed(value)
}

fn unsupported<T>(detail: impl Into<String>) -> Observation<T> {
    Observation::Unsupported(ObservationReason::new(ReasonCode::ReaderApiMissing, detail))
}

fn runtime_reason(detail: impl Into<String>) -> ObservationReason {
    ObservationReason::new(ReasonCode::RuntimeFailure, detail)
}

fn screen_kind(screen: Screen) -> ScreenKind {
    match screen {
        Screen::Primary => ScreenKind::Primary,
        Screen::Alternate => ScreenKind::Alternate,
    }
}

fn cursor_shape(result: Result<CursorVisualStyle, Error>) -> Observation<CursorShape> {
    match result {
        Ok(CursorVisualStyle::Bar) => observed(CursorShape::Bar),
        Ok(CursorVisualStyle::Block) => observed(CursorShape::Block),
        Ok(CursorVisualStyle::Underline) => observed(CursorShape::Underline),
        Ok(CursorVisualStyle::BlockHollow) => {
            unsupported("snapshot schema has no hollow-block cursor shape variant")
        }
        Ok(_) => Observation::Unavailable(ObservationReason::new(
            ReasonCode::InvalidData,
            "libghostty returned an unknown cursor visual style",
        )),
        Err(error) => Observation::Unavailable(runtime_reason(format!(
            "RenderState::cursor_visual_style failed: {error}"
        ))),
    }
}

fn style_color(color: StyleColor) -> Color {
    match color {
        StyleColor::None => Color::Default,
        StyleColor::Palette(index) => Color::Indexed { index: index.0 },
        StyleColor::Rgb(RgbColor { r, g, b }) => Color::Rgb {
            red: r,
            green: g,
            blue: b,
        },
    }
}

fn default_color(color: Option<RgbColor>) -> Color {
    color.map_or(Color::Default, |RgbColor { r, g, b }| Color::Rgb {
        red: r,
        green: g,
        blue: b,
    })
}

fn empty_as_none(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_string())
}

fn clipboard_location(location: ClipboardLocation) -> &'static str {
    match location {
        ClipboardLocation::Standard => "standard",
        ClipboardLocation::Selection => "selection",
        ClipboardLocation::Primary => "primary",
    }
}

fn unsupported_buffer(detail: impl Into<String>) -> ScreenBufferSnapshot {
    let reason = ObservationReason::new(ReasonCode::ReaderApiMissing, detail);
    ScreenBufferSnapshot {
        viewport: Observation::Unsupported(reason.clone()),
        scrollback: Observation::Unsupported(reason),
    }
}

fn unavailable_buffer(reason: ObservationReason) -> ScreenBufferSnapshot {
    ScreenBufferSnapshot {
        viewport: Observation::Unavailable(reason.clone()),
        scrollback: Observation::Unavailable(reason),
    }
}

fn unavailable_cell(detail: impl Into<String>) -> CellSnapshot {
    let reason = runtime_reason(detail);
    CellSnapshot {
        grapheme: Observation::Unavailable(reason.clone()),
        width: Observation::Unavailable(reason.clone()),
        spacer: Observation::Unavailable(reason.clone()),
        continuation: Observation::Unavailable(reason.clone()),
        attributes: unavailable_attributes(reason.detail.clone()),
        protected: Observation::Unavailable(reason),
    }
}

fn unavailable_attributes(detail: impl Into<String>) -> CellAttributesSnapshot {
    let reason = runtime_reason(detail);
    CellAttributesSnapshot {
        bold: Observation::Unavailable(reason.clone()),
        faint: Observation::Unavailable(reason.clone()),
        italic: Observation::Unavailable(reason.clone()),
        underline: Observation::Unavailable(reason.clone()),
        blink: Observation::Unavailable(reason.clone()),
        inverse: Observation::Unavailable(reason.clone()),
        invisible: Observation::Unavailable(reason.clone()),
        strikethrough: Observation::Unavailable(reason.clone()),
        overline: Observation::Unavailable(reason.clone()),
        foreground: Observation::Unavailable(reason.clone()),
        background: Observation::Unavailable(reason.clone()),
        underline_color: Observation::Unavailable(reason.clone()),
        hyperlink: HyperlinkSnapshot {
            identity: Observation::Unavailable(reason.clone()),
            uri: Observation::Unavailable(reason),
        },
    }
}

fn unsupported_attributes(detail: &str) -> CellAttributesSnapshot {
    let reason = ObservationReason::new(ReasonCode::ReaderApiMissing, detail);
    CellAttributesSnapshot {
        bold: Observation::Unsupported(reason.clone()),
        faint: Observation::Unsupported(reason.clone()),
        italic: Observation::Unsupported(reason.clone()),
        underline: Observation::Unsupported(reason.clone()),
        blink: Observation::Unsupported(reason.clone()),
        inverse: Observation::Unsupported(reason.clone()),
        invisible: Observation::Unsupported(reason.clone()),
        strikethrough: Observation::Unsupported(reason.clone()),
        overline: Observation::Unsupported(reason.clone()),
        foreground: Observation::Unsupported(reason.clone()),
        background: Observation::Unsupported(reason.clone()),
        underline_color: Observation::Unsupported(reason.clone()),
        hyperlink: HyperlinkSnapshot {
            identity: Observation::Unsupported(reason.clone()),
            uri: Observation::Unsupported(reason),
        },
    }
}

fn unsupported_charsets(detail: &str) -> CharsetSnapshot {
    CharsetSnapshot {
        g0: unsupported(detail),
        g1: unsupported(detail),
        g2: unsupported(detail),
        g3: unsupported(detail),
        gl: unsupported(detail),
        gr: unsupported(detail),
        single_shift: unsupported(detail),
    }
}

fn unsupported_saved_state() -> SavedStateSnapshot {
    let saved = |screen: &str| SavedCursorSnapshot {
        position: unsupported(format!(
            "libghostty-vt 0.2.1 exposes no saved cursor position for {screen} screen"
        )),
        attributes: unsupported_attributes(
            "libghostty-vt 0.2.1 exposes current pen style but no saved cursor style",
        ),
        origin_mode: unsupported(
            "libghostty-vt 0.2.1 exposes current origin mode but no saved origin mode",
        ),
        pending_wrap: unsupported(
            "libghostty-vt 0.2.1 exposes current pending-wrap but no saved pending-wrap",
        ),
        charsets: unsupported_charsets("libghostty-vt 0.2.1 exposes no saved charset state"),
    };
    SavedStateSnapshot {
        primary: saved("primary"),
        alternate: saved("alternate"),
    }
}
