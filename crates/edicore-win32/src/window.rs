//! Raw WndProc and message loop (spec §8.1 / §8.4 / E-2).
//!
//! **winit is not used.** The reasons are as given in spec §8.1.
//!
//! - `WM_IME_*` must be handled directly (spec §8.2). winit's abstraction does not
//!   expose clause info or the choice of when to call `ImmSetCandidateWindow`.
//! - `WM_VSCROLL` / `WM_HSCROLL` must be handled with line/column snapping
//!   (spec §8.4). winit's scroll events are in pixels.
//! - Drawing goes through `Present1` rather than `BeginPaint`/`EndPaint` in `WM_PAINT`,
//!   which does not mesh with winit's redraw model (spec §7.5).
//!
//! # Passing window state
//!
//! `WndProc` is an `extern "system"` free function, so it cannot have `self`.
//! On `WM_NCCREATE`, the pointer to the `Box`ed handler is taken from
//! `CREATESTRUCTW::lpCreateParams` and stored in `GWLP_USERDATA`. Later
//! messages restore it from there.

#![cfg(windows)]

use std::cell::RefCell;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetWindowLongPtrW, LoadCursorW, PeekMessageW, PostQuitMessage, RegisterClassExW,
    SetWindowLongPtrW, ShowWindow, TranslateMessage, CREATESTRUCTW, CS_HREDRAW, CS_OWNDC,
    CS_VREDRAW, CW_USEDEFAULT, GWLP_USERDATA, IDC_IBEAM, MSG, PM_REMOVE, SW_SHOW, WM_DESTROY,
    WM_NCCREATE, WM_QUIT, WNDCLASSEXW, WS_OVERLAPPEDWINDOW,
};

use crate::error::{Result, Win32Error};

