//! Event-driven pinning runtime (`AnchorEngine`) and RAII [`PinGuard`].
//!
//! Spawns a lightweight Win32 message-pump thread (`0% CPU` when idle, blocked on
//! `GetMessageW`) paired with a dedicated STA [`VdWorker`] for COM virtual desktop
//! calls. Multiple [`AnchorEngine`] instances are fully isolated via thread-local
//! state and clean up all hooks and threads on drop.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EVENT_OBJECT_DESTROY,
    EVENT_OBJECT_FOCUS, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_SHOW, EVENT_SYSTEM_FOREGROUND,
    EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MOVESIZEEND, GetMessageW, HWND_MESSAGE, KillTimer, MSG,
    OBJID_WINDOW, PostMessageW, PostQuitMessage, RegisterClassW, SetTimer, TranslateMessage,
    WINEVENT_OUTOFCONTEXT, WM_APP, WM_TIMER, WNDCLASSW, WINDOW_EX_STYLE, WINDOW_STYLE,
};

use crate::error::{Error, Result};
use crate::geometry::{
    Anchor, PinPolicy, Rect, can_organize_geometry, cooldown_remaining, rect_on_monitor,
    should_switch_to_desktop,
};
use crate::vd::{DesktopId, DesktopInfo, resolve_in_list};
use crate::vdworker::VdWorker;
use crate::win::{self, WindowHandle};

const WM_WAKE_COMMANDS: u32 = WM_APP + 1;
const WM_SHUTDOWN_ENGINE: u32 = WM_APP + 2;

/// Scope of `SetWinEventHook` events monitored by the engine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HookScope {
    /// Monitor only windows belonging to the current Rust process (recommended; no UAC needed).
    #[default]
    CurrentProcess,
    /// Monitor windows belonging to a specific process ID.
    Process(u32),
    /// Monitor all processes on the desktop (like the standalone Ancora daemon).
    SystemWide,
}

impl HookScope {
    fn pid(self) -> u32 {
        match self {
            HookScope::CurrentProcess => win::current_pid(),
            HookScope::Process(pid) => pid,
            HookScope::SystemWide => 0,
        }
    }
}

/// Lifecycle events emitted by [`AnchorEngine`] to an optional observer callback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinEvent {
    Pinned { handle: WindowHandle, anchor: Anchor },
    Unpinned { handle: WindowHandle },
    RectRestored { handle: WindowHandle, target: Rect },
    DesktopRestored { handle: WindowHandle, target: DesktopId },
    DesktopSwitched { handle: WindowHandle, target: DesktopId },
    WindowDestroyed { handle: WindowHandle },
}

/// Result of [`AnchorEngine::toggle`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinState {
    Pinned(Anchor),
    Unpinned,
}

/// Configuration for [`AnchorEngine::start_with`].
pub struct EngineConfig {
    /// Process scope for Win32 event hooks (default: [`HookScope::CurrentProcess`]).
    pub scope: HookScope,
    /// Pin enforcement policy (tolerance, cooldown, maximized handling, flash).
    pub policy: PinPolicy,
    /// Optional observer invoked whenever a window is pinned, unpinned, or restored.
    pub on_event: Option<Arc<dyn Fn(PinEvent) + Send + Sync + 'static>>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            scope: HookScope::CurrentProcess,
            policy: PinPolicy::default(),
            on_event: None,
        }
    }
}

impl EngineConfig {
    pub fn with_scope(mut self, scope: HookScope) -> Self {
        self.scope = scope;
        self
    }

    pub fn with_policy(mut self, policy: PinPolicy) -> Self {
        self.policy = policy;
        self
    }

    pub fn with_observer(
        mut self,
        f: impl Fn(PinEvent) + Send + Sync + 'static,
    ) -> Self {
        self.on_event = Some(Arc::new(f));
        self
    }
}

