//! Pure geometry, anchor specification, and pinning policy types.
//!
//! This module has no Win32 side effects and is 100% unit-testable.

use windows::Win32::Foundation::RECT;

/// Physical-pixel rectangle (same coordinate space as Win32 `RECT`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    /// Creates a rectangle from origin and dimensions.
    pub const fn from_xywh(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        }
    }

    pub const fn width(self) -> i32 {
        self.right - self.left
    }

    pub const fn height(self) -> i32 {
        self.bottom - self.top
    }

    /// Returns `true` if all four edges are within `tolerance_px` of `other`.
    pub const fn within_tolerance(self, other: Self, tolerance_px: i32) -> bool {
        (self.left - other.left).abs() <= tolerance_px
            && (self.top - other.top).abs() <= tolerance_px
            && (self.right - other.right).abs() <= tolerance_px
            && (self.bottom - other.bottom).abs() <= tolerance_px
    }
}

impl From<RECT> for Rect {
    fn from(r: RECT) -> Self {
        Self {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }
}

impl From<Rect> for RECT {
    fn from(r: Rect) -> Self {
        RECT {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }
}

/// Physical monitor descriptor (device name + physical bounds).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MonitorInfo {
    /// Win32 monitor device name (e.g. `\\.\DISPLAY1`).
    pub device: String,
    /// Full physical monitor rectangle.
    pub rect: Rect,
}

/// Declarative pin target for a window: monitor-relative geometry + virtual desktop.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Anchor {
    /// Target monitor device name (e.g. `\\.\DISPLAY1`). `None` = window's current monitor.
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub monitor: Option<String>,
    /// X position relative to the monitor's top-left origin (physical px).
    #[cfg_attr(feature = "serde", serde(default))]
    pub x: i32,
    /// Y position relative to the monitor's top-left origin (physical px).
    #[cfg_attr(feature = "serde", serde(default))]
    pub y: i32,
    /// Window width (physical px).
    #[cfg_attr(feature = "serde", serde(default))]
    pub w: i32,
    /// Window height (physical px).
    #[cfg_attr(feature = "serde", serde(default))]
    pub h: i32,
    /// Whether the window should be maximized.
    #[cfg_attr(feature = "serde", serde(default))]
    pub maximized: bool,
    /// Target virtual desktop index (1-based). `None` = do not enforce virtual desktop.
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub desktop: Option<usize>,
    /// Target virtual desktop name (takes priority over `desktop` index when present).
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub desktop_name: Option<String>,
}

impl Anchor {
    /// Creates an anchor from explicit monitor-relative coordinates.
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self {
            monitor: None,
            x,
            y,
            w,
            h,
            maximized: false,
            desktop: None,
            desktop_name: None,
        }
    }

    /// Sets the target monitor device name (e.g. `\\.\DISPLAY1`).
    pub fn on_monitor(mut self, device: impl Into<String>) -> Self {
        self.monitor = Some(device.into());
        self
    }

    /// Sets the target 1-based virtual desktop index.
    pub fn on_desktop(mut self, index: usize) -> Self {
        self.desktop = Some(index);
        self
    }

    /// Sets the target virtual desktop name (takes priority over index).
    pub fn on_desktop_name(mut self, name: impl Into<String>) -> Self {
        let s = name.into();
        self.desktop_name = if s.trim().is_empty() { None } else { Some(s) };
        self
    }

    /// Marks whether the anchored window should be maximized.
    pub fn maximized(mut self, maximized: bool) -> Self {
        self.maximized = maximized;
        self
    }

    /// Builds an [`Anchor`] from a captured window rectangle, its monitor, zoomed state, and optional desktop.
    pub fn from_captured(
        monitor_device: &str,
        monitor_rect: Rect,
        window_rect: Rect,
        zoomed: bool,
        desktop: Option<(usize, String)>,
    ) -> Self {
        let (x, y, w, h) = if zoomed {
            (0, 0, monitor_rect.width(), monitor_rect.height())
        } else {
            (
                window_rect.left - monitor_rect.left,
                window_rect.top - monitor_rect.top,
                window_rect.width(),
                window_rect.height(),
            )
        };
        let (desktop_idx, desktop_name) = match desktop {
            Some((idx, name)) => (
                Some(idx),
                if name.trim().is_empty() { None } else { Some(name) },
            ),
            None => (None, None),
        };
        Self {
            monitor: Some(monitor_device.to_string()),
            x,
            y,
            w,
            h,
            maximized: zoomed,
            desktop: desktop_idx,
            desktop_name,
        }
    }

    /// Computes the absolute physical-pixel rectangle on `monitor_rect`.
    ///
    /// Preserves the exact captured geometry even when borders cross a monitor edge.
    /// If the saved rectangle lies completely outside `monitor_rect`, it is clamped back in.
    pub fn rect_on_monitor(&self, monitor_rect: Rect) -> Rect {
        rect_on_monitor(monitor_rect, self)
    }
}

