//! Liquid Glass desktop shell: winit window, wgpu compositor, egui chrome.
//!
//! # Modules
//!
//! * [`glass`] — the Liquid Glass material: a wgpu pass that frosts the backdrop
//!   behind a panel, plus the [`glass::GlassSurface`] egui widget that draws the
//!   tint, the 1px specular rim and the inner edge glow on top.
//! * [`shell`] — the layout: glass rail, floating URL pill, split view, Quick
//!   Peek, Zen Mode and the command palette. Pure layout plus a fuzzy matcher, so
//!   it is testable without a window.
//! * [`app`] — the winit application that owns the window, the engine and the
//!   developer tools, and runs the frame loop.
//!
//! The shell never talks to Servo directly: it emits [`shell::ShellAction`]s and
//! [`app::MirageApp`] applies them through [`mirage_core::BrowserEngine`].

pub mod app;
pub mod glass;
pub mod shell;

pub use app::{run, LaunchOptions, MirageApp};
pub use glass::{
    apply_palette, blur_rgba, GlassMaterial, GlassPanel, GlassPipeline, GlassSurface, Palette,
    ADAPTIVE_LIGHT, MIDNIGHT, OBSIDIAN,
};
pub use shell::{
    fuzzy_score, CommandItem, CommandPalette, ExitInfo, ItemKind, RailState, Shell, ShellAction,
    ShellData, ShellOutput, ShellState, SplitLayout, SplitOrientation,
};
