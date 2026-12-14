//! Windows 11 Virtual Desktop COM layer.
//!
//! Uses Microsoft's documented `IVirtualDesktopManager` for cheap desktop lookups
//! and same-process moves, combined with runtime-probed `IVirtualDesktopManagerInternal`
//! and `IApplicationViewCollection` vtable layouts (Win11 21H2..25H2) for desktop
//! enumeration, naming, switching, and cross-process window moves.

use core::ffi::c_void;
use core::fmt;
use core::ptr::null_mut;

use windows::core::{GUID, HRESULT, Interface};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance,
    CoInitializeEx, IServiceProvider,
};
use windows::Win32::UI::Shell::IVirtualDesktopManager;

use crate::error::{Error, Result};
use crate::win::{WindowHandle, current_pid, pid_of};

#[link(name = "combase", kind = "raw-dylib")]
unsafe extern "system" {
    fn WindowsGetStringRawBuffer(hstring: *const c_void, plen: *mut u32) -> *const u16;
    fn WindowsDeleteString(hstring: *const c_void) -> i32;
    fn WindowsCreateString(src: *const u16, len: u32, out: *mut *mut c_void) -> i32;
}

unsafe fn hstring_new(s: &str) -> *mut c_void {
    let wide: Vec<u16> = s.encode_utf16().collect();
    let mut out: *mut c_void = null_mut();
    unsafe {
        if WindowsCreateString(wide.as_ptr(), wide.len() as u32, &mut out) != 0 {
            null_mut()
        } else {
            out
        }
    }
}

unsafe fn hstring_to_string(hs: *mut c_void) -> String {
    unsafe {
        if hs.is_null() {
            return String::new();
        }
        let mut len: u32 = 0;
        let buf = WindowsGetStringRawBuffer(hs, &mut len);
        let s = if buf.is_null() {
            String::new()
        } else {
            String::from_utf16_lossy(std::slice::from_raw_parts(buf, len as usize))
        };
        WindowsDeleteString(hs);
        s
    }
}

const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> GUID {
    GUID {
        data1: d1,
        data2: d2,
        data3: d3,
        data4: d4,
    }
}

const fn guid_zeroed() -> GUID {
    guid(0, 0, 0, [0; 8])
}

const CLSID_IMMERSIVE_SHELL: GUID = guid(
    0xC2F03A33,
    0x21F5,
    0x47FA,
    [0xB4, 0xBB, 0x15, 0x63, 0x62, 0xA2, 0xF2, 0x39],
);
const CLSID_VD_MGR_INTERNAL: GUID = guid(
    0xC5E0CDCA,
    0x7B6E,
    0x41B2,
    [0x9F, 0xC4, 0xD9, 0x39, 0x75, 0xCC, 0x46, 0x7B],
);
const CLSID_VD_MANAGER: GUID = guid(
    0xAA509086,
    0x5CA9,
    0x4C25,
    [0x8F, 0x95, 0x58, 0x9D, 0x3C, 0x07, 0xB4, 0x8A],
);

/// Synthetic desktop GUIDs meaning "pinned to all virtual desktops".
pub const DESKTOP_ID_ALL_WINDOWS: DesktopId = DesktopId(guid(
    0xC2DDEA68,
    0x66F2,
    0x4CF9,
    [0x82, 0x64, 0x1B, 0xFD, 0x00, 0xFB, 0xBB, 0xAC],
));
pub const DESKTOP_ID_ALL_APPS: DesktopId = DesktopId(guid(
    0xBB64D5B7,
    0x4DE3,
    0x4AB2,
    [0xA8, 0x7C, 0xDB, 0x76, 0x01, 0xAE, 0xA7, 0xDC],
));

/// Strongly-typed Windows Virtual Desktop identifier (wraps Win32 `GUID`).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct DesktopId(pub GUID);

