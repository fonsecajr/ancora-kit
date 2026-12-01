//! Minimal Win32 window and monitor primitives.

use core::ffi::c_void;
use std::mem::size_of;

use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HDC, HMONITOR, MONITORINFO,
    MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow, IsZoomed, SetWindowPos,
    ShowWindowAsync, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER,
    SW_MAXIMIZE, SW_RESTORE,
};

use crate::error::{Error, Result};
use crate::geometry::{MonitorInfo, Rect};

/// Framework-agnostic window handle wrapper (`HWND`).
///
/// Accepts raw `isize`, `*mut c_void`, or `windows::Win32::Foundation::HWND` so
/// host apps using `winit`, `eframe`, `tauri`, `slint`, `iced`, or raw Win32 can
/// pass handles without depending on a specific `windows` crate version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowHandle(pub isize);

impl WindowHandle {
    /// Creates a handle from a raw Win32 `HWND` integer value.
    pub const fn from_raw(raw: isize) -> Self {
        Self(raw)
    }

    /// Creates a handle from a raw pointer (`*mut c_void`).
    pub fn from_ptr(ptr: *mut c_void) -> Self {
        Self(ptr as isize)
    }

    /// Returns the raw integer value.
    pub const fn as_raw(self) -> isize {
        self.0
    }

    /// Returns `true` if the handle is zero/null.
    pub const fn is_null(self) -> bool {
        self.0 == 0
    }

    /// Converts this handle into a `windows::Win32::Foundation::HWND`.
    pub const fn as_hwnd(self) -> HWND {
        HWND(self.0 as *mut c_void)
    }

    pub(crate) const fn to_hwnd(self) -> HWND {
        self.as_hwnd()
    }
}

impl From<WindowHandle> for HWND {
    fn from(h: WindowHandle) -> Self {
        h.as_hwnd()
    }
}

impl From<HWND> for WindowHandle {
    fn from(h: HWND) -> Self {
        Self(h.0 as isize)
    }
}

impl From<isize> for WindowHandle {
    fn from(raw: isize) -> Self {
        Self(raw)
    }
}

impl From<*mut c_void> for WindowHandle {
    fn from(ptr: *mut c_void) -> Self {
        Self(ptr as isize)
    }
}