enum Command {
    Pin {
        handle: WindowHandle,
        anchor: Anchor,
        reply: mpsc::Sender<Result<()>>,
    },
    Unpin {
        handle: WindowHandle,
        reply: mpsc::Sender<Result<()>>,
    },
    Enforce {
        handle: WindowHandle,
        reply: mpsc::Sender<Result<()>>,
    },
    EnforceAll,
    SetPolicy(PinPolicy),
    QueryPolicy(mpsc::Sender<PinPolicy>),
    QueryAnchor(WindowHandle, mpsc::Sender<Option<Anchor>>),
    QueryPinnedHandles(mpsc::Sender<Vec<WindowHandle>>),
}

struct Shared {
    msg_hwnd: isize,
    cmd_tx: mpsc::Sender<Command>,
    vd: Arc<VdWorker>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for Shared {
    fn drop(&mut self) {
        if self.msg_hwnd != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(self.msg_hwnd as *mut _)),
                    WM_SHUTDOWN_ENGINE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
        if let Some(j) = self.join.lock().unwrap().take() {
            let _ = j.join();
        }
    }
}

/// Engine-ready handle for pinning and locking windows to virtual desktops and
/// monitor-relative coordinates.
///
/// Cheap to clone (`Arc`-backed) and `Send + Sync`. When the last clone is dropped,
/// the background message-pump thread and STA virtual desktop worker shut down cleanly.
#[derive(Clone)]
pub struct AnchorEngine {
    inner: Arc<Shared>,
}

impl AnchorEngine {
    /// Starts an engine scoped to the current process with default [`PinPolicy`].
    pub fn start() -> Result<Self> {
        Self::start_with(EngineConfig::default())
    }

    /// Starts an engine with custom [`EngineConfig`].
    pub fn start_with(config: EngineConfig) -> Result<Self> {
        let vd = Arc::new(VdWorker::start()?);
        let vd_bg = Arc::clone(&vd);
        let (cmd_tx, cmd_rx) = mpsc::channel::<Command>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<isize>>();

        let join = std::thread::Builder::new()
            .name("ancora-kit-engine".into())
            .spawn(move || {
                run_engine_thread(config, vd_bg, cmd_rx, ready_tx);
            })
            .map_err(|e| Error::VirtualDesktopUnsupported(e.to_string()))?;

        match ready_rx.recv() {
            Ok(Ok(msg_hwnd)) => Ok(Self {
                inner: Arc::new(Shared {
                    msg_hwnd,
                    cmd_tx,
                    vd,
                    join: Mutex::new(Some(join)),
                }),
            }),
            Ok(Err(e)) => {
                let _ = join.join();
                Err(e)
            }
            Err(_) => {
                let _ = join.join();
                Err(Error::EngineStopped)
            }
        }
    }