impl DesktopId {
    /// Returns `true` if this ID represents a window/app pinned to all desktops.
    pub fn is_pinned_all_desktops(self) -> bool {
        self == DESKTOP_ID_ALL_WINDOWS || self == DESKTOP_ID_ALL_APPS
    }

    pub const fn as_guid(self) -> GUID {
        self.0
    }
}

impl From<GUID> for DesktopId {
    fn from(g: GUID) -> Self {
        Self(g)
    }
}

impl fmt::Debug for DesktopId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DesktopId({self})")
    }
}

impl fmt::Display for DesktopId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let g = self.0;
        write!(
            f,
            "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
            g.data1,
            g.data2,
            g.data3,
            g.data4[0],
            g.data4[1],
            g.data4[2],
            g.data4[3],
            g.data4[4],
            g.data4[5],
            g.data4[6],
            g.data4[7],
        )
    }
}

struct GuidSet {
    name: &'static str,
    internal: GUID,
    desktop: GUID,
    views: GUID,
}

#[rustfmt::skip]
const GUID_SETS: &[GuidSet] = &[
    GuidSet {
        name: "win11-22h2..26h2",
        internal: guid(0x53F5CA0B, 0x158F, 0x4124, [0x90, 0x0C, 0x05, 0x71, 0x58, 0x06, 0x0B, 0x27]),
        desktop:  guid(0x3F07F4BE, 0xB107, 0x441A, [0xAF, 0x0F, 0x39, 0xD8, 0x25, 0x29, 0x07, 0x2C]),
        views:    guid(0x1841C6D7, 0x4F9D, 0x42C0, [0xAF, 0x41, 0x87, 0x47, 0x53, 0x8F, 0x10, 0xE5]),
    },
    GuidSet {
        name: "win11-21h2",
        internal: guid(0xA3175F2D, 0x239C, 0x4BD2, [0x8A, 0x21, 0x38, 0x30, 0xC3, 0x97, 0x9B, 0x88]),
        desktop:  guid(0x3F07F4BE, 0xB107, 0x441A, [0xAF, 0x0F, 0x39, 0xD8, 0x25, 0x29, 0x07, 0x2C]),
        views:    guid(0x1841C6D7, 0x4F9D, 0x42C0, [0xAF, 0x41, 0x87, 0x47, 0x53, 0x8F, 0x10, 0xE5]),
    },
];

struct ComPtr(*mut c_void);

impl ComPtr {
    fn ptr(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for ComPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { release(self.0) };
        }
    }
}

unsafe fn slot(ptr: *mut c_void, n: usize) -> *mut c_void {
    unsafe {
        let vtbl = *(ptr as *mut *mut c_void) as *mut *mut c_void;
        *vtbl.add(n)
    }
}

unsafe fn release(ptr: *mut c_void) {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void) -> u32 = core::mem::transmute(slot(ptr, 2));
        f(ptr);
    }
}

unsafe fn query_service(
    provider: *mut c_void,
    service: &GUID,
    iid: &GUID,
) -> windows::core::Result<*mut c_void> {
    unsafe {
        let f: unsafe extern "system" fn(
            *mut c_void,
            *const GUID,
            *const GUID,
            *mut *mut c_void,
        ) -> HRESULT = core::mem::transmute(slot(provider, 3));
        let mut out: *mut c_void = null_mut();
        f(provider, service, iid, &mut out).ok()?;
        Ok(out)
    }
}

const VDMI_GET_COUNT: usize = 3;
const VDMI_MOVE_VIEW_TO_DESKTOP: usize = 4;
const VDMI_GET_CURRENT_DESKTOP: usize = 6;
const VDMI_GET_DESKTOPS: usize = 7;
const VDMI_SWITCH_DESKTOP: usize = 9;
const VDMI_CREATE_DESKTOP: usize = 11;
const VDMI_REMOVE_DESKTOP: usize = 13;
const VDMI_SET_DESKTOP_NAME: usize = 16;

const VD_GET_ID_SLOT: usize = 4;
const VD_GET_NAME_SLOT: usize = 5;

