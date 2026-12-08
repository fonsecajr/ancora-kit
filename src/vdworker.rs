//! Dedicated STA worker thread for shell COM virtual desktop operations.
//!
//! Shell COM interfaces (`IApplicationViewCollection`, `IVirtualDesktopManagerInternal`)
//! can deadlock if invoked directly during a Win32 message dispatch. Running them on a
//! dedicated STA thread keeps the UI/hook thread non-blocking and 0% CPU when idle.

use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;

use crate::error::{Error, Result};
use crate::vd::{DesktopId, DesktopInfo, VirtualDesktops};
use crate::win::WindowHandle;

enum Job {
    MoveWindow {
        handle: WindowHandle,
        target: DesktopId,
        switch_to: bool,
        reply: Option<mpsc::Sender<Result<()>>>,
    },
    RefreshDesktops(mpsc::Sender<Result<Vec<DesktopInfo>>>),
    WindowDesktop(WindowHandle, mpsc::Sender<Option<DesktopId>>),
    CurrentDesktop(mpsc::Sender<Option<DesktopId>>),
    SwitchDesktop(usize, mpsc::Sender<Result<()>>),
    SwitchDesktopById(DesktopId, mpsc::Sender<Result<()>>),
    CreateDesktop(Option<String>, mpsc::Sender<Result<DesktopInfo>>),
    RemoveDesktop(usize, mpsc::Sender<Result<()>>),
    RenameDesktop(usize, String, mpsc::Sender<Result<()>>),
}

/// Thread-safe handle to the background STA virtual desktop worker.
///
/// Dropping the worker cleanly closes its channel and joins the STA thread.
pub struct VdWorker {
    tx: Option<mpsc::Sender<Job>>,
    cache: Arc<Mutex<Vec<DesktopInfo>>>,
    join: Option<JoinHandle<()>>,
}