/// Tuning parameters for how strictly the engine enforces pinned windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PinPolicy {
    /// Allowed pixel drift before restoring window position/size (default: `2`).
    pub tolerance_px: i32,
    /// Minimum milliseconds between consecutive restores on the same window to
    /// prevent fight-loops with apps that reassert their own geometry (default: `600`).
    pub restore_cooldown_ms: u64,
    /// Whether to enforce geometry/desktop while a window is maximized (default: `false`).
    pub organize_maximized: bool,
    /// Switch the active virtual desktop to the target desktop when a window is pinned
    /// and moved to another virtual desktop (default: `true`).
    #[cfg_attr(feature = "serde", serde(default = "default_true"))]
    pub switch_to_desktop: bool,
    /// Number of stabilization re-asserts after initial pin or desktop switch (default: `4`).
    pub stabilize_asserts: u32,
    /// Flash the window white on pin/unpin (requires `flash` feature; default: `false`).
    pub flash_on_change: bool,
}

#[cfg(feature = "serde")]
const fn default_true() -> bool {
    true
}

impl Default for PinPolicy {
    fn default() -> Self {
        Self {
            tolerance_px: 2,
            restore_cooldown_ms: 600,
            organize_maximized: false,
            switch_to_desktop: true,
            stabilize_asserts: 4,
            flash_on_change: false,
        }
    }
}

/// Returns `true` if the active virtual desktop should switch to follow a window
/// being directed to its target desktop.
pub const fn should_switch_to_desktop(follow_on_pin: bool, switch_enabled: bool) -> bool {
    follow_on_pin && switch_enabled
}

/// Computes the target absolute [`Rect`] for `anchor` on `monitor`.
///
/// Preserves borders crossing the monitor edge; recovers windows that would be
/// completely off-screen.
pub fn rect_on_monitor(monitor: Rect, anchor: &Anchor) -> Rect {
    let w = anchor.w.max(120);
    let h = anchor.h.max(60);
    let left = monitor.left + anchor.x;
    let top = monitor.top + anchor.y;
    let captured = Rect::from_xywh(left, top, w, h);

    if captured.left < monitor.right
        && captured.right > monitor.left
        && captured.top < monitor.bottom
        && captured.bottom > monitor.top
    {
        return captured;
    }

    let max_left = monitor.right - w.min(monitor.width());
    let max_top = monitor.bottom - h.min(monitor.height());
    let clamped_left = (monitor.left + anchor.x).clamp(monitor.left, max_left);
    let clamped_top = (monitor.top + anchor.y).clamp(monitor.top, max_top);
    Rect::from_xywh(clamped_left, clamped_top, w, h)
}

/// Returns `true` if geometry/desktop enforcement should run for a window in the given state.
pub const fn can_organize_geometry(
    minimized: bool,
    maximized: bool,
    organize_maximized: bool,
) -> bool {
    !minimized && (!maximized || organize_maximized)
}

