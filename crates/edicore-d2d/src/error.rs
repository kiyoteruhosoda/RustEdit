//! Backend error type.

use std::fmt;

/// Failure of the Direct2D / DirectWrite backend.
#[derive(Debug)]
pub enum D2dError {
    /// A COM call failed
    #[cfg(windows)]
    Com(windows::core::Error),
    /// The device was lost (`DXGI_ERROR_DEVICE_REMOVED` / `_RESET`).
    /// The caller recreates the device-dependent resources (spec §7.6).
    DeviceLost,
    /// The requested font was not found
    FontNotFound(String),
    /// Not available on this platform
    Unsupported,
}

impl fmt::Display for D2dError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(windows)]
            D2dError::Com(e) => write!(f, "COM call failed: {e}"),
            D2dError::DeviceLost => f.write_str("the rendering device was lost"),
            D2dError::FontNotFound(name) => write!(f, "font not found: {name}"),
            D2dError::Unsupported => {
                f.write_str("the Direct2D backend is not available on this platform")
            }
        }
    }
}

impl std::error::Error for D2dError {}

#[cfg(windows)]
impl From<windows::core::Error> for D2dError {
    fn from(e: windows::core::Error) -> D2dError {
        use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET};
        if e.code() == DXGI_ERROR_DEVICE_REMOVED || e.code() == DXGI_ERROR_DEVICE_RESET {
            return D2dError::DeviceLost;
        }
        D2dError::Com(e)
    }
}

/// Common result type for the backend.
pub type Result<T> = std::result::Result<T, D2dError>;