/// Window message handler.
///
/// Returning `Some(lresult)` means "handled"; `None` delegates to `DefWindowProc`.
pub trait WindowHandler {
    fn handle(&mut self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT>;
}

/// Window class name.
const CLASS_NAME: PCWSTR = w!("EdicoreEditorWindow");

/// Sets the process-wide DPI awareness to PerMonitorV2 (spec §8.3).
///
/// Declaring it in the manifest is preferable, but since this is provided as a library it
/// can also be set at run time. Call it **before creating any window**.
/// It fails if already set, which is harmless, so the error is ignored.
pub fn enable_per_monitor_dpi_v2() {
    // SAFETY: The argument is a constant. On failure, the default DPI awareness is used.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Window state holding the handler. Stored in `GWLP_USERDATA`.
///
/// The handler is an `Option` so that it **can be plugged in later**. Initializing the
/// rendering backend needs an `HWND` (`CreateSwapChainForHwnd`), while an `HWND` cannot be
/// obtained without creating the window, so both cannot be prepared at once. Messages that
/// arrive while no handler is set (`WM_CREATE` etc.) go to `DefWindowProc`.
struct WindowState {
    handler: RefCell<Option<Box<dyn WindowHandler>>>,
}

/// Raw WndProc window (spec §8.1).
pub struct Window {
    hwnd: HWND,
}

impl Window {
    /// Creates and shows the window.
    ///
    /// The handler is plugged in later with [`Window::set_handler`], so that initialization
    /// that needs the `HWND` (creating the Direct2D swap chain, etc.) can happen in between.
    pub fn create(title: &str, width: i32, height: i32) -> Result<Window> {
        // SAFETY: The following is the standard Win32 window creation sequence.
        // state is leaked with Box::into_raw and reclaimed on the equivalent of
        // WM_NCDESTROY (WM_DESTROY).
        unsafe {
            let instance: HINSTANCE = GetModuleHandleW(None)?.into();
            register_class(instance)?;

            let state = Box::into_raw(Box::new(WindowState {
                handler: RefCell::new(None),
            }));

            let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            let hwnd = CreateWindowExW(
                Default::default(),
                CLASS_NAME,
                PCWSTR(title_w.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                width,
                height,
                None,
                None,
                instance,
                Some(state.cast()),
            )?;
            if hwnd.is_invalid() {
                // If CreateWindowExW failed, WM_NCCREATE has not arrived either
                drop(Box::from_raw(state));
                return Err(Win32Error::WindowCreation);
            }
            let _ = ShowWindow(hwnd, SW_SHOW);
            Ok(Window { hwnd })
        }
    }

    #[must_use]
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Plugs in the message handler.
    ///
    /// Until then, messages are handled by `DefWindowProc`.
    pub fn set_handler(&self, handler: Box<dyn WindowHandler>) {
        // SAFETY: GWLP_USERDATA only ever holds the WindowState set in create.
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut WindowState;
            if ptr.is_null() {
                return;
            }
            if let Ok(mut slot) = (*ptr).handler.try_borrow_mut() {
                *slot = Some(handler);
            }
        }
    }

    /// Processes pending messages and returns immediately (does not block).
    ///
    /// Returns `false` once `WM_QUIT` is received. Used for custom frame driving and
    /// from tests.
    pub fn pump_messages() -> bool {
        let mut msg = MSG::default();
        // SAFETY: Standard PeekMessageW / TranslateMessage / DispatchMessageW sequence.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return false;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        true
    }

    /// Size of the client area (physical pixels).
    #[must_use]
    pub fn client_size(&self) -> (i32, i32) {
        let mut rect = RECT::default();
        // SAFETY: hwnd is valid. rect was initialized just above.
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(self.hwnd, &mut rect);
        }
        (rect.right - rect.left, rect.bottom - rect.top)
    }

    /// Standard message loop (spec §8.1).
    ///
    /// Blocks until `WM_QUIT` is received.
    pub fn run_message_loop() -> Result<()> {
        let mut msg = MSG::default();
        // SAFETY: Standard GetMessageW / TranslateMessage / DispatchMessageW loop.
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }
}

unsafe fn register_class(instance: HINSTANCE) -> Result<()> {
    let cursor = LoadCursorW(None, IDC_IBEAM)?;
    let class = WNDCLASSEXW {
        cbSize: u32::try_from(std::mem::size_of::<WNDCLASSEXW>()).unwrap_or(0),
        // CS_OWNDC: reuse the DC. CS_HREDRAW/CS_VREDRAW invalidate the whole window on
        // resize, but the actual amount redrawn is decided by Invalidation
        style: CS_HREDRAW | CS_VREDRAW | CS_OWNDC,
        lpfnWndProc: Some(wnd_proc),
        hInstance: instance,
        hCursor: cursor,
        // Direct2D paints the whole background, so do not let the OS paint it (avoids flicker)
        hbrBackground: HBRUSH::default(),
        lpszClassName: CLASS_NAME,
        ..Default::default()
    };
    // Registering a class with the same name twice fails but is harmless (second and later windows)
    let _ = RegisterClassExW(&class);
    Ok(())
}

/// Raw WndProc (spec §8.1).
///
/// # Safety
///
/// Called by the OS. The pointer stored in `GWLP_USERDATA` is set on
/// `WM_NCCREATE` and reclaimed on `WM_DESTROY`, so it is valid only in between.
unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = lparam.0 as *const CREATESTRUCTW;
        if !cs.is_null() {
            let state = (*cs).lpCreateParams.cast::<WindowState>();
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    if msg == WM_DESTROY {
        // Give the handler its last notification, then free it
        {
            let state = &*state_ptr;
            if let Ok(mut h) = state.handler.try_borrow_mut() {
                if let Some(h) = h.as_mut() {
                    let _ = h.handle(hwnd, msg, wparam, lparam);
                }
            }
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(state_ptr));
        PostQuitMessage(0);
        return LRESULT(0);
    }

    let state = &*state_ptr;
    // On reentry (SendMessage fired during message handling), fall back to default handling,
    // so that a RefCell double borrow does not panic.
    let Ok(mut slot) = state.handler.try_borrow_mut() else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    // No handler set yet (messages before set_handler) goes to default handling
    let Some(handler) = slot.as_mut() else {
        drop(slot);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    match handler.handle(hwnd, msg, wparam, lparam) {
        Some(result) => result,
        None => {
            drop(slot);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

impl Drop for Window {
    /// Destroys the window.
    ///
    /// `DestroyWindow` succeeds **only from the thread that created the window**. If
    /// dropped on another thread it fails, but the OS reclaims it at process exit, so
    /// this is not fatal.
    fn drop(&mut self) {
        if self.hwnd.is_invalid() {
            return;
        }
        // SAFETY: hwnd is a valid handle obtained in create. Double destruction is
        // prevented because Drop runs only once.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
