# Ancora-Kit

**Engine-ready, minimal-component Rust kit** that gives any Rust application on Windows 11 the exact window-pinning capabilities of **Ancora**:

- Lock your app's window(s) to a **monitor-relative position/size** and **Windows 11 Virtual Desktop**.
- **Event-driven & 0% idle CPU**: runs on `SetWinEventHook` + `GetMessageW` — no polling loops.
- **No UAC elevation required** when an app pins its own windows (uses documented `IVirtualDesktopManager` for same-process moves, with `IVirtualDesktopManagerInternal` fallback).
- **Battle-tested invariants** from Ancora:
  - Anti-war restore cooldown (`600 ms`) with guaranteed retry after cooldown expires.
  - Stabilization re-asserts after initial pin or desktop switch.
  - Preserves exact captured geometry even across monitor edges (only clamps if completely off-screen).
  - Respects maximized windows by default (`organize_maximized = false`).
  - Automatically switches to the target virtual desktop when a newly pinned window is directed there (`switch_to_desktop = true` by default).
  - Dedicated STA worker thread for shell COM so your UI thread never deadlocks.
- **Framework-agnostic**: accepts raw `HWND` (`isize` / `*mut c_void` / `windows::Win32::Foundation::HWND`), so it drops cleanly into `winit`, `eframe`/`egui`, `tauri`, `slint`, `iced`, or raw Win32.

---

## Minimal Components

| Component | Module | Responsibility |
|---|---|---|
| **Geometry & Policy** | `ancora_kit::geometry` | `Anchor`, `PinPolicy`, `Rect`, `MonitorInfo`, pure edge/cooldown/maximized rules (100% unit-testable). |
| **Win32 Primitives** | `ancora_kit::win` | `WindowHandle`, DPI awareness v2, physical monitor lookup, DWM cloak/frame bounds, `set_window_rect`. |
| **Virtual Desktops** | `ancora_kit::vd` | Runtime-probed Win11 COM layer (`21H2..25H2`), `DesktopId`, `DesktopInfo`, desktop resolve/move/switch/create/rename. |
| **STA COM Worker** | `ancora_kit::vdworker` | Dedicated STA thread + desktop cache so COM never blocks your UI thread. |
| **Pinning Engine** | `ancora_kit::engine` | `AnchorEngine`, `PinGuard` (RAII), `EngineConfig`, `HookScope`, `PinEvent` observer. |
| **Visual Flash** *(optional)* | `ancora_kit::flash` | Click-through, non-activating translucent white flash overlay on pin/unpin (`feature = "flash"`). |

---

## Add to `Cargo.toml`

```toml
[dependencies]
ancora-kit = { path = "../Ancora-Kit" }

# Or minimal core without serde / flash:
# ancora-kit = { path = "../Ancora-Kit", default-features = false }
```

### Cargo Features

- `serde` *(default)*: Derives `Serialize`/`Deserialize` on `Anchor`, `PinPolicy`, `Rect`, `MonitorInfo` so your app can save/load its pin state in TOML/JSON.
- `flash` *(default)*: Enables the translucent white window flash overlay (`flash_window` and `PinPolicy::flash_on_change`).

---

## Quick Start (10 lines)

```rust
use ancora_kit::{AnchorEngine, EngineConfig, PinPolicy, WindowHandle};

fn main() -> ancora_kit::Result<()> {
    // Call once before creating windows so physical px coordinates match on mixed-DPI monitors
    ancora_kit::enable_per_monitor_dpi_v2();

    let engine = AnchorEngine::start_with(
        EngineConfig::default().with_policy(PinPolicy {
            flash_on_change: true,
            ..PinPolicy::default()
        }),
    )?;

    let hwnd: isize = /* your window's HWND */;

    // Capture current monitor + coordinates + virtual desktop and lock it there:
    let anchor = engine.pin_current(WindowHandle::from_raw(hwnd))?;
    println!("Pinned to: {anchor:?}");

    // Toggle pin/unpin at any time (e.g. from a button or shortcut):
    let state = engine.toggle(hwnd)?;
    println!("Now: {state:?}");

    Ok(())
}
```

### Explicit Pin + RAII `PinGuard`

```rust
use ancora_kit::{Anchor, AnchorEngine};

let engine = AnchorEngine::start()?;
let target = Anchor::new(100, 100, 1280, 800)
    .on_monitor(r"\\.\DISPLAY1")
    .on_desktop(2);

// Window stays pinned while `_guard` is alive; unpins automatically on drop.
let _guard = engine.pin_scoped(my_hwnd, target)?;
```

### Using with `winit` / `eframe` / `tauri` (`raw-window-handle`)

Any Rust GUI framework that exposes `raw-window-handle` gives you a `Win32WindowHandle`:

```rust
// Example with raw-window-handle 0.6:
// if let RawWindowHandle::Win32(h) = window.window_handle()?.as_raw() {
//     engine.pin_current(h.hwnd.get())?;
// }
```

---

## Runnable Examples

```powershell
# List all physical monitors and Windows 11 virtual desktops
cargo run --example desktops

# Open a native window: press P to pin/unpin, try dragging it while pinned!
cargo run --example self_pin
```

---

## Testing & Verification

```powershell
cargo test
cargo clippy --all-targets
```

See [KIT.md](KIT.md) for the full architectural blueprint, threading model, and component contract.