unsafe fn internal_get_count(ptr: *mut c_void) -> HRESULT {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            core::mem::transmute(slot(ptr, VDMI_GET_COUNT));
        let mut n: i32 = 0;
        f(ptr, &mut n)
    }
}

unsafe fn internal_get_desktops(ptr: *mut c_void) -> windows::core::Result<*mut c_void> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
            core::mem::transmute(slot(ptr, VDMI_GET_DESKTOPS));
        let mut out: *mut c_void = null_mut();
        f(ptr, &mut out).ok()?;
        Ok(out)
    }
}

unsafe fn internal_move_view_to_desktop(
    ptr: *mut c_void,
    view: *mut c_void,
    desktop: *mut c_void,
) -> HRESULT {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT =
            core::mem::transmute(slot(ptr, VDMI_MOVE_VIEW_TO_DESKTOP));
        f(ptr, view, desktop)
    }
}

unsafe fn internal_create_desktop(ptr: *mut c_void) -> windows::core::Result<*mut c_void> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
            core::mem::transmute(slot(ptr, VDMI_CREATE_DESKTOP));
        let mut out: *mut c_void = null_mut();
        f(ptr, &mut out).ok()?;
        Ok(out)
    }
}

unsafe fn internal_remove_desktop(
    ptr: *mut c_void,
    desktop: *mut c_void,
    fallback: *mut c_void,
) -> HRESULT {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT =
            core::mem::transmute(slot(ptr, VDMI_REMOVE_DESKTOP));
        f(ptr, desktop, fallback)
    }
}

unsafe fn internal_set_desktop_name(
    ptr: *mut c_void,
    desktop: *mut c_void,
    name: *mut c_void,
) -> HRESULT {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT =
            core::mem::transmute(slot(ptr, VDMI_SET_DESKTOP_NAME));
        f(ptr, desktop, name)
    }
}

unsafe fn vd_get_id(ptr: *mut c_void) -> windows::core::Result<GUID> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut GUID) -> HRESULT =
            core::mem::transmute(slot(ptr, VD_GET_ID_SLOT));
        let mut id = guid_zeroed();
        f(ptr, &mut id).ok()?;
        Ok(id)
    }
}

unsafe fn vd_get_name(ptr: *mut c_void) -> windows::core::Result<String> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
            core::mem::transmute(slot(ptr, VD_GET_NAME_SLOT));
        let mut hs: *mut c_void = null_mut();
        f(ptr, &mut hs).ok()?;
        Ok(hstring_to_string(hs))
    }
}

unsafe fn objarray_get_count(ptr: *mut c_void) -> windows::core::Result<i32> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            core::mem::transmute(slot(ptr, 3));
        let mut n: i32 = 0;
        f(ptr, &mut n).ok()?;
        Ok(n)
    }
}

unsafe fn objarray_get_at(
    ptr: *mut c_void,
    index: i32,
    iid: &GUID,
) -> windows::core::Result<*mut c_void> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, i32, *const GUID, *mut *mut c_void) -> HRESULT =
            core::mem::transmute(slot(ptr, 4));
        let mut out: *mut c_void = null_mut();
        f(ptr, index, iid, &mut out).ok()?;
        Ok(out)
    }
}

unsafe fn views_get_view_for_hwnd(
    ptr: *mut c_void,
    hwnd: HWND,
) -> windows::core::Result<*mut c_void> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT =
            core::mem::transmute(slot(ptr, 6));
        let mut out: *mut c_void = null_mut();
        f(ptr, hwnd.0, &mut out).ok()?;
        Ok(out)
    }
}

unsafe fn mgr_get_window_desktop(ptr: *mut c_void, hwnd: HWND) -> windows::core::Result<GUID> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut GUID) -> HRESULT =
            core::mem::transmute(slot(ptr, 4));
        let mut id = guid_zeroed();
        f(ptr, hwnd.0, &mut id).ok()?;
        Ok(id)
    }
}

