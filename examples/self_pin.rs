//! Minimal self-pinning Rust window powered by `ancora-kit`.
//!
//! - Press `P` to toggle pin/unpin on this window (with white flash feedback).
//! - Try dragging or resizing the window while pinned: it snaps right back.
//! - Press `Esc` or close the window to exit.
//!
//! Run with: `cargo run --example self_pin`

use std::sync::OnceLock;

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, PostQuitMessage,
    RegisterClassW, SW_SHOW, SW_SHOWNORMAL, SetForegroundWindow, SetWindowTextW, ShowWindow,
    TranslateMessage, WINDOW_EX_STYLE, WM_DESTROY, WM_KEYDOWN, WNDCLASSW, WS_OVERLAPPEDWINDOW,
    WS_VISIBLE,
};

use ancora_kit::{AnchorEngine, EngineConfig, PinPolicy, PinState, WindowHandle};

static ENGINE: OnceLock<AnchorEngine> = OnceLock::new();

fn main() -> ancora_kit::Result<()> {
    ancora_kit::enable_per_monitor_dpi_v2();

    println!("[self_pin] starting AnchorEngine...");
    let engine = AnchorEngine::start_with(
        EngineConfig::default()
            .with_policy(PinPolicy {
                flash_on_change: true,
                ..PinPolicy::default()
            })
            .with_observer(|ev| println!("[ancora-kit] {ev:?}")),
    )?;
    println!("[self_pin] AnchorEngine ready!");
    let _ = ENGINE.set(engine);

    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let class = w!("ANCORA_KIT_DEMO");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: class,
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as *mut _),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("Ancora-Kit Demo — [UNPINNED] Press P to Pin, Esc to Quit"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            180,
            140,
            640,
            400,
            None,
            None,
            Some(hinst.into()),
            None,
        )?;
        println!("[self_pin] window created: {:?}", hwnd);
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    Ok(())
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_KEYDOWN => {
            const VK_ESCAPE: usize = 0x1B;
            const VK_P: usize = 0x50;
            if wp.0 == VK_ESCAPE {
                unsafe { PostQuitMessage(0) };
                return LRESULT(0);
            }
            if wp.0 == VK_P
                && let Some(engine) = ENGINE.get()
            {
                match engine.toggle(WindowHandle::from(hwnd)) {
                    Ok(PinState::Pinned(anchor)) => {
                        let title: Vec<u16> = format!(
                            "Ancora-Kit Demo — [PINNED {}x{} @ {},{} | Desktop {:?}] Press P to Unpin\0",
                            anchor.w, anchor.h, anchor.x, anchor.y, anchor.desktop
                        )
                        .encode_utf16()
                        .collect();
                        unsafe {
                            let _ = SetWindowTextW(hwnd, windows::core::PCWSTR(title.as_ptr()));
                        }
                    }
                    Ok(PinState::Unpinned) => unsafe {
                        let _ = SetWindowTextW(
                            hwnd,
                            w!("Ancora-Kit Demo — [UNPINNED] Press P to Pin, Esc to Quit"),
                        );
                    },
                    Err(e) => eprintln!("toggle failed: {e}"),
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