/// Enables Per-Monitor DPI Awareness v2 for the current process so physical
/// pixel coordinates match across mixed-DPI monitors.
///
/// Safe to call multiple times (ignores error if already set by the host framework).
pub fn enable_per_monitor_dpi_v2() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub(crate) fn widestr(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// Returns `true` if `handle` refers to a live Win32 window.
pub fn is_window(handle: impl Into<WindowHandle>) -> bool {
    let h = handle.into();
    !h.is_null() && unsafe { IsWindow(Some(h.to_hwnd())).as_bool() }
}

/// Returns `true` if the window is minimized.
pub fn is_minimized(handle: impl Into<WindowHandle>) -> bool {
    let h = handle.into();
    !h.is_null() && unsafe { IsIconic(h.to_hwnd()).as_bool() }
}

/// Returns `true` if the window is maximized.
pub fn is_maximized(handle: impl Into<WindowHandle>) -> bool {
    let h = handle.into();
    !h.is_null() && unsafe { IsZoomed(h.to_hwnd()).as_bool() }
}

/// Returns the DWM cloak state (`0` = visible on active desktop, `2` = on another virtual desktop).
pub fn cloak_state(handle: impl Into<WindowHandle>) -> u32 {
    let h = handle.into();
    if h.is_null() {
        return 0;
    }
    let mut cloaked: u32 = 0;
    unsafe {
        let _ = DwmGetWindowAttribute(
            h.to_hwnd(),
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        );
    }
    cloaked
}

/// Returns the window's bounding rectangle in physical screen coordinates.
pub fn window_rect(handle: impl Into<WindowHandle>) -> Option<Rect> {
    let h = handle.into();
    if h.is_null() {
        return None;
    }
    let mut r = RECT::default();
    unsafe {
        if GetWindowRect(h.to_hwnd(), &mut r).is_ok() {
            Some(r.into())
        } else {
            None
        }
    }
}

/// Returns the visible DWM extended frame bounds (excluding invisible drop-shadow borders),
/// falling back to [`window_rect`].
pub fn visible_frame_rect(handle: impl Into<WindowHandle>) -> Option<Rect> {
    let h = handle.into();
    if h.is_null() {
        return None;
    }
    let mut r = RECT::default();
    let ok = unsafe {
        DwmGetWindowAttribute(
            h.to_hwnd(),
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut r as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if ok.is_ok() && r.right > r.left && r.bottom > r.top {
        Some(r.into())
    } else {
        window_rect(h)
    }
}

/// Returns the owning process ID of a window (`0` if unknown).
pub fn pid_of(handle: impl Into<WindowHandle>) -> u32 {
    let h = handle.into();
    if h.is_null() {
        return 0;
    }
    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(h.to_hwnd(), Some(&mut pid)) };
    pid
}

/// Returns the current process ID.
pub fn current_pid() -> u32 {
    unsafe { GetCurrentProcessId() }
}

/// Lists all physical monitors with their device names and rectangles.
pub fn monitors() -> Vec<MonitorInfo> {
    monitors_raw()
        .into_iter()
        .map(|(_, info)| info)
        .collect()
}

/// Finds a monitor by its Win32 device name (case-insensitive, e.g. `\\.\DISPLAY1`).
pub fn monitor_by_device(device: &str) -> Option<MonitorInfo> {
    monitors()
        .into_iter()
        .find(|m| m.device.eq_ignore_ascii_case(device))
}

/// Finds the monitor nearest to `handle`.
pub fn monitor_of(handle: impl Into<WindowHandle>) -> Option<MonitorInfo> {
    let h = handle.into();
    if h.is_null() {
        return None;
    }
    let hmon = unsafe { MonitorFromWindow(h.to_hwnd(), MONITOR_DEFAULTTONEAREST) };
    monitors_raw()
        .into_iter()
        .find(|(m, _)| *m == hmon)
        .map(|(_, info)| info)
}

fn monitors_raw() -> Vec<(HMONITOR, MonitorInfo)> {
    let mut out: Vec<(HMONITOR, MonitorInfo)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_mon_proc),
            LPARAM(std::ptr::from_mut(&mut out) as isize),
        );
    }
    out
}

unsafe extern "system" fn enum_mon_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    unsafe {
        let out = &mut *(lparam.0 as *mut Vec<(HMONITOR, MonitorInfo)>);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, (&mut info as *mut MONITORINFOEXW).cast::<MONITORINFO>()).as_bool()
        {
            out.push((
                hmon,
                MonitorInfo {
                    device: widestr(&info.szDevice),
                    rect: info.monitorInfo.rcMonitor.into(),
                },
            ));
        }
        true.into()
    }
}

/// Repositions and resizes a window without changing Z-order, stealing activation,
/// or deadlocking if called from a thread other than the window's owning UI thread.
pub fn set_window_rect(handle: impl Into<WindowHandle>, rect: Rect) -> Result<()> {
    let h = handle.into();
    if !is_window(h) {
        return Err(Error::InvalidWindow);
    }
    unsafe {
        SetWindowPos(
            h.to_hwnd(),
            None,
            rect.left,
            rect.top,
            rect.width(),
            rect.height(),
            SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
        )?;
    }
    Ok(())
}

/// Asynchronously restores a maximized/minimized window (safe across threads).
pub fn restore_window(handle: impl Into<WindowHandle>) {
    let h = handle.into();
    if !h.is_null() {
        unsafe {
            let _ = ShowWindowAsync(h.to_hwnd(), SW_RESTORE);
        }
    }
}

/// Asynchronously maximizes a window (safe across threads).
pub fn maximize_window(handle: impl Into<WindowHandle>) {
    let h = handle.into();
    if !h.is_null() {
        unsafe {
            let _ = ShowWindowAsync(h.to_hwnd(), SW_MAXIMIZE);
        }
    }
}