/// Documented `IVirtualDesktopManager::MoveWindowToDesktop` (slot 5) — works for
/// windows owned by the calling process without elevation.
unsafe fn mgr_move_window_to_desktop(ptr: *mut c_void, hwnd: HWND, id: &GUID) -> HRESULT {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *const GUID) -> HRESULT =
            core::mem::transmute(slot(ptr, 5));
        f(ptr, hwnd.0, id)
    }
}

/// Metadata for a single Windows virtual desktop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopInfo {
    /// 0-based index in the Windows desktop list.
    pub index: usize,
    /// Stable Windows GUID for this virtual desktop.
    pub id: DesktopId,
    /// User-assigned desktop name (empty string if unnamed).
    pub name: String,
}

impl DesktopInfo {
    /// 1-based desktop number as shown in Windows Task View.
    pub const fn number(&self) -> usize {
        self.index + 1
    }
}

/// STA-confined COM handle for Windows 11 virtual desktops.
///
/// Use [`crate::vdworker::VdWorker`] or [`crate::AnchorEngine`] when calling from
/// arbitrary threads.
pub struct VirtualDesktops {
    _shell: ComPtr,
    internal: ComPtr,
    views: ComPtr,
    manager: ComPtr,
    set: &'static GuidSet,
}

/// Returns `true` when `err` looks like a transient Windows shell/COM error
/// (e.g. `explorer.exe` still starting after a Windows Update reboot or restarting).
pub fn is_transient_com_error(err: &Error) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("0x80040154") // REGDB_E_CLASSNOTREG (ImmersiveShell not registered yet)
        || msg.contains("0x80080005") // CO_E_SERVER_EXEC_FAILURE
        || msg.contains("0x800706ba") // RPC_S_SERVER_UNAVAILABLE
        || msg.contains("0x80010108") // RPC_E_DISCONNECTED
        || msg.contains("0x8001010a") // RPC_E_SERVERCALL_RETRYLATER
        || msg.contains("0x800706be") // RPC_S_CALL_FAILED
        || msg.contains("0x80004005") // E_FAIL (transient during shell restart)
}

impl VirtualDesktops {
    /// Initializes COM (STA) on the current thread, retrying with backoff up to `timeout`
    /// if the Windows shell (`explorer.exe` / `ImmersiveShell`) is still starting up.
    pub fn init_with_retry(timeout: std::time::Duration) -> Result<Self> {
        let start = std::time::Instant::now();
        let mut delay = std::time::Duration::from_millis(500);
        loop {
            match Self::init() {
                Ok(v) => return Ok(v),
                Err(e) if is_transient_com_error(&e) && start.elapsed() < timeout => {
                    let remaining = timeout.saturating_sub(start.elapsed());
                    std::thread::sleep(delay.min(remaining));
                    delay = (delay * 2).min(std::time::Duration::from_secs(2));
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Initializes COM (STA) on the current thread and probes the active Windows build's GUID set.
    pub fn init() -> Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let clsctx = CLSCTX_INPROC_SERVER | CLSCTX_LOCAL_SERVER;
            let sp: IServiceProvider = CoCreateInstance(&CLSID_IMMERSIVE_SHELL, None, clsctx)?;
            let shell = ComPtr(sp.into_raw());
            let mgr: IVirtualDesktopManager = CoCreateInstance(&CLSID_VD_MANAGER, None, clsctx)?;
            let manager = ComPtr(mgr.into_raw());

            let mut first_err: Option<windows::core::Error> = None;
            for set in GUID_SETS {
                let internal = match query_service(shell.ptr(), &CLSID_VD_MGR_INTERNAL, &set.internal)
                {
                    Ok(p) => ComPtr(p),
                    Err(e) => {
                        first_err.get_or_insert(e);
                        continue;
                    }
                };
                match internal_get_count(internal.ptr()) {
                    hr if hr.is_ok() => {
                        let views = ComPtr(query_service(shell.ptr(), &set.views, &set.views)?);
                        return Ok(Self {
                            _shell: shell,
                            internal,
                            views,
                            manager,
                            set,
                        });
                    }
                    hr => {
                        first_err.get_or_insert(windows::core::Error::from_hresult(hr));
                    }
                }
            }
            let detail = first_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "no virtual desktop GUID set matched".into());
            Err(Error::VirtualDesktopUnsupported(detail))
        }
    }

    /// Name of the matched Windows build GUID set (e.g. `"win11-22h2..25h2"`).
    pub fn build_profile(&self) -> &'static str {
        self.set.name
    }

