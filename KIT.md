# Ancora-Kit — Architecture & Component Contract

This document communicates how **Ancora**'s window-anchoring engine was distilled into **`ancora-kit`**, a minimal, embeddable Rust component kit.

## From Standalone Daemon to Embeddable Kit

| Aspect | Ancora (`ancora.exe`) | Ancora-Kit (`ancora-kit` crate) |
|---|---|---|
| **Role** | External system tray daemon watching other apps | In-process Rust library so any app pins itself |
| **Elevation (UAC)** | Required (cross-process UIPI) | **Not required** for `HookScope::CurrentProcess` |
| **Virtual desktop move** | `IVirtualDesktopManagerInternal` | Documented `IVirtualDesktopManager` first (same-process), internal COM fallback |
| **Global state** | `static Mutex` singletons + `%APPDATA%\Ancora\config.toml` | Zero global singletons; thread-local per-engine runtime + optional `serde` on `Anchor` |
| **Logging** | Writes `%APPDATA%\Ancora\log.txt` | Dependency-free `PinEvent` observer callback (plug in `tracing`, `log`, etc.) |
| **UI / Tray / CLI / Voice** | Built-in | Excluded — host app owns its own UI; optional `flash` feedback feature only |

---

## Threading & Lifecycle Model

`AnchorEngine` runs **two lightweight background threads** and blocks at **0% CPU** when idle:

```text
Host App Thread(s)
  │  engine.pin(...) / capture(...) / toggle(...)   [Send + Sync, Arc-backed]
  ▼
┌─────────────────────────────────────────┐
│  ancora-kit-engine (Win32 Message Pump) │
│  - Hidden HWND_MESSAGE window           │
│  - SetWinEventHook (scoped to PID or 0) │
│  - One-shot WM_TIMER (reanchor & retry) │
│  - Optional flash overlay popup timers  │
│  - Thread-local EngineRuntime state     │
└───────────────────┬─────────────────────┘
                    │ mpsc::Sender<Job> (non-blocking)
                    ▼
┌─────────────────────────────────────────┐
│  ancora-kit-vd (Dedicated STA Thread)   │
│  - CoInitializeEx(APARTMENTTHREADED)    │
│  - VirtualDesktops COM interfaces       │
│  - Cached Vec<DesktopInfo>              │
└─────────────────────────────────────────┘
```

### Clean Teardown (RAII)
When the last clone of `AnchorEngine` is dropped:
1. `WM_SHUTDOWN_ENGINE` is posted to the message-only `HWND`.
2. All `HWINEVENTHOOK` handles are unhooked via `UnhookWinEvent`.
3. Pending timers are killed, the message window is destroyed, and `PostQuitMessage(0)` exits `GetMessageW`.
4. `VdWorker` drops its channel sender, ending the STA thread cleanly and releasing all COM pointers.

---

## Composing Individual Components (Pick Only What You Need)

You do not have to run `AnchorEngine` if you only need part of the kit:

1. **Pure geometry only**: Use `ancora_kit::geometry::{Anchor, Rect, PinPolicy, rect_on_monitor}` — zero COM, zero hooks.
2. **Virtual desktops only**: Use `ancora_kit::VdWorker::start()` (thread-safe) or `ancora_kit::VirtualDesktops::init()` (same-thread STA) to list, switch, create, rename, remove, or move windows across desktops.
3. **Visual flash only**: Use `ancora_kit::flash_window(hwnd, FlashKind::Anchor)` on any thread pumping Win32 messages.
4. **Full engine-ready pinning**: Use `AnchorEngine::start()` + `pin_current` / `pin` / `pin_scoped` / `toggle`.

---

## Core Invariants Preserved from Ancora v0.5

- **Anti-war cooldown (`600 ms`)**: Apps that fight back by resetting their own position cannot trigger an infinite resize loop. If drift occurs during cooldown, a single retry timer is scheduled for `remaining + 30 ms` so the final resting position is always enforced.
- **Stabilization asserts**: Newly pinned windows or windows returning from a desktop switch receive a short burst of decaying one-shot re-asserts (`350 ms`, `500 ms`, `1200 ms`), then fall back to pure event-driven hooks (`0% CPU`).
- **Edge-preserving coordinates**: `rect_on_monitor` preserves exact captured coordinates even when DWM borders slightly overhang a monitor edge; clamping only activates if the saved rectangle is completely off-monitor.
- **Maximized window respect**: When `PinPolicy::organize_maximized` is `false` (default), maximized windows pause automatic geometry and desktop enforcement until restored.
- **Follow to target desktop on pin**: When `PinPolicy::switch_to_desktop` is `true` (default) and a newly pinned window is moved to another virtual desktop, the STA worker switches the active desktop to match and emits `PinEvent::DesktopSwitched`.
- **Pinned-to-all-desktops respect**: Windows pinned across all Windows virtual desktops (`DESKTOP_ID_ALL_WINDOWS` / `DESKTOP_ID_ALL_APPS`) are never forcibly yanked back to a single desktop.
