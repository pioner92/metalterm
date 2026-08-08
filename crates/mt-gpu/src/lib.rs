//! Metal rendering for Metalterm.
//!
//! This crate owns the Metal device, buffers, pipelines, and frame graph. It depends on
//! `mt-core` and `mt-atlas`; it must never depend on AppKit — window and input live in
//! `mt-shell`.

pub mod cadence;
pub mod counters;
pub mod demo;
pub mod gpu;
pub mod grid;
pub mod hud;
pub mod motion;
pub mod offscreen;
pub mod renderer;
pub mod text;

pub use cadence::{Cadence, Pacer};
pub use gpu::{DRAWABLE_FORMAT, Gpu, GpuError, metallib_path};
pub use grid::{CellInstance, GridLayout, RowInfo, Uniforms, fx};
pub use motion::{Clock, Cursor};
pub use hud::{FrameStats, Hud};
pub use renderer::{Renderer, RendererError, THEME_BG_SRGB, THEME_FG_SRGB, srgb_to_linear};
