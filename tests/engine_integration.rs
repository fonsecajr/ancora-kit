//! Integration tests exercising `AnchorEngine` against a real Win32 window
//! owned by the current test process (no UAC required).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE,
    PeekMessageW, RegisterClassW, SW_SHOWNOACTIVATE, ShowWindow, WINDOW_EX_STYLE, WNDCLASSW,
    WS_OVERLAPPEDWINDOW,
};

use ancora_kit::{
    Anchor, AnchorEngine, EngineConfig, HookScope, PinEvent, PinPolicy, PinState, Rect,
    WindowHandle, win,
};

unsafe extern "system" fn test_wndproc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn create_test_window(rect: Rect) -> WindowHandle {
    static CLASS_INIT: std::sync::Once = std::sync::Once::new();
    let class = w!("ANCORA_KIT_TEST_WND");
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        CLASS_INIT.call_once(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(test_wndproc),
                hInstance: hinst.into(),
                lpszClassName: class,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
        });
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("ancora-kit-test"),
            WS_OVERLAPPEDWINDOW,
            rect.left,
            rect.top,
            rect.width(),
            rect.height(),
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .expect("create test window");
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        WindowHandle::from(hwnd)
    }
}

fn pump_for(ms: u64) {
    let start = Instant::now();
    let mut msg = MSG::default();
    while start.elapsed() < Duration::from_millis(ms) {
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn engine_pins_captures_enforces_drift_and_unpins_via_guard() {
    let events: Arc<Mutex<Vec<PinEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);

    let engine = AnchorEngine::start_with(
        EngineConfig::default()
            .with_scope(HookScope::CurrentProcess)
            .with_policy(PinPolicy {
                tolerance_px: 2,
                restore_cooldown_ms: 100,
                organize_maximized: false,
                switch_to_desktop: true,
                stabilize_asserts: 1,
                flash_on_change: false,
            })
            .with_observer(move |ev| {
                events_cb.lock().unwrap().push(ev);
            }),
    )
    .expect("start engine");

    let initial = Rect::from_xywh(120, 120, 420, 320);
    let handle = create_test_window(initial);
    pump_for(40);

    // 1. Capture and verify relative anchor
    let captured = engine.capture(handle).expect("capture");
    assert!(captured.monitor.is_some());
    assert!(captured.w >= 400 && captured.h >= 300);

    // 2. Pin to explicit coordinates using RAII PinGuard
    let target_anchor = Anchor::new(160, 140, 440, 340).on_monitor(captured.monitor.clone().unwrap());
    {
        let guard = engine
            .pin_scoped(handle, target_anchor.clone())
            .expect("pin_scoped");
        assert!(engine.is_pinned(handle));
        assert_eq!(engine.anchor_of(handle), Some(target_anchor.clone()));

        pump_for(80);
        let mon = win::monitor_of(handle).unwrap();
        let expected = target_anchor.rect_on_monitor(mon.rect);
        let actual = win::window_rect(handle).unwrap();
        assert!(
            actual.within_tolerance(expected, 4),
            "expected {expected:?}, got {actual:?}"
        );

        // 3. Simulate external drift: move the window away and wait for hook to snap it back
        let drifted = Rect::from_xywh(expected.left + 120, expected.top + 80, 440, 340);
        win::set_window_rect(handle, drifted).unwrap();
        pump_for(280);

        let restored = win::window_rect(handle).unwrap();
        assert!(
            restored.within_tolerance(expected, 4),
            "window did not snap back after drift: expected {expected:?}, got {restored:?}"
        );

        drop(guard);
    }

    // 4. Guard drop must have unpinned the window
    assert!(!engine.is_pinned(handle));

    // 5. Toggle pins then unpins
    let st1 = engine.toggle(handle).expect("toggle on");
    assert!(matches!(st1, PinState::Pinned(_)));
    assert!(engine.is_pinned(handle));

    let st2 = engine.toggle(handle).expect("toggle off");
    assert_eq!(st2, PinState::Unpinned);
    assert!(!engine.is_pinned(handle));

    // 6. Clean up window
    unsafe {
        let _ = DestroyWindow(handle.as_hwnd());
    }
    pump_for(30);

    let recorded = events.lock().unwrap();
    assert!(
        recorded.iter().any(|e| matches!(e, PinEvent::Pinned { .. })),
        "expected Pinned event"
    );
    assert!(
        recorded
            .iter()
            .any(|e| matches!(e, PinEvent::RectRestored { .. })),
        "expected RectRestored event"
    );
    assert!(
        recorded.iter().any(|e| matches!(e, PinEvent::Unpinned { .. })),
        "expected Unpinned event"
    );
}
