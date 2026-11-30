//! Caret position notifications to UI Automation (spec §12 / E-13).
//!
//! This engine draws its own caret instead of using the system caret (`CreateCaret`)
//! (spec §8.5). The OS therefore has no way of knowing the caret position, and
//! **events must be sent to screen readers explicitly**.
//!
//! This module takes the [`AccessibilityState`] assembled by `edicore-view` and
//! raises the corresponding UI Automation events. Providing the text content itself
//! (`ITextProvider`) is the job of the window's provider implementation, so this
//! module is limited to "announcing that something changed".

#![cfg(windows)]

use edicore_view::{AccessibilityEvent, AccessibilityNotifier, AccessibilityState};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{
    IRawElementProviderSimple, UiaRaiseAutomationEvent, UIA_EVENT_ID,
};

/// `UIA_Text_TextChangedEventId`.
pub const UIA_TEXT_CHANGED: UIA_EVENT_ID = UIA_EVENT_ID(20015);
/// `UIA_Text_TextSelectionChangedEventId`.
pub const UIA_TEXT_SELECTION_CHANGED: UIA_EVENT_ID = UIA_EVENT_ID(20014);

/// Notifications to UI Automation (E-13).
///
/// `provider` is the provider returned from the window's `WM_GETOBJECT`.
/// If unset, no notifications are sent (things keep working without accessibility support).
pub struct UiaNotifier {
    hwnd: HWND,
    provider: Option<IRawElementProviderSimple>,
    /// The most recently notified (kind, state). Avoids re-notifying the same content of the
    /// same kind.
    ///
    /// The kind is included in the comparison because a single edit sends CaretMoved and
    /// TextChanged back to back with the same state. Judging by state alone would always
    /// swallow the following TextChanged, and text changes would never reach screen readers.
    last: Option<(AccessibilityEvent, AccessibilityState)>,
}

impl UiaNotifier {
    #[must_use]
    pub fn new(hwnd: HWND) -> UiaNotifier {
        UiaNotifier {
            hwnd,
            provider: None,
            last: None,
        }
    }

    /// Registers the provider returned from `WM_GETOBJECT`.
    pub fn set_provider(&mut self, provider: Option<IRawElementProviderSimple>) {
        self.provider = provider;
    }

    #[must_use]
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    fn raise(&self, event: UIA_EVENT_ID) {
        let Some(provider) = self.provider.as_ref() else {
            return;
        };
        // SAFETY: provider is a valid interface returned from WM_GETOBJECT.
        // Failure does not affect drawing or editing, so it is ignored.
        unsafe {
            let _ = UiaRaiseAutomationEvent(provider, event);
        }
    }
}

impl AccessibilityNotifier for UiaNotifier {
    fn notify(&mut self, event: AccessibilityEvent, state: &AccessibilityState) {
        // Re-notifying the same kind with the same state is suppressed because it makes
        // screen readers read the same thing twice
        if self
            .last
            .as_ref()
            .is_some_and(|(e, s)| *e == event && s == state)
        {
            return;
        }
        self.last = Some((event, state.clone()));
        match event {
            AccessibilityEvent::CaretMoved | AccessibilityEvent::SelectionChanged => {
                self.raise(UIA_TEXT_SELECTION_CHANGED);
            }
            AccessibilityEvent::TextChanged => self.raise(UIA_TEXT_CHANGED),
        }
    }
}
