//! Error types for `ancora-kit`.

use std::fmt;

/// Result alias used across `ancora-kit`.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors returned by `ancora-kit` components.
#[derive(Debug)]
pub enum Error {
    /// Failed to initialize Windows virtual desktop COM interfaces on this build.
    VirtualDesktopUnsupported(String),
    /// Requested virtual desktop was not found.
    DesktopNotFound,
    /// Provided window handle (`HWND`) is null or no longer a valid window.
    InvalidWindow,
    /// Could not resolve a target monitor for the window.
    MonitorNotFound,
    /// The background engine thread is not running or has been shut down.
    EngineStopped,
    /// Underlying Win32/COM error.
    Win32(windows::core::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::VirtualDesktopUnsupported(msg) => {
                write!(f, "virtual desktop API unavailable on this Windows build: {msg}")
            }
            Error::DesktopNotFound => write!(f, "target virtual desktop not found"),
            Error::InvalidWindow => write!(f, "invalid or destroyed window handle"),
            Error::MonitorNotFound => write!(f, "could not resolve monitor for window"),
            Error::EngineStopped => write!(f, "ancora-kit engine is not running"),
            Error::Win32(err) => write!(f, "win32 error: {err}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<windows::core::Error> for Error {
    fn from(value: windows::core::Error) -> Self {
        Error::Win32(value)
    }
}