    /// Lists all virtual desktops in order.
    pub fn desktops(&self) -> Result<Vec<DesktopInfo>> {
        unsafe {
            let array = ComPtr(internal_get_desktops(self.internal.ptr())?);
            let count = objarray_get_count(array.ptr())?;
            let mut out = Vec::with_capacity(count.max(0) as usize);
            for i in 0..count {
                let Ok(p) = objarray_get_at(array.ptr(), i, &self.set.desktop) else {
                    continue;
                };
                let d = ComPtr(p);
                let id = DesktopId(vd_get_id(d.ptr()).unwrap_or_else(|_| guid_zeroed()));
                let name = vd_get_name(d.ptr()).unwrap_or_default();
                out.push(DesktopInfo {
                    index: i as usize,
                    id,
                    name,
                });
            }
            Ok(out)
        }
    }

    /// Returns the ID of the currently visible virtual desktop.
    pub fn current_desktop_id(&self) -> Option<DesktopId> {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
                core::mem::transmute(slot(self.internal.ptr(), VDMI_GET_CURRENT_DESKTOP));
            let mut out: *mut c_void = null_mut();
            if f(self.internal.ptr(), &mut out).is_err() {
                return None;
            }
            let d = ComPtr(out);
            vd_get_id(d.ptr()).ok().map(DesktopId)
        }
    }

    /// Resolves a desktop by optional name (priority) or 1-based index, falling back to Desktop 1.
    pub fn resolve_desktop(&self, name: Option<&str>, index: Option<usize>) -> Option<DesktopId> {
        let list = self.desktops().ok()?;
        resolve_in_list(&list, name, index)
    }

    /// Returns the virtual desktop ID of `handle` (fast documented COM call).
    pub fn window_desktop_id(&self, handle: impl Into<WindowHandle>) -> Option<DesktopId> {
        let h = handle.into();
        if h.is_null() {
            return None;
        }
        unsafe {
            mgr_get_window_desktop(self.manager.ptr(), h.to_hwnd())
                .ok()
                .map(DesktopId)
        }
    }

    /// Moves `handle` to the virtual desktop identified by `target`.
    ///
    /// For windows owned by the calling process, tries the documented
    /// `IVirtualDesktopManager::MoveWindowToDesktop` first, then falls back to
    /// `IVirtualDesktopManagerInternal::MoveViewToDesktop`.
    pub fn move_window_to_desktop(
        &self,
        handle: impl Into<WindowHandle>,
        target: DesktopId,
    ) -> Result<()> {
        let h = handle.into();
        if h.is_null() {
            return Err(Error::InvalidWindow);
        }
        let hwnd = h.to_hwnd();
        let target_guid = target.as_guid();

        // Fast documented path for windows owned by this Rust process (no UAC needed).
        if pid_of(h) == current_pid() {
            let hr = unsafe { mgr_move_window_to_desktop(self.manager.ptr(), hwnd, &target_guid) };
            if hr.is_ok() {
                return Ok(());
            }
        }

        // General path via IApplicationViewCollection + IVirtualDesktopManagerInternal.
        unsafe {
            let view = ComPtr(views_get_view_for_hwnd(self.views.ptr(), hwnd)?);
            let array = ComPtr(internal_get_desktops(self.internal.ptr())?);
            let count = objarray_get_count(array.ptr())?;
            for i in 0..count {
                let Ok(p) = objarray_get_at(array.ptr(), i, &self.set.desktop) else {
                    continue;
                };
                let d = ComPtr(p);
                let did = vd_get_id(d.ptr()).unwrap_or_else(|_| guid_zeroed());
                if did == target_guid {
                    internal_move_view_to_desktop(self.internal.ptr(), view.ptr(), d.ptr()).ok()?;
                    return Ok(());
                }
            }
            Err(Error::DesktopNotFound)
        }
    }

    /// Switches the active visible desktop to the 1-based `index`.
    pub fn switch_desktop(&self, index: usize) -> Result<()> {
        let list = self.desktops()?;
        let d = index
            .checked_sub(1)
            .and_then(|i| list.get(i))
            .ok_or(Error::DesktopNotFound)?;
        self.switch_desktop_by_id(d.id)
    }

    /// Switches the active visible desktop to the desktop identified by `target`.
    pub fn switch_desktop_by_id(&self, target: DesktopId) -> Result<()> {
        unsafe {
            let array = ComPtr(internal_get_desktops(self.internal.ptr())?);
            for i in 0..objarray_get_count(array.ptr())? {
                let dd = ComPtr(objarray_get_at(array.ptr(), i, &self.set.desktop)?);
                if vd_get_id(dd.ptr())? == target.as_guid() {
                    let f: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT =
                        core::mem::transmute(slot(self.internal.ptr(), VDMI_SWITCH_DESKTOP));
                    f(self.internal.ptr(), dd.ptr()).ok()?;
                    return Ok(());
                }
            }
            Err(Error::DesktopNotFound)
        }
    }

    /// Creates a new virtual desktop (optionally named).
    pub fn create_desktop(&self, name: Option<&str>) -> Result<DesktopInfo> {
        unsafe {
            let d = ComPtr(internal_create_desktop(self.internal.ptr())?);
            let id = DesktopId(vd_get_id(d.ptr()).unwrap_or_else(|_| guid_zeroed()));
            if let Some(n) = name
                && !n.is_empty()
            {
                let hs = hstring_new(n);
                if !hs.is_null() {
                    let _ = internal_set_desktop_name(self.internal.ptr(), d.ptr(), hs);
                    WindowsDeleteString(hs);
                }
            }
            let count = self.desktops().map(|l| l.len()).unwrap_or(1);
            Ok(DesktopInfo {
                index: count.saturating_sub(1),
                id,
                name: name.unwrap_or("").to_string(),
            })
        }
    }

    /// Renames the virtual desktop at 1-based `index`.
    pub fn set_desktop_name(&self, index: usize, name: &str) -> Result<()> {
        unsafe {
            let list = self.desktops()?;
            let d = index
                .checked_sub(1)
                .and_then(|i| list.get(i))
                .ok_or(Error::DesktopNotFound)?;
            let array = ComPtr(internal_get_desktops(self.internal.ptr())?);
            for i in 0..objarray_get_count(array.ptr())? {
                let dd = ComPtr(objarray_get_at(array.ptr(), i, &self.set.desktop)?);
                if vd_get_id(dd.ptr())? == d.id.as_guid() {
                    let hs = hstring_new(name);
                    if hs.is_null() {
                        return Err(Error::Win32(windows::core::Error::new(
                            HRESULT(-2147467259),
                            "WindowsCreateString failed",
                        )));
                    }
                    let hr = internal_set_desktop_name(self.internal.ptr(), dd.ptr(), hs);
                    WindowsDeleteString(hs);
                    hr.ok()?;
                    return Ok(());
                }
            }
            Err(Error::DesktopNotFound)
        }
    }

    /// Removes the virtual desktop at 1-based `index`.
    pub fn remove_desktop(&self, index: usize) -> Result<()> {
        unsafe {
            let list = self.desktops()?;
            let d = index
                .checked_sub(1)
                .and_then(|i| list.get(i))
                .ok_or(Error::DesktopNotFound)?;
            let current = self.current_desktop_id();
            let fallback = match current {
                Some(c) if c != d.id => c,
                _ => list.first().map(|x| x.id).unwrap_or(d.id),
            };
            let array = ComPtr(internal_get_desktops(self.internal.ptr())?);
            let mut target_ptr: Option<ComPtr> = None;
            let mut fallback_ptr: Option<ComPtr> = None;
            for i in 0..objarray_get_count(array.ptr())? {
                let dd = ComPtr(objarray_get_at(array.ptr(), i, &self.set.desktop)?);
                let id = DesktopId(vd_get_id(dd.ptr())?);
                if id == d.id {
                    target_ptr = Some(dd);
                } else if id == fallback && fallback_ptr.is_none() {
                    fallback_ptr = Some(dd);
                }
                if target_ptr.is_some() && fallback_ptr.is_some() {
                    break;
                }
            }
            let alvo = target_ptr.ok_or(Error::DesktopNotFound)?;
            let pf = fallback_ptr
                .as_ref()
                .map(|r| r.ptr())
                .unwrap_or(alvo.ptr());
            internal_remove_desktop(self.internal.ptr(), alvo.ptr(), pf).ok()?;
            Ok(())
        }
    }
}

