//! Terminal model: PTY, VT parsing, grid, damage, command blocks, reflow, search.
//!
//! This crate has **no Apple dependencies** by design (spec §3), so its tests run
//! anywhere and run fast. The real `Term` lands at S4; what exists now is the seam it
//! will plug into.

pub mod completion;
pub mod custom_theme;
pub mod editline;
pub mod gitstatus;
pub mod inline;
pub mod latency;
pub mod material;
pub mod mouse;
pub mod pty;
pub mod reflow;
pub mod restoration_surface;
pub mod screen;
pub mod semantic;
pub mod session;
pub mod settings;
mod shell_context;
pub mod source;
pub mod term;
pub mod theme;
pub mod width;

pub use completion::inline_suffix;
pub use custom_theme::{CustomTheme, ThemeFormat};
pub use editline::EditLine;
pub use gitstatus::{GitStatus, GitStatusWatcher};
pub use inline::{
    ClusterStorageError, ClusterTable, ElementId, InlineObject, LinkTable, MAX_LINKS,
    MAX_OBJECT_ROWS, MAX_OBJECTS, ObjectTable,
};
pub use material::Material;
pub use mouse::{Button, MouseEvent, MouseModifiers, Tracking};
pub use pty::{
    Pty, ShellSettings, WinSize, input_dock_expected, set_shell_settings, shell_settings_declared,
};
pub use reflow::ReflowMap;
pub use restoration_surface::RestorationSurface;
pub use screen::{
    CLUSTER_COMPACTION_MIN_DEAD, ClusterCompaction, ClusterId, Deletion, LinkId, NO_CLUSTER,
    NO_LINK, Reflowed, Screen, ScreenMode, SearchPoint, ViewAnchor, ext_flags, flags,
};
pub use semantic::{
    CommandBlock, CommandCompletion, PROMPT_CLICK_LEFT, PROMPT_CLICK_RIGHT, PROMPT_DOCK_CURSOR,
    PROMPT_SELECTION_DELETE, PromptClickPlan, PromptClickTransport, SemanticPhase, SemanticPoint,
};
pub use session::{ChildExit, CloseRisk, PathBase, Session};
pub use settings::{Apply, Field, Section, Settings, Value};
pub use source::{GridSource, RowSemantic, SourceCell, StaticGrid, row_flags, row_object};
pub use term::{CursorShape, Notification, ProgressReport, ProgressState, Term};
pub use theme::{THEMES, Theme, UPDATE_BADGE, default_theme};
pub use width::{char_width, is_combining};
