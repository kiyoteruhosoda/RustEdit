//! The operating system's input method, beyond what egui passes on.

/// Drop what the input method is composing, without committing it. A document that has
/// already taken the composing text in itself calls this so the same text does not arrive
/// again as a commit somewhere else.
pub fn cancel_composition() {
    #[cfg(windows)]
    win::cancel_composition();
}

#[cfg(windows)]
mod win {
    use windows::Win32::UI::Input::Ime::{
        CPS_CANCEL, ImmGetContext, ImmNotifyIME, ImmReleaseContext, NI_COMPOSITIONSTR,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;

    pub(super) fn cancel_composition() {
        // SAFETY: plain IMM32 calls on this thread's focused window; the context is
        // released before returning.
        unsafe {
            let hwnd = GetFocus();
            if hwnd.is_invalid() {
                return;
            }
            let himc = ImmGetContext(hwnd);
            if himc.is_invalid() {
                return;
            }
            let _ = ImmNotifyIME(himc, NI_COMPOSITIONSTR, CPS_CANCEL, 0);
            let _ = ImmReleaseContext(hwnd, himc);
        }
    }
}