/// Pure desktop resolution logic (unit-testable without COM).
pub(crate) fn resolve_in_list(
    list: &[DesktopInfo],
    name: Option<&str>,
    index: Option<usize>,
) -> Option<DesktopId> {
    if list.is_empty() {
        return None;
    }
    if let Some(n) = name {
        let n = n.trim().to_lowercase();
        if !n.is_empty() {
            if let Some(d) = list.iter().find(|d| d.name.to_lowercase() == n) {
                return Some(d.id);
            }
            if let Some(rest) = n.strip_prefix("desktop ")
                && let Ok(i) = rest.trim().parse::<usize>()
                && i >= 1
                && i <= list.len()
            {
                return Some(list[i - 1].id);
            }
        }
    }
    if let Some(i) = index
        && i >= 1
        && i <= list.len()
    {
        return Some(list[i - 1].id);
    }
    Some(list[0].id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_desktops() -> Vec<DesktopInfo> {
        vec![
            DesktopInfo {
                index: 0,
                id: DesktopId(guid(1, 0, 0, [0; 8])),
                name: String::new(),
            },
            DesktopInfo {
                index: 1,
                id: DesktopId(guid(2, 0, 0, [0; 8])),
                name: "Work".into(),
            },
            DesktopInfo {
                index: 2,
                id: DesktopId(guid(3, 0, 0, [0; 8])),
                name: "Media".into(),
            },
        ]
    }

    #[test]
    fn resolve_prefers_name_over_index() {
        let list = fake_desktops();
        let id = resolve_in_list(&list, Some("media"), Some(1));
        assert_eq!(id, Some(list[2].id));
    }

    #[test]
    fn resolve_accepts_generated_desktop_number_name() {
        let list = fake_desktops();
        let id = resolve_in_list(&list, Some("Desktop 2"), None);
        assert_eq!(id, Some(list[1].id));
    }

    #[test]
    fn resolve_falls_back_to_index_then_first() {
        let list = fake_desktops();
        assert_eq!(resolve_in_list(&list, Some("Missing"), Some(2)), Some(list[1].id));
        assert_eq!(resolve_in_list(&list, None, Some(99)), Some(list[0].id));
    }

    #[test]
    fn pinned_all_desktops_detection() {
        assert!(DESKTOP_ID_ALL_WINDOWS.is_pinned_all_desktops());
        assert!(DESKTOP_ID_ALL_APPS.is_pinned_all_desktops());
        assert!(!DesktopId(guid(1, 2, 3, [0; 8])).is_pinned_all_desktops());
    }
}