    fn send_cmd(&self, cmd: Command) -> Result<()> {
        self.inner
            .cmd_tx
            .send(cmd)
            .map_err(|_| Error::EngineStopped)?;
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.inner.msg_hwnd as *mut _)),
                WM_WAKE_COMMANDS,
                WPARAM(0),
                LPARAM(0),
            );
        }
        Ok(())
    }

    /// Captures the current monitor, monitor-relative geometry, maximized state,
    /// and virtual desktop of `handle` into a portable [`Anchor`].
    pub fn capture(&self, handle: impl Into<WindowHandle>) -> Result<Anchor> {
        let h = handle.into();
        if !win::is_window(h) {
            return Err(Error::InvalidWindow);
        }
        let mon = win::monitor_of(h).ok_or(Error::MonitorNotFound)?;
        let rect = win::window_rect(h).ok_or(Error::InvalidWindow)?;
        let zoomed = win::is_maximized(h);

        let desktop = self.inner.vd.window_desktop_id(h).and_then(|cur_id| {
            let list = self
                .inner
                .vd
                .desktops()
                .unwrap_or_else(|_| self.inner.vd.cached_desktops());
            list.into_iter()
                .find(|d| d.id == cur_id)
                .map(|d| (d.number(), d.name))
        });

        Ok(Anchor::from_captured(
            &mon.device,
            mon.rect,
            rect,
            zoomed,
            desktop,
        ))
    }

    /// Pins `handle` to `anchor` and locks it against position, size, and virtual desktop drift.
    pub fn pin(&self, handle: impl Into<WindowHandle>, anchor: Anchor) -> Result<()> {
        let (tx, rx) = mpsc::channel();
        self.send_cmd(Command::Pin {
            handle: handle.into(),
            anchor,
            reply: tx,
        })?;
        rx.recv().map_err(|_| Error::EngineStopped)?
    }

    /// Captures the current state of `handle` and immediately pins it there.
    pub fn pin_current(&self, handle: impl Into<WindowHandle>) -> Result<Anchor> {
        let h = handle.into();
        let anchor = self.capture(h)?;
        self.pin(h, anchor.clone())?;
        Ok(anchor)
    }

    /// Pins `handle` to `anchor` and returns an RAII [`PinGuard`] that unpins it on drop.
    pub fn pin_scoped(&self, handle: impl Into<WindowHandle>, anchor: Anchor) -> Result<PinGuard> {
        let h = handle.into();
        self.pin(h, anchor)?;
        Ok(PinGuard {
            engine: self.clone(),
            handle: h,
            active: true,
        })
    }

    /// Releases the pin lock on `handle`.
    pub fn unpin(&self, handle: impl Into<WindowHandle>) -> Result<()> {
        let (tx, rx) = mpsc::channel();
        self.send_cmd(Command::Unpin {
            handle: handle.into(),
            reply: tx,
        })?;
        rx.recv().map_err(|_| Error::EngineStopped)?
    }

    /// Toggles pin state: if currently pinned, unpins; otherwise captures and pins in place.
    pub fn toggle(&self, handle: impl Into<WindowHandle>) -> Result<PinState> {
        let h = handle.into();
        if self.is_pinned(h) {
            self.unpin(h)?;
            Ok(PinState::Unpinned)
        } else {
            let anchor = self.pin_current(h)?;
            Ok(PinState::Pinned(anchor))
        }
    }

    /// Returns `true` if `handle` is currently pinned by this engine.
    pub fn is_pinned(&self, handle: impl Into<WindowHandle>) -> bool {
        self.anchor_of(handle).is_some()
    }

    /// Returns the active [`Anchor`] for `handle`, if pinned.
    pub fn anchor_of(&self, handle: impl Into<WindowHandle>) -> Option<Anchor> {
        let (tx, rx) = mpsc::channel();
        self.send_cmd(Command::QueryAnchor(handle.into(), tx)).ok()?;
        rx.recv().ok().flatten()
    }

    /// Lists all currently pinned window handles.
    pub fn pinned_windows(&self) -> Vec<WindowHandle> {
        let (tx, rx) = mpsc::channel();
        if self.send_cmd(Command::QueryPinnedHandles(tx)).is_err() {
            return Vec::new();
        }
        rx.recv().unwrap_or_default()
    }

    /// Immediately re-applies desktop and geometry enforcement for `handle`.
    pub fn enforce(&self, handle: impl Into<WindowHandle>) -> Result<()> {
        let (tx, rx) = mpsc::channel();
        self.send_cmd(Command::Enforce {
            handle: handle.into(),
            reply: tx,
        })?;
        rx.recv().map_err(|_| Error::EngineStopped)?
    }

    /// Re-applies enforcement for all pinned windows.
    pub fn enforce_all(&self) {
        let _ = self.send_cmd(Command::EnforceAll);
    }

    /// Updates the runtime [`PinPolicy`].
    pub fn set_policy(&self, policy: PinPolicy) {
        let _ = self.send_cmd(Command::SetPolicy(policy));
    }

    /// Returns the current [`PinPolicy`].
    pub fn policy(&self) -> PinPolicy {
        let (tx, rx) = mpsc::channel();
        if self.send_cmd(Command::QueryPolicy(tx)).is_err() {
            return PinPolicy::default();
        }
        rx.recv().unwrap_or_default()
    }

    /// Queries the latest list of Windows virtual desktops.
    pub fn desktops(&self) -> Result<Vec<DesktopInfo>> {
        self.inner.vd.desktops()
    }

    /// Returns the cached virtual desktop list without touching COM.
    pub fn cached_desktops(&self) -> Vec<DesktopInfo> {
        self.inner.vd.cached_desktops()
    }

    /// Returns the currently visible virtual desktop ID.
    pub fn current_desktop_id(&self) -> Option<DesktopId> {
        self.inner.vd.current_desktop_id()
    }

    /// Returns the virtual desktop ID of `handle`.
    pub fn window_desktop_id(&self, handle: impl Into<WindowHandle>) -> Option<DesktopId> {
        self.inner.vd.window_desktop_id(handle)
    }

    /// Switches to the 1-based virtual desktop `index`.
    pub fn switch_desktop(&self, index: usize) -> Result<()> {
        self.inner.vd.switch_desktop(index)
    }

    /// Switches to the virtual desktop identified by `target`.
    pub fn switch_desktop_by_id(&self, target: DesktopId) -> Result<()> {
        self.inner.vd.switch_desktop_by_id(target)
    }
}

