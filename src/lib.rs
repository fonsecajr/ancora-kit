//! # `ancora-kit`
//!
//! Engine-ready minimal component kit for giving **any Rust application on Windows 11**
//! the exact window-pinning capabilities of Ancora:
//!
//! - Pin your own window(s) to a **monitor-relative position/size** and **Windows 11 virtual desktop**
//! - Automatically snap back on drift (move, resize, virtual desktop switch) at **0% idle CPU**
//! - Anti-war cooldown (`600 ms`) + stabilization re-asserts + edge-preserving coordinates
//! - Maximized-window respect (`organize_maximized = false` by default)
//! - Zero UAC elevation required for self-pinning your own process's windows
//! - Optional translucent white flash feedback (`flash` feature) and `serde` persistence (`serde` feature)
//!
//! ## Quick Start
//!
//! ```no_run
//! use ancora_kit::{Anchor, AnchorEngine, WindowHandle};
//!
//! fn pin_my_window(hwnd: isize) -> ancora_kit::Result<()> {
//!     ancora_kit::enable_per_monitor_dpi_v2();
//!     let engine = AnchorEngine::start()?;
//!
//!     // Option A: Capture current position + virtual desktop and lock it there
//!     let anchor = engine.pin_current(hwnd)?;
//!     println!("Pinned to: {anchor:?}");
//!
//!     // Option B: Pin to explicit monitor coordinates and Virtual Desktop #2
//!     let target = Anchor::new(100, 100, 1280, 800).on_desktop(2);
//!     let _guard = engine.pin_scoped(WindowHandle::from_raw(hwnd), target)?;
//!     Ok(())
//! }
//! ```

#![allow(clippy::field_reassign_with_default)]

pub mod engine;
pub mod error;
#[cfg(feature = "flash")]
pub mod flash;
pub mod geometry;
pub mod vd;
pub mod vdworker;
pub mod win;

// Top-level ergonomic re-exports (the "kit" surface)
pub use engine::{AnchorEngine, EngineConfig, HookScope, PinEvent, PinGuard, PinState};
pub use error::{Error, Result};
#[cfg(feature = "flash")]
pub use flash::{FlashKind, flash_window};
pub use geometry::{Anchor, MonitorInfo, PinPolicy, Rect};
pub use vd::{DesktopId, DesktopInfo, VirtualDesktops};
pub use vdworker::VdWorker;
pub use win::{WindowHandle, enable_per_monitor_dpi_v2};
