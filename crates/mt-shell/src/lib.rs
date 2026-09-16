//! AppKit shell: window, view, display link, input.
//!
//! Everything that touches AppKit lives here. `mt-gpu` below it knows about Metal and
//! nothing about windows.

#[cfg(feature = "agent-bridge")]
pub mod agent_bridge;
pub mod app;
mod close;
pub mod diag;
mod keyboard_layout;
pub mod keys;
pub mod menu;
pub mod pasteboard;
mod services;
pub mod settings_ui;
pub mod settings_window;
pub mod split;
mod tab_controller;
mod tab_model;
mod tabbar;
pub mod tabmenu;
pub mod tabwindow;
pub mod updater;
pub mod view;
pub mod window_background;
mod window_placement;
mod window_restore;

pub use app::run;
pub use view::{ResizeSnapshot, TerminalView, current_time};