/// RAII guard returned by [`AnchorEngine::pin_scoped`].
///
/// Automatically unpins the window when dropped, unless [`PinGuard::keep_pinned`] is called.
pub struct PinGuard {
    engine: AnchorEngine,
    handle: WindowHandle,
    active: bool,
}

impl PinGuard {
    /// Returns the guarded window handle.
    pub const fn handle(&self) -> WindowHandle {
        self.handle
    }

    /// Explicitly releases the pin now.
    pub fn unpin(mut self) -> Result<()> {
        if self.active {
            self.active = false;
            self.engine.unpin(self.handle)?;
        }
        Ok(())
    }

    /// Consumes the guard without unpinning the window.
    pub fn keep_pinned(mut self) {
        self.active = false;
    }
}

impl Drop for PinGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = self.engine.unpin(self.handle);
        }
    }
}

// ---------------------------------------------------------------------------
// Engine background thread (message-only HWND + SetWinEventHook + timers)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum TimerKind {
    Reanchor,
    EnforceRetry,
}

struct TrackedWindow {
    anchor: Anchor,
    asserts_left: u32,
    last_restore_ms: u64,
}

struct EngineRuntime {
    msg_hwnd: HWND,
    vd: Arc<VdWorker>,
    cmd_rx: mpsc::Receiver<Command>,
    policy: PinPolicy,
    observer: Option<Arc<dyn Fn(PinEvent) + Send + Sync + 'static>>,
    tracked: HashMap<isize, TrackedWindow>,
    timers: HashMap<usize, (isize, TimerKind)>,
    retry_pending: HashSet<isize>,
    timer_seq: usize,
    hooks: Vec<HWINEVENTHOOK>,
}

