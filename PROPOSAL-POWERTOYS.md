# Proposal for Microsoft PowerToys: Window Anchor (Virtual Desktop + Exact Geometry Lock)

> Ready-to-submit Feature Request / RFC for `microsoft/PowerToys`.
> Review the text below before opening the issue on GitHub.

---

### Suggested Issue Title

`[New Utility / FancyZones Enhancement] Window Anchor — Pin windows to exact monitor coordinates & Virtual Desktop with 0% idle CPU drift-lock`

### Issue Body

#### Summary of the new feature / enhancement

PowerToys currently offers **FancyZones** (manual snap-to-zone layouts) and **Always On Top** (Z-order pinning), but neither solves a very common Windows 11 multi-desktop workflow:

> **"Keep this specific window anchored to its exact monitor coordinates AND its assigned Windows 11 Virtual Desktop — automatically snapping it back if the app, Windows, or an accidental drag moves it."**

I built a working, minimal, open-source Rust engine (**`ancora-kit`**) that proves this pattern cleanly on Windows 11 (`21H2` through `25H2`) and would love to offer the design, invariants, and reference implementation to the PowerToys team (either as a new PowerToys utility or as an enhancement to FancyZones / Workspaces).

- **Reference engine repository (MIT / Apache-2.0):** https://github.com/fonsecajr/ancora-kit

#### Proposed technical implementation & proven invariants

Instead of polling timers, `ancora-kit` implements a purely event-driven Win32 + COM architecture:

1. **0% idle CPU**: Uses `SetWinEventHook` (`EVENT_OBJECT_LOCATIONCHANGE`, `EVENT_SYSTEM_MOVESIZEEND`, `EVENT_SYSTEM_MINIMIZEEND`, `EVENT_OBJECT_SHOW`, `EVENT_OBJECT_FOCUS`, `EVENT_SYSTEM_FOREGROUND`, `EVENT_OBJECT_DESTROY`) pumped on a hidden `HWND_MESSAGE` thread blocked on `GetMessageW`.
2. **Deadlock-free Virtual Desktops**: Dedicated STA worker thread (`CoInitializeEx(COINIT_APARTMENTTHREADED)`) for shell COM calls, using documented `IVirtualDesktopManager` for fast lookups and same-process moves, with `IVirtualDesktopManagerInternal` / `IApplicationViewCollection` fallback.
3. **Cross-thread UI safety**: Uses `SetWindowPos` with `SWP_ASYNCWINDOWPOS` and `ShowWindowAsync`, preventing cross-thread deadlocks when called from UI threads.
4. **Anti-war cooldown (`600 ms`) + guaranteed retry**: Apps that programmatically reassert their own geometry cannot cause infinite resize loops; if drift happens during cooldown, a single one-shot retry timer enforces the final position once the cooldown expires.
5. **Edge-preserving coordinates**: Preserves exact captured coordinates even when DWM invisible borders cross a monitor edge, clamping only if the saved rectangle falls completely off-monitor.
6. **Respects maximized & pinned-to-all-desktops windows**: Pauses automatic re-anchoring while a window is maximized (opt-in toggle) and respects Windows' native "Show this window on all desktops" GUIDs.
7. **Non-intrusive visual feedback**: Optional click-through, non-activating white flash overlay (`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`) on anchor/release — no focus theft.

#### Scenario when this would be used

- Keeping persistent tools (terminals, browsers named per project, dashboards, chat clients, IDEs) locked to specific monitors and Virtual Desktops across sessions and accidental drags.
- Complementing **PowerToys Workspaces** (which launches apps into positions) by keeping those windows *locked* in place afterward, including across Virtual Desktop switches.
- Giving Windows 11 developers and power users a one-hotkey toggle (`Anchor / Release`) with instant visual confirmation.

#### Open to contribute

The reference crate (`ancora-kit`) is dual-licensed **MIT OR Apache-2.0**, tested on Windows 11 (`24H2`/`25H2`), and includes a live interactive demo (`cargo run --example self_pin`). Happy to collaborate on a C++/WinRT or Rust module integration if the PowerToys team is interested!
