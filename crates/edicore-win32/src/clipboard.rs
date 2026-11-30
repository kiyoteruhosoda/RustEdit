//! Win32 clipboard (spec §12 M4).

#![cfg(windows)]

use edicore_view::{Clipboard, ClipboardError};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;

/// Win32 clipboard.
///
/// `OpenClipboard` is exclusive with other processes, so a failure is returned
/// as [`ClipboardError::Unavailable`] (no panic).
pub struct Win32Clipboard {
    owner: HWND,
}

impl Win32Clipboard {
    #[must_use]
    pub fn new(owner: HWND) -> Win32Clipboard {
        Win32Clipboard { owner }
    }
}

/// Guard that makes sure `CloseClipboard` is called.
struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: Created only when OpenClipboard succeeded.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

impl Clipboard for Win32Clipboard {
    fn get_text(&mut self) -> Result<String, ClipboardError> {
        // SAFETY: The following is the standard Win32 clipboard API sequence:
        // OpenClipboard → GetClipboardData → GlobalLock → read →
        // GlobalUnlock → CloseClipboard (handled by the guard).
        unsafe {
            OpenClipboard(self.owner).map_err(|_| ClipboardError::Unavailable)?;
            let _guard = ClipboardGuard;

            let handle: HANDLE =
                GetClipboardData(CF_UNICODETEXT.0.into()).map_err(|_| ClipboardError::NotText)?;
            if handle.is_invalid() {
                return Err(ClipboardError::NotText);
            }
            let global = HGLOBAL(handle.0);
            let ptr = GlobalLock(global).cast::<u16>();
            if ptr.is_null() {
                return Err(ClipboardError::Unavailable);
            }
            // Read up to the NUL terminator
            let mut len = 0usize;
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(global);
            Ok(text)
        }
    }

    fn set_text(&mut self, text: &str) -> Result<(), ClipboardError> {
        let utf16: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = std::mem::size_of_val(utf16.as_slice());

        // SAFETY: Writes exactly the allocated size into the region allocated with GlobalAlloc.
        // After SetClipboardData succeeds, ownership moves to the OS, so it is not freed.
        unsafe {
            OpenClipboard(self.owner).map_err(|_| ClipboardError::Unavailable)?;
            let _guard = ClipboardGuard;
            EmptyClipboard().map_err(|e| ClipboardError::Platform(e.to_string()))?;

            let global =
                GlobalAlloc(GMEM_MOVEABLE, bytes).map_err(|_| ClipboardError::Unavailable)?;
            let ptr = GlobalLock(global).cast::<u16>();
            if ptr.is_null() {
                // We still own it, so free it (do not leak)
                let _ = GlobalFree(global);
                return Err(ClipboardError::Unavailable);
            }
            std::ptr::copy_nonoverlapping(utf16.as_ptr(), ptr, utf16.len());
            let _ = GlobalUnlock(global);

            if let Err(e) = SetClipboardData(CF_UNICODETEXT.0.into(), HANDLE(global.0)) {
                // On failure ownership does not move to the OS, so free it here
                let _ = GlobalFree(global);
                return Err(ClipboardError::Platform(e.to_string()));
            }
        }
        Ok(())
    }
}