thread_local! {
    static RUNTIME: RefCell<Option<EngineRuntime>> = const { RefCell::new(None) };
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl EngineRuntime {
    fn emit(&self, event: PinEvent) {
        if let Some(ref obs) = self.observer {
            obs(event);
        }
    }

    fn schedule(&mut self, hwnd_raw: isize, kind: TimerKind, delay_ms: u32) {
        self.timer_seq = self.timer_seq.wrapping_add(1).max(1);
        let id = self.timer_seq;
        self.timers.insert(id, (hwnd_raw, kind));
        unsafe {
            SetTimer(Some(self.msg_hwnd), id, delay_ms, None);
        }
    }

    fn schedule_retry(&mut self, hwnd_raw: isize, delay_ms: u32) {
        if self.retry_pending.insert(hwnd_raw) {
            self.schedule(hwnd_raw, TimerKind::EnforceRetry, delay_ms);
        }
    }

    fn drain_commands(&mut self) {
        while let Ok(cmd) = self.cmd_rx.try_recv() {
            match cmd {
                Command::Pin {
                    handle,
                    anchor,
                    reply,
                } => {
                    let res = self.cmd_pin(handle, anchor);
                    let _ = reply.send(res);
                }
                Command::Unpin { handle, reply } => {
                    let res = self.cmd_unpin(handle);
                    let _ = reply.send(res);
                }
                Command::Enforce { handle, reply } => {
                    let res = if !self.tracked.contains_key(&handle.as_raw()) {
                        Err(Error::InvalidWindow)
                    } else {
                        self.enforce_both(handle, false, false);
                        Ok(())
                    };
                    let _ = reply.send(res);
                }
                Command::EnforceAll => {
                    let handles: Vec<WindowHandle> = self
                        .tracked
                        .keys()
                        .copied()
                        .map(WindowHandle::from_raw)
                        .collect();
                    for h in handles {
                        self.enforce_both(h, false, false);
                    }
                }
                Command::SetPolicy(policy) => {
                    self.policy = policy;
                }
                Command::QueryPolicy(reply) => {
                    let _ = reply.send(self.policy);
                }
                Command::QueryAnchor(handle, reply) => {
                    let a = self.tracked.get(&handle.as_raw()).map(|t| t.anchor.clone());
                    let _ = reply.send(a);
                }
                Command::QueryPinnedHandles(reply) => {
                    let list = self
                        .tracked
                        .keys()
                        .copied()
                        .map(WindowHandle::from_raw)
                        .collect();
                    let _ = reply.send(list);
                }
            }
        }
    }

    fn cmd_pin(&mut self, handle: WindowHandle, anchor: Anchor) -> Result<()> {
        if !win::is_window(handle) {
            return Err(Error::InvalidWindow);
        }
        let asserts = self.policy.stabilize_asserts;
        self.tracked.insert(
            handle.as_raw(),
            TrackedWindow {
                anchor: anchor.clone(),
                asserts_left: asserts,
                last_restore_ms: 0,
            },
        );
        self.enforce_both(handle, true, true);
        if asserts > 0 {
            self.schedule(handle.as_raw(), TimerKind::Reanchor, 350);
        }
        #[cfg(feature = "flash")]
        if self.policy.flash_on_change {
            crate::flash::flash_window(handle, crate::flash::FlashKind::Anchor);
        }
        self.emit(PinEvent::Pinned { handle, anchor });
        Ok(())
    }

    fn cmd_unpin(&mut self, handle: WindowHandle) -> Result<()> {
        let removed = self.tracked.remove(&handle.as_raw()).is_some();
        self.retry_pending.remove(&handle.as_raw());
        if removed {
            #[cfg(feature = "flash")]
            if self.policy.flash_on_change {
                crate::flash::flash_window(handle, crate::flash::FlashKind::Release);
            }
            self.emit(PinEvent::Unpinned { handle });
        }
        Ok(())
    }

    fn enforce_both(&mut self, handle: WindowHandle, bypass_cooldown: bool, follow_on_pin: bool) {
        self.enforce_desktop(handle, follow_on_pin);
        self.enforce_rect(handle, bypass_cooldown);
    }

    fn enforce_desktop(&mut self, handle: WindowHandle, follow_on_pin: bool) {
        let Some(anchor) = self.tracked.get(&handle.as_raw()).map(|t| t.anchor.clone()) else {
            return;
        };
        if anchor.desktop.is_none() && anchor.desktop_name.is_none() {
            return;
        }
        if !can_organize_geometry(false, win::is_maximized(handle), self.policy.organize_maximized) {
            return;
        }
        let list = self.vd.cached_desktops();
        let Some(target) = resolve_in_list(&list, anchor.desktop_name.as_deref(), anchor.desktop)
        else {
            return;
        };
        match self.vd.window_desktop_id(handle) {
            Some(cur) if cur == target || cur.is_pinned_all_desktops() => {}
            _ => {
                let switch_to = should_switch_to_desktop(
                    follow_on_pin,
                    self.policy.switch_to_desktop,
                );
                self.vd.move_window_and_switch_async(handle, target, switch_to);
                self.schedule(handle.as_raw(), TimerKind::Reanchor, 400);
                self.emit(PinEvent::DesktopRestored { handle, target });
                if switch_to {
                    self.emit(PinEvent::DesktopSwitched { handle, target });
                }
            }
        }
    }

    fn enforce_rect(&mut self, handle: WindowHandle, bypass_cooldown: bool) {
        if !win::is_window(handle) {
            self.tracked.remove(&handle.as_raw());
            return;
        }
        if !can_organize_geometry(
            win::is_minimized(handle),
            win::is_maximized(handle),
            self.policy.organize_maximized,
        ) {
            return;
        }
        let Some(anchor) = self.tracked.get(&handle.as_raw()).map(|t| t.anchor.clone()) else {
            return;
        };

        let mon = match &anchor.monitor {
            Some(dev) => win::monitor_by_device(dev).or_else(|| win::monitor_of(handle)),
            None => win::monitor_of(handle),
        };
        let Some(mon) = mon else { return };
        let target = rect_on_monitor(mon.rect, &anchor);

        if win::is_maximized(handle) {
            if anchor.maximized {
                return;
            }
            win::restore_window(handle);
        }

        let cur = win::window_rect(handle).unwrap_or_default();
        if cur.within_tolerance(target, self.policy.tolerance_px) && !bypass_cooldown {
            return;
        }

        let now = now_ms();
        if let Some(tr) = self.tracked.get_mut(&handle.as_raw()) {
            if !bypass_cooldown
                && let Some(wait) =
                    cooldown_remaining(now, tr.last_restore_ms, self.policy.restore_cooldown_ms)
            {
                self.schedule_retry(handle.as_raw(), wait as u32 + 30);
                return;
            }
            tr.last_restore_ms = now;
        }

        if win::set_window_rect(handle, target).is_ok() {
            if anchor.maximized && !win::is_maximized(handle) {
                win::maximize_window(handle);
            }
            self.emit(PinEvent::RectRestored { handle, target });
        }
    }

    fn on_timer(&mut self, id: usize) {
        unsafe {
            let _ = KillTimer(Some(self.msg_hwnd), id);
        }
        let Some((raw, kind)) = self.timers.remove(&id) else {
            return;
        };
        let handle = WindowHandle::from_raw(raw);
        match kind {
            TimerKind::EnforceRetry => {
                self.retry_pending.remove(&raw);
                if self.tracked.contains_key(&raw) {
                    self.enforce_rect(handle, false);
                }
            }
            TimerKind::Reanchor => {
                let more = if let Some(tr) = self.tracked.get_mut(&raw) {
                    if tr.asserts_left > 0 {
                        tr.asserts_left -= 1;
                    }
                    tr.asserts_left
                } else {
                    0
                };
                if win::is_window(handle) && self.tracked.contains_key(&raw) {
                    self.enforce_both(handle, false, false);
                    if more > 0 {
                        self.schedule(raw, TimerKind::Reanchor, if more > 2 { 500 } else { 1200 });
                    }
                }
            }
        }
    }

    fn on_win_event(&mut self, event: u32, hwnd: HWND, id_object: i32) {
        let raw = hwnd.0 as isize;
        if !self.tracked.contains_key(&raw) {
            return;
        }
        let handle = WindowHandle::from_raw(raw);
        match event {
            EVENT_OBJECT_DESTROY if id_object == OBJID_WINDOW.0 => {
                self.tracked.remove(&raw);
                self.retry_pending.remove(&raw);
                self.emit(PinEvent::WindowDestroyed { handle });
            }
            EVENT_OBJECT_SHOW if id_object == OBJID_WINDOW.0 => {
                self.schedule(raw, TimerKind::Reanchor, 150);
            }
            EVENT_OBJECT_LOCATIONCHANGE if id_object == OBJID_WINDOW.0 => {
                self.enforce_rect(handle, false);
            }
            EVENT_SYSTEM_MINIMIZEEND | EVENT_SYSTEM_MOVESIZEEND => {
                self.enforce_rect(handle, false);
            }
            EVENT_OBJECT_FOCUS if id_object == OBJID_WINDOW.0 => {
                self.enforce_desktop(handle, false);
            }
            EVENT_SYSTEM_FOREGROUND => {
                self.enforce_desktop(handle, false);
            }
            _ => {}
        }
    }

    fn shutdown(&mut self) {
        for hook in self.hooks.drain(..) {
            if !hook.is_invalid() {
                unsafe {
                    let _ = UnhookWinEvent(hook);
                }
            }
        }
        for id in self.timers.keys().copied() {
            unsafe {
                let _ = KillTimer(Some(self.msg_hwnd), id);
            }
        }
        self.timers.clear();
        unsafe {
            let _ = DestroyWindow(self.msg_hwnd);
            PostQuitMessage(0);
        }
    }
}

fn run_engine_thread(
    config: EngineConfig,
    vd: Arc<VdWorker>,
    cmd_rx: mpsc::Receiver<Command>,
    ready_tx: mpsc::Sender<Result<isize>>,
) {
    let msg_hwnd = match create_message_window() {
        Ok(h) => h,
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            return;
        }
    };

    let pid = config.scope.pid();
    let mut hooks = Vec::new();
    let events = [
        EVENT_SYSTEM_FOREGROUND,
        EVENT_OBJECT_SHOW,
        EVENT_OBJECT_DESTROY,
        EVENT_OBJECT_FOCUS,
        EVENT_OBJECT_LOCATIONCHANGE,
        EVENT_SYSTEM_MINIMIZEEND,
        EVENT_SYSTEM_MOVESIZEEND,
    ];
    for ev in events {
        let h = unsafe {
            SetWinEventHook(
                ev,
                ev,
                None,
                Some(winevent_proc),
                pid,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        if !h.is_invalid() {
            hooks.push(h);
        }
    }

    let rt = EngineRuntime {
        msg_hwnd,
        vd,
        cmd_rx,
        policy: config.policy,
        observer: config.on_event,
        tracked: HashMap::new(),
        timers: HashMap::new(),
        retry_pending: HashSet::new(),
        timer_seq: 0,
        hooks,
    };

    RUNTIME.with(|slot| {
        *slot.borrow_mut() = Some(rt);
    });

    let _ = ready_tx.send(Ok(msg_hwnd.0 as isize));

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    RUNTIME.with(|slot| {
        *slot.borrow_mut() = None;
    });
}

fn create_message_window() -> Result<HWND> {
    static CLASS: OnceLock<bool> = OnceLock::new();
    let class_name = w!("ANCORA_KIT_ENGINE_MSG");
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let ok = *CLASS.get_or_init(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(engine_wndproc),
                hInstance: hinst.into(),
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassW(&wc) != 0
        });
        if !ok {
            return Err(Error::EngineStopped);
        }
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinst.into()),
            None,
        )?;
        Ok(hwnd)
    }
}

unsafe extern "system" fn engine_wndproc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    match msg {
        WM_WAKE_COMMANDS => {
            RUNTIME.with(|slot| {
                if let Some(ref mut rt) = *slot.borrow_mut() {
                    rt.drain_commands();
                }
            });
            LRESULT(0)
        }
        WM_TIMER => {
            RUNTIME.with(|slot| {
                if let Some(ref mut rt) = *slot.borrow_mut() {
                    rt.on_timer(wp.0);
                }
            });
            LRESULT(0)
        }
        WM_SHUTDOWN_ENGINE => {
            RUNTIME.with(|slot| {
                if let Some(ref mut rt) = *slot.borrow_mut() {
                    rt.shutdown();
                }
            });
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

unsafe extern "system" fn winevent_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if hwnd.is_invalid() {
        return;
    }
    RUNTIME.with(|slot| {
        if let Some(ref mut rt) = *slot.borrow_mut() {
            rt.on_win_event(event, hwnd, id_object);
        }
    });
}
