//! Metal rendering for Metalterm.
//!
//! This crate owns the Metal device, buffers, pipelines, and frame graph. It depends on
//! `mt-core` and `mt-atlas`; it must never depend on AppKit — window and input live in
//! `mt-shell`.

pub mod cadence;
pub mod context;
pub mod counters;
pub mod decay;
pub mod detect;
pub mod dirty;
pub mod elements;
pub mod gpu;
pub mod grid;
pub mod hud;
pub mod motion;
pub mod offscreen;
pub mod overlay;
mod path_link;
pub mod rail;
pub mod renderer;
pub mod scroll;
pub mod search;
pub mod settings_store;
pub mod shape;
pub mod substrate;
pub mod tab_layout;
pub mod text;
pub mod tiles;
pub mod uitext;
pub mod variants;

pub use cadence::{Cadence, Pacer, SYNC_TIMEOUT, SyncDecision, SyncGate};
pub use context::{AtlasHandle, GpuContext, Pipelines, SharedAtlas};
pub use decay::{DecayPool, DecayUniforms, Particle};
pub use dirty::{SlotDirty, SlotWork};
pub use gpu::{DRAWABLE_FORMAT, Gpu, GpuError, device_report, metallib_path};
pub use grid::{CellInstance, GridLayout, RowInfo, Uniforms, fx};
pub use hud::{FrameStats, Hud};
pub use motion::{CellMetrics, Clock, Cursor, CursorShape};
pub use mt_core::{Button, MouseEvent, MouseModifiers};
pub use overlay::{Key, KeyOutcome, Kind as OverlayKind, Mods, Overlay, ShellAction};
#[cfg(debug_assertions)]
pub use renderer::InitialSessionSpawnGate;
pub use renderer::{
    HeaderInsets, PendingSession, Present, PromptClickCandidate, Renderer, RendererError,
    ResizeState, SecondaryClickAction, SelectionMove, TabActivity, TabActivitySnapshot, rgb_bytes,
    srgb_to_linear, theme_bg_srgb,
};
pub use scroll::{ScrollAnimator, ScrollPlacement};
pub use search::{Pattern, SearchOptions};
pub use shape::{ShapeInstance, ShapeUniforms};
pub use uitext::{UiGlyphInstance, UiTextUniforms};
pub use variants::{CursorMotion, FeedLift, Keypress};