impl VdWorker {
    /// Spawns the STA worker thread and initializes COM virtual desktops.
    pub fn start() -> Result<Self> {
        let (tx, rx) = mpsc::channel::<Job>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<Vec<DesktopInfo>>>();
        let cache = Arc::new(Mutex::new(Vec::new()));
        let cache_bg = Arc::clone(&cache);

        let join = std::thread::Builder::new()
            .name("ancora-kit-vd".into())
            .spawn(move || {
                let vd = match VirtualDesktops::init() {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let initial = vd.desktops().unwrap_or_default();
                *cache_bg.lock().unwrap() = initial.clone();
                let _ = ready_tx.send(Ok(initial));

                for job in rx {
                    match job {
                        Job::MoveWindow {
                            handle,
                            target,
                            switch_to,
                            reply,
                        } => {
                            let mut moved = false;
                            let res = match vd.window_desktop_id(handle) {
                                Some(cur) if cur == target || cur.is_pinned_all_desktops() => Ok(()),
                                _ => {
                                    let r = vd.move_window_to_desktop(handle, target);
                                    if r.is_ok() {
                                        moved = true;
                                    }
                                    r
                                }
                            };
                            if moved && switch_to && vd.current_desktop_id() != Some(target) {
                                let _ = vd.switch_desktop_by_id(target);
                            }
                            if let Some(r) = reply {
                                let _ = r.send(res);
                            }
                        }
                        Job::RefreshDesktops(reply) => {
                            let res = vd.desktops();
                            if let Ok(ref list) = res {
                                *cache_bg.lock().unwrap() = list.clone();
                            }
                            let _ = reply.send(res);
                        }
                        Job::WindowDesktop(handle, reply) => {
                            let _ = reply.send(vd.window_desktop_id(handle));
                        }
                        Job::CurrentDesktop(reply) => {
                            let _ = reply.send(vd.current_desktop_id());
                        }
                        Job::SwitchDesktop(index, reply) => {
                            let _ = reply.send(vd.switch_desktop(index));
                        }
                        Job::SwitchDesktopById(target, reply) => {
                            let _ = reply.send(vd.switch_desktop_by_id(target));
                        }
                        Job::CreateDesktop(name, reply) => {
                            let res = vd.create_desktop(name.as_deref());
                            if let Ok(list) = vd.desktops() {
                                *cache_bg.lock().unwrap() = list;
                            }
                            let _ = reply.send(res);
                        }
                        Job::RemoveDesktop(index, reply) => {
                            let res = vd.remove_desktop(index);
                            if let Ok(list) = vd.desktops() {
                                *cache_bg.lock().unwrap() = list;
                            }
                            let _ = reply.send(res);
                        }
                        Job::RenameDesktop(index, name, reply) => {
                            let res = vd.set_desktop_name(index, &name);
                            if let Ok(list) = vd.desktops() {
                                *cache_bg.lock().unwrap() = list;
                            }
                            let _ = reply.send(res);
                        }
                    }
                }
            })
            .map_err(|e| Error::VirtualDesktopUnsupported(e.to_string()))?;

        match ready_rx.recv() {
            Ok(Ok(_)) => Ok(Self {
                tx: Some(tx),
                cache,
                join: Some(join),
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

    fn send(&self, job: Job) -> Result<()> {
        self.tx
            .as_ref()
            .ok_or(Error::EngineStopped)?
            .send(job)
            .map_err(|_| Error::EngineStopped)
    }

    /// Returns the cached list of virtual desktops without touching COM.
    pub fn cached_desktops(&self) -> Vec<DesktopInfo> {
        self.cache.lock().unwrap().clone()
    }

    /// Queries Windows for the latest virtual desktop list and updates the cache.
    pub fn desktops(&self) -> Result<Vec<DesktopInfo>> {
        let (tx, rx) = mpsc::channel();
        self.send(Job::RefreshDesktops(tx))?;
        rx.recv().map_err(|_| Error::EngineStopped)?
    }

    /// Returns the current virtual desktop ID of `handle`.
    pub fn window_desktop_id(&self, handle: impl Into<WindowHandle>) -> Option<DesktopId> {
        let (tx, rx) = mpsc::channel();
        self.send(Job::WindowDesktop(handle.into(), tx)).ok()?;
        rx.recv().ok().flatten()
    }

    /// Returns the currently visible virtual desktop ID.
    pub fn current_desktop_id(&self) -> Option<DesktopId> {
        let (tx, rx) = mpsc::channel();
        self.send(Job::CurrentDesktop(tx)).ok()?;
        rx.recv().ok().flatten()
    }

    /// Enqueues a non-blocking move of `handle` to `target`.
    pub fn move_window_async(&self, handle: impl Into<WindowHandle>, target: DesktopId) {
        self.move_window_and_switch_async(handle, target, false);
    }

    /// Enqueues a non-blocking move of `handle` to `target`, optionally switching the
    /// active virtual desktop to `target` right after the move succeeds.
    pub fn move_window_and_switch_async(
        &self,
        handle: impl Into<WindowHandle>,
        target: DesktopId,
        switch_to: bool,
    ) {
        let _ = self.send(Job::MoveWindow {
            handle: handle.into(),
            target,
            switch_to,
            reply: None,
        });
    }

    /// Moves `handle` to `target` and waits for the COM result.
    pub fn move_window(&self, handle: impl Into<WindowHandle>, target: DesktopId) -> Result<()> {
        let (tx, rx) = mpsc::channel();
        self.send(Job::MoveWindow {
            handle: handle.into(),
            target,
            switch_to: false,
            reply: Some(tx),
        })?;
        rx.recv().map_err(|_| Error::EngineStopped)?
    }

    /// Switches to the 1-based virtual desktop `index`.
    pub fn switch_desktop(&self, index: usize) -> Result<()> {
        let (tx, rx) = mpsc::channel();
        self.send(Job::SwitchDesktop(index, tx))?;
        rx.recv().map_err(|_| Error::EngineStopped)?
    }

    /// Switches to the virtual desktop identified by `target`.
    pub fn switch_desktop_by_id(&self, target: DesktopId) -> Result<()> {
        let (tx, rx) = mpsc::channel();
        self.send(Job::SwitchDesktopById(target, tx))?;
        rx.recv().map_err(|_| Error::EngineStopped)?
    }

    /// Creates a new virtual desktop (optionally named).
    pub fn create_desktop(&self, name: Option<&str>) -> Result<DesktopInfo> {
        let (tx, rx) = mpsc::channel();
        self.send(Job::CreateDesktop(name.map(str::to_string), tx))?;
        rx.recv().map_err(|_| Error::EngineStopped)?
    }

    /// Removes the virtual desktop at 1-based `index`.
    pub fn remove_desktop(&self, index: usize) -> Result<()> {
        let (tx, rx) = mpsc::channel();
        self.send(Job::RemoveDesktop(index, tx))?;
        rx.recv().map_err(|_| Error::EngineStopped)?
    }

    /// Renames the virtual desktop at 1-based `index`.
    pub fn rename_desktop(&self, index: usize, name: &str) -> Result<()> {
        let (tx, rx) = mpsc::channel();
        self.send(Job::RenameDesktop(index, name.to_string(), tx))?;
        rx.recv().map_err(|_| Error::EngineStopped)?
    }
}

impl Drop for VdWorker {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}
