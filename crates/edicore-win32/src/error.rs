//! Error type for the shell layer.

use std::fmt;

/// Failure of the Win32 shell.
#[derive(Debug)]
pub enum Win32Error {
    /// A COM / Win32 call failed
    #[cfg(windows)]
    Api(windows::core::Error),
    /// The rendering backend failed
    Render(edicore_d2d::D2dError),
    /// Creating the window failed
    WindowCreation,
    /// Not available on this platform
    Unsupported,
}

impl fmt::Display for Win32Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(windows)]
            Win32Error::Api(e) => write!(f, "Win32 call failed: {e}"),
            Win32Error::Render(e) => write!(f, "{e}"),
            Win32Error::WindowCreation => f.write_str("failed to create the window"),
            Win32Error::Unsupported => {
                f.write_str("the Win32 shell is not available on this platform")
            }
        }
    }
}

impl std::error::Error for Win32Error {}

#[cfg(windows)]
impl From<windows::core::Error> for Win32Error {
    fn from(e: windows::core::Error) -> Win32Error {
        Win32Error::Api(e)
    }
}

impl From<edicore_d2d::D2dError> for Win32Error {
    fn from(e: edicore_d2d::D2dError) -> Win32Error {
        Win32Error::Render(e)
    }
}

/// Common result type for the shell.
pub type Result<T> = std::result::Result<T, Win32Error>;
