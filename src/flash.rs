//! Optional translucent white flash overlay for pin/unpin visual feedback.
//!
//! Creates a click-through, non-activating, topmost layered popup covering the
//! target window's visible DWM frame, fades out via `WM_TIMER`, and self-destructs.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Instant;

use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetStockObject, HBRUSH, WHITE_BRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, KillTimer, LWA_ALPHA, RegisterClassW,
    SW_SHOWNOACTIVATE, SetLayeredWindowAttributes, SetTimer, ShowWindow, WM_NCDESTROY, WM_TIMER,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::geometry::Rect;
use crate::win::{self, WindowHandle};

/// Visual flash pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlashKind {
    /// Window was pinned: single translucent white fade-out (320 ms).
    Anchor,
    /// Window was unpinned: two short white blinks.
    Release,
}

const PEAK_ALPHA: u8 = 150;
const ANCHOR_MS: u64 = 320;
const BLINK_MS: u64 = 130;
const GAP_MS: u64 = 90;
const TIMER_ID: usize = 1;
const FRAME_MS: u32 = 16;

fn alpha_at(kind: FlashKind, elapsed_ms: u64) -> Option<u8> {
    let fade = |t: u64, total: u64| (PEAK_ALPHA as u64 * (total - t) / total) as u8;
    match kind {
        FlashKind::Anchor => (elapsed_ms < ANCHOR_MS).then(|| fade(elapsed_ms, ANCHOR_MS)),
        FlashKind::Release => {
            let second = BLINK_MS + GAP_MS;
            if elapsed_ms < BLINK_MS {
                Some(fade(elapsed_ms, BLINK_MS))
            } else if elapsed_ms < second {
                Some(0)
            } else if elapsed_ms < second + BLINK_MS {
                Some(fade(elapsed_ms - second, BLINK_MS))
            } else {
                None
            }
        }
    }
}

static ACTIVE: LazyLock<Mutex<HashMap<isize, (FlashKind, Instant)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Flashes `handle` if it is currently visible on the active virtual desktop.
///
/// Must be called on a thread that pumps Win32 messages (such as the UI thread
/// or the [`crate::AnchorEngine`] background thread).
pub fn flash_window(handle: impl Into<WindowHandle>, kind: FlashKind) {
    let h = handle.into();
    if !win::is_window(h) || win::is_minimized(h) || win::cloak_state(h) != 0 {
        return;
    }
    if let Some(rect) = win::visible_frame_rect(h) {
        let _ = show_rect(rect, kind);
    }
}

/// Shows a flash overlay over an arbitrary screen rectangle.
pub fn show_rect(rect: Rect, kind: FlashKind) -> Option<WindowHandle> {
    static CLASS: OnceLock<bool> = OnceLock::new();
    let class_name = w!("ANCORA_KIT_FLASH");
    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        let registered = *CLASS.get_or_init(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: hinst.into(),
                lpszClassName: class_name,
                hbrBackground: HBRUSH(GetStockObject(WHITE_BRUSH).0),
                ..Default::default()
            };
            RegisterClassW(&wc) != 0
        });
        if !registered {
            return None;
        }
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            class_name,
            w!(""),
            WS_POPUP,
            rect.left,
            rect.top,
            rect.width(),
            rect.height(),
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .ok()?;
        ACTIVE
            .lock()
            .unwrap()
            .insert(hwnd.0 as isize, (kind, Instant::now()));
        let _ = SetLayeredWindowAttributes(
            hwnd,
            COLORREF(0),
            alpha_at(kind, 0).unwrap_or(0),
            LWA_ALPHA,
        );
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(Some(hwnd), TIMER_ID, FRAME_MS, None);
        Some(WindowHandle::from(hwnd))
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wp.0 == TIMER_ID => {
            let state = ACTIVE.lock().unwrap().get(&(hwnd.0 as isize)).copied();
            let alpha =
                state.and_then(|(kind, start)| alpha_at(kind, start.elapsed().as_millis() as u64));
            unsafe {
                match alpha {
                    Some(a) => {
                        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), a, LWA_ALPHA);
                    }
                    None => {
                        let _ = KillTimer(Some(hwnd), TIMER_ID);
                        let _ = DestroyWindow(hwnd);
                    }
                }
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            ACTIVE.lock().unwrap().remove(&(hwnd.0 as isize));
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GWL_EXSTYLE, GetWindowLongW, IsWindow, MSG, PM_REMOVE, PeekMessageW,
    };

    #[test]
    fn anchor_flash_fades_monotonically_to_none() {
        let start = alpha_at(FlashKind::Anchor, 0).expect("starts visible");
        assert_eq!(start, PEAK_ALPHA);
        let mid = alpha_at(FlashKind::Anchor, ANCHOR_MS / 2).expect("mid visible");
        assert!(mid < start && mid > 0);
        let end = alpha_at(FlashKind::Anchor, ANCHOR_MS - 1).expect("last frame");
        assert!(end < mid);
        assert_eq!(alpha_at(FlashKind::Anchor, ANCHOR_MS), None);
    }

    #[test]
    fn release_flash_blinks_twice() {
        assert_eq!(alpha_at(FlashKind::Release, 0), Some(PEAK_ALPHA));
        assert_eq!(alpha_at(FlashKind::Release, BLINK_MS + GAP_MS / 2), Some(0));
        assert_eq!(alpha_at(FlashKind::Release, BLINK_MS + GAP_MS), Some(PEAK_ALPHA));
        assert_eq!(alpha_at(FlashKind::Release, 2 * BLINK_MS + GAP_MS), None);
    }

    #[test]
    fn flash_popup_has_passthrough_styles_and_self_destructs() {
        let target = Rect::from_xywh(40, 60, 400, 300);
        let handle = show_rect(target, FlashKind::Anchor).expect("flash window created");
        assert_eq!(win::window_rect(handle), Some(target));
        let ex = unsafe { GetWindowLongW(handle.to_hwnd(), GWL_EXSTYLE) } as u32;
        for bit in [
            WS_EX_LAYERED.0,
            WS_EX_TRANSPARENT.0,
            WS_EX_NOACTIVATE.0,
            WS_EX_TOOLWINDOW.0,
            WS_EX_TOPMOST.0,
        ] {
            assert!(ex & bit != 0);
        }
        let start = Instant::now();
        let mut msg = MSG::default();
        while start.elapsed().as_millis() < 900 && unsafe { IsWindow(Some(handle.to_hwnd())) }.as_bool()
        {
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!unsafe { IsWindow(Some(handle.to_hwnd())) }.as_bool());
    }
}