/// Returns remaining milliseconds in the anti-war cooldown, or `None` if restore may run now.
pub const fn cooldown_remaining(
    now_ms: u64,
    last_restore_ms: u64,
    cooldown_ms: u64,
) -> Option<u64> {
    let elapsed = now_ms.saturating_sub(last_restore_ms);
    if elapsed < cooldown_ms {
        Some(cooldown_ms - elapsed)
    } else {
        None
    }
}

/// Returns `true` if a DWM cloak bitmask hides a window from tracking.
///
/// Bit 2 (`DWM_CLOAKED_SHELL`) marks windows living on another virtual desktop;
/// those are real windows and remain trackable. Bits 1 (app) and 4 (inherited)
/// hide the window from tracking.
pub const fn cloak_hides_from_tracking(cloak: u32) -> bool {
    const DWM_CLOAKED_SHELL: u32 = 2;
    (cloak & !DWM_CLOAKED_SHELL) != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_on_monitor_preserves_edge_crossing_geometry() {
        let mon = Rect::from_xywh(0, 0, 1920, 1080);
        // Window with subtle DWM invisible border hanging 11px over the bottom edge
        let anchor = Anchor::new(100, 1081 - 400, 800, 400);
        let r = rect_on_monitor(mon, &anchor);
        assert_eq!(r, Rect::from_xywh(100, 681, 800, 400));
    }

    #[test]
    fn rect_on_monitor_recovers_completely_offscreen_window() {
        let mon = Rect::from_xywh(0, 0, 1920, 1080);
        let anchor = Anchor::new(4000, 2000, 800, 600);
        let r = rect_on_monitor(mon, &anchor);
        assert_eq!(r, Rect::from_xywh(1120, 480, 800, 600));
    }

    #[test]
    fn switch_to_desktop_defaults_to_enabled_and_only_runs_on_pin() {
        assert!(PinPolicy::default().switch_to_desktop);
        assert!(should_switch_to_desktop(true, true));
        assert!(!should_switch_to_desktop(true, false));
        assert!(!should_switch_to_desktop(false, true));
        assert!(!should_switch_to_desktop(false, false));
    }

    #[test]
    fn maximized_window_is_skipped_by_default() {
        assert!(!can_organize_geometry(false, true, false));
        assert!(can_organize_geometry(false, true, true));
        assert!(!can_organize_geometry(true, false, true));
        assert!(can_organize_geometry(false, false, false));
    }

    #[test]
    fn cooldown_gates_rapid_restores() {
        assert_eq!(cooldown_remaining(1000, 800, 600), Some(400));
        assert_eq!(cooldown_remaining(1400, 800, 600), None);
        assert_eq!(cooldown_remaining(1500, 800, 600), None);
    }

    #[test]
    fn cloak_keeps_other_virtual_desktop_windows_trackable() {
        assert!(!cloak_hides_from_tracking(0));
        assert!(!cloak_hides_from_tracking(2));
        assert!(cloak_hides_from_tracking(1));
        assert!(cloak_hides_from_tracking(4));
        assert!(cloak_hides_from_tracking(3));
    }

    #[test]
    fn from_captured_computes_relative_coords() {
        let mon = Rect::from_xywh(1920, 0, 1920, 1080);
        let win = Rect::from_xywh(2020, 100, 800, 600);
        let anchor = Anchor::from_captured(
            r"\\.\DISPLAY2",
            mon,
            win,
            false,
            Some((2, "Work".into())),
        );
        assert_eq!(anchor.monitor.as_deref(), Some(r"\\.\DISPLAY2"));
        assert_eq!((anchor.x, anchor.y, anchor.w, anchor.h), (100, 100, 800, 600));
        assert_eq!(anchor.desktop, Some(2));
        assert_eq!(anchor.desktop_name.as_deref(), Some("Work"));
        assert!(!anchor.maximized);
    }
}
