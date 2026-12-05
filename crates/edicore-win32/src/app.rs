//! Wiring window messages to the View and the rendering backend (spec §8).
//!
//! This is the single meeting point of "message → `ViewCommand` → drawing".
//! Each message's handling is kept as thin as possible; decisions live in `edicore-view`
//! and `edicore-render`.

#![cfg(windows)]

use std::collections::HashMap;
use std::sync::Arc;

use edicore_d2d::{DeviceIndependent, DeviceResources, FontSet};
use edicore_render::sources::{ImeComposition, ImeSource};
use edicore_render::{
    ClientPos, FrameParams, FullRedrawReason, Invalidation, PixelRect, Renderer, Theme,
};
use edicore_view::{
    AccessibilityEvent, AccessibilityNotifier, Caret, ClientPos as ViewClientPos,
    CompositionUpdate, EditorView, ImeState, ImeTransition, LayoutRow, ViewCommand,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush;
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SetWindowPos, SystemParametersInfoW, SPI_GETWHEELSCROLLLINES, SWP_NOACTIVATE, SWP_NOZORDER,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_CHAR, WM_DPICHANGED, WM_IME_COMPOSITION,
    WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_SIZE, WM_VSCROLL,
};

use crate::error::Result;
use crate::input::{command_for_char, command_for_key, Modifiers};
use crate::scroll::{ScrollAction, WheelAccumulator};
use crate::uia::UiaNotifier;
use crate::window::WindowHandler;
use crate::{ime, Win32Clipboard};

/// GCS_COMPSTR / GCS_RESULTSTR flag bits (the lParam of `WM_IME_COMPOSITION`).
const GCS_COMPSTR_BIT: usize = 0x0008;
const GCS_RESULTSTR_BIT: usize = 0x0800;

/// Message handler for the editor window (spec §8).
pub struct EditorWindowHandler {
    view: EditorView,
    renderer: Renderer,
    shared: DeviceIndependent,
    device: Option<DeviceResources>,
    font: FontSet,
    brushes: HashMap<u32, ID2D1SolidColorBrush>,
    clipboard: Win32Clipboard,
    ime: ImeState,
    /// Decoration source that draws the clause underline (spec §8.2).
    ///
    /// `ImeState` is only a state machine that "keeps the composition string out of the
    /// `Document`", and by itself shows nothing on screen. This is the path to drawing.
    ime_underlines: Arc<ImeSource>,
    uia: UiaNotifier,
    wheel: WheelAccumulator,
    /// Whether a drag selection is in progress
    dragging: bool,
    font_size_pt: f32,
    dpi: u32,
}

impl EditorWindowHandler {
    /// Call after the window is created (after `WM_CREATE`, since `hwnd` is needed).
    pub fn new(
        hwnd: HWND,
        view: EditorView,
        font: FontSet,
        font_size_pt: f32,
        dpi: u32,
    ) -> Result<EditorWindowHandler> {
        let shared = DeviceIndependent::new()?;
        let (w, h) = client_size(hwnd);
        let device = DeviceResources::new(
            &shared,
            hwnd,
            u32::try_from(w).unwrap_or(1),
            u32::try_from(h).unwrap_or(1),
        )?;
        let theme = Theme::default();
        let ime_underlines = Arc::new(ImeSource::underlines(theme.ime_underline));
        let mut renderer = Renderer::new(theme);
        renderer.add_source(Arc::clone(&ime_underlines) as Arc<_>);
        Ok(EditorWindowHandler {
            view,
            renderer,
            shared,
            device: Some(device),
            font,
            brushes: HashMap::new(),
            clipboard: Win32Clipboard::new(hwnd),
            ime: ImeState::new(),
            ime_underlines,
            uia: UiaNotifier::new(hwnd),
            wheel: WheelAccumulator::new(),
            dragging: false,
            font_size_pt,
            dpi,
        })
    }

    /// The registered `Renderer` (for adding decoration sources).
    pub fn renderer_mut(&mut self) -> &mut Renderer {
        &mut self.renderer
    }

    pub fn view_mut(&mut self) -> &mut EditorView {
        &mut self.view
    }

    #[must_use]
    pub fn view(&self) -> &EditorView {
        &self.view
    }

    /// IME state machine (spec §8.2).
    #[must_use]
    pub fn ime(&self) -> &ImeState {
        &self.ime
    }

    /// Decoration source for the clause underline. Used to check the current composition.
    #[must_use]
    pub fn ime_underlines(&self) -> &ImeSource {
        &self.ime_underlines
    }

    /// Reflects an update of the composition string in the state machine and drawing (spec §8.2).
    ///
    /// Called from the `WM_IME_COMPOSITION` (`GCS_COMPSTR`) handling. It is kept separate
    /// from the IMM32 read ([`crate::ime::read_composition`]) **so that this path can be
    /// tested even in environments without an IME**.
    /// The CI runner has no IME and `ImmGetCompositionStringW` returns nothing,
    /// so merely synthesizing messages cannot get past the state machine.
    pub fn apply_composition(&mut self, hwnd: HWND, update: CompositionUpdate) {
        self.ime.update(update);
        self.sync_ime_overlay();
        request_repaint(hwnd);
    }

    /// Copies the contents of `ImeState` to the decoration source.
    ///
    /// The composition start is held as a logical position (so it does not jump when the wrap
    /// setting changes; spec §3.1), so it is converted to a layout position when passed to drawing.
    fn sync_ime_overlay(&mut self) {
        let composition = self.ime.origin().zip(self.ime.composition()).and_then(
            |(origin, c)| -> Option<ImeComposition> {
                if c.text.is_empty() {
                    // Right after composition starts the string is empty. Nothing to draw
                    return None;
                }
                Some(ImeComposition {
                    origin: Caret::at(origin).layout_pos(self.view.snapshot()),
                    text: c.text.clone(),
                    clauses: c.clauses.clone(),
                    caret_byte: c.caret_byte,
                })
            },
        );

        // Invalidate the lines both before and after the change. If the old line is dropped,
        // a stale underline remains when the composition moves to another line (or ends)
        let previous = self.ime_underlines.composition().map(|c| c.origin.row);
        let next = composition.as_ref().map(|c| c.origin.row);
        self.ime_underlines.set_composition(composition);
        for row in [previous, next].into_iter().flatten() {
            self.view
                .invalidate(Invalidation::Rows(row..LayoutRow(row.0 + 1)));
        }
    }

    /// Applies a command and requests a redraw if needed.
    fn apply(&mut self, hwnd: HWND, command: &ViewCommand) {
        match self.view.apply(command, &mut self.clipboard) {
            Ok(outcome) => {
                if outcome.caret_moved {
                    self.ime.note_caret_moved();
                    self.notify_accessibility(AccessibilityEvent::CaretMoved);
                }
                if outcome.selection_changed {
                    self.notify_accessibility(AccessibilityEvent::SelectionChanged);
                }
                if outcome.edited {
                    self.notify_accessibility(AccessibilityEvent::TextChanged);
                }
                if !outcome.is_noop() {
                    request_repaint(hwnd);
                }
            }
            Err(_) => {
                // Failures such as clipboard errors do not break editing.
                // Recovers on the next frame
                request_repaint(hwnd);
            }
        }
        self.update_candidate_window(hwnd);
    }

    fn notify_accessibility(&mut self, event: AccessibilityEvent) {
        let state = edicore_view::accessibility::state_of(
            self.view.document(),
            self.view.snapshot(),
            self.view.caret().pos,
            self.view.selection(),
        );
        self.uia.notify(event, &state);
    }

    /// The candidate window moves only when the caret moves (spec §8.2).
    fn update_candidate_window(&mut self, hwnd: HWND) {
        if !self.ime.take_candidate_window_dirty() {
            return;
        }
        let pos = self.view.viewport().to_pixel(self.view.caret_layout_pos());
        ime::set_candidate_window(hwnd, pos, self.view.viewport().metrics.line_height);
    }

    /// Draws one frame (spec §6.6 / §7.5).
    fn paint(&mut self, hwnd: HWND) {
        if self.device.is_none() {
            self.recreate_device(hwnd);
            return;
        }
        let invalidation = self.view.take_invalidation();
        if invalidation.is_empty() {
            return;
        }
        let snapshot = self.view.snapshot().clone();
        // If there is no rectangle to actually draw, skip Present1 too. In the flip model,
        // presenting without drawing anything shows the back buffer from two frames ago.
        if invalidation
            .dirty_rects(self.view.viewport(), &snapshot)
            .is_empty()
        {
            return;
        }
        let Some(device) = self.device.as_mut() else {
            return;
        };
        let mut target = edicore_d2d::D2dTarget::new(device, &mut self.font, &mut self.brushes);
        if let Some(shift) = invalidation.scroll_shift() {
            target.set_scroll(shift.rect, shift.dy);
        }
        let params = FrameParams {
            active_line: Some(self.view.caret().pos.line),
            caret_col: Some(self.view.caret_layout_pos().col),
            ..FrameParams::default()
        };
        self.renderer.render_invalidated(
            &snapshot,
            self.view.viewport(),
            &params,
            &invalidation,
            &mut target,
        );
        if target.present().is_err() {
            // Device loss (spec §7.6). Recreate only the device-dependent resources
            self.recreate_device(hwnd);
        }
    }

    /// Recovery from device loss (spec §7.6 / E-7).
    ///
    /// Layout and font metrics are device-independent, so they are not recreated.
    fn recreate_device(&mut self, hwnd: HWND) {
        self.device = None;
        self.brushes.clear();
        let (w, h) = client_size(hwnd);
        match DeviceResources::new(
            &self.shared,
            hwnd,
            u32::try_from(w).unwrap_or(1),
            u32::try_from(h).unwrap_or(1),
        ) {
            Ok(d) => {
                self.device = Some(d);
                self.view
                    .invalidate(Invalidation::All(FullRedrawReason::DeviceReset));
                request_repaint(hwnd);
            }
            Err(_) => {
                // Retry on the next WM_PAINT
            }
        }
    }

    /// Current value of `SPI_GETWHEELSCROLLLINES` (spec §8.1).
    ///
    /// How many lines one notch scrolls is set by the user's system settings. Tests use it
    /// to compute expected values (since the runner's setting cannot be assumed).
    #[must_use]
    pub fn wheel_scroll_lines() -> u32 {
        let mut lines: u32 = 3;
        // SAFETY: The output is a u32 initialized just above. On failure it stays at the default 3.
        unsafe {
            let _ = SystemParametersInfoW(
                SPI_GETWHEELSCROLLLINES,
                0,
                Some(std::ptr::from_mut(&mut lines).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
        }
        lines
    }

    fn on_dpi_changed(&mut self, hwnd: HWND, wparam: WPARAM, lparam: LPARAM) {
        // The steps follow dpi::DPI_CHANGE_SEQUENCE (spec §8.3).
        // 1. Move and resize to the suggested rectangle
        let suggested = lparam.0 as *const RECT;
        if !suggested.is_null() {
            // SAFETY: The OS passes a valid RECT.
            unsafe {
                let r = *suggested;
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        // 2. Recompute metrics (from the advance of '0'; spec §5.4)
        self.dpi = (wparam.0 & 0xFFFF) as u32;
        if self.font.set_dpi(self.font_size_pt, self.dpi).is_ok() {
            // 3. Re-layout (all lines, since the column width changes)
            self.view.set_metrics(self.font.metrics());
        }
        // 4. Resize the swap chain
        let (w, h) = client_size(hwnd);
        self.view.resize(w, h);
        if let Some(d) = self.device.as_mut() {
            let _ = d.resize(u32::try_from(w).unwrap_or(1), u32::try_from(h).unwrap_or(1));
        }
        // 5. Invalidate the whole window
        self.view
            .invalidate(Invalidation::All(FullRedrawReason::MetricsChanged));
        request_repaint(hwnd);
    }
}

impl WindowHandler for EditorWindowHandler {
    #[expect(clippy::too_many_lines, clippy::excessive_nesting, reason = "legacy")]
    fn handle(&mut self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_PAINT => {
                self.paint(hwnd);
                // BeginPaint/EndPaint are not used (drawing goes through Present1).
                // Explicitly validate the invalid region
                // SAFETY: hwnd is valid.
                unsafe {
                    let _ = windows::Win32::Graphics::Gdi::ValidateRect(hwnd, None);
                }
                Some(LRESULT(0))
            }

            WM_SIZE => {
                let (w, h) = client_size(hwnd);
                self.view.resize(w, h);
                if let Some(d) = self.device.as_mut() {
                    let _ = d.resize(u32::try_from(w).unwrap_or(1), u32::try_from(h).unwrap_or(1));
                }
                request_repaint(hwnd);
                Some(LRESULT(0))
            }

            WM_DPICHANGED => {
                self.on_dpi_changed(hwnd, wparam, lparam);
                Some(LRESULT(0))
            }

            WM_KEYDOWN => {
                let m = modifiers();
                match command_for_key((wparam.0 & 0xFFFF) as u32, m) {
                    Some(cmd) => {
                        self.apply(hwnd, &cmd);
                        Some(LRESULT(0))
                    }
                    None => None,
                }
            }

            WM_CHAR => {
                // Ignore WM_CHAR during IME composition (commit is handled by WM_IME_COMPOSITION)
                if self.ime.is_composing() {
                    return Some(LRESULT(0));
                }
                let code = u32::try_from(wparam.0 & 0xFFFF).unwrap_or(0);
                let Some(ch) = char::from_u32(code) else {
                    return Some(LRESULT(0));
                };
                match command_for_char(ch) {
                    Some(cmd) => {
                        self.apply(hwnd, &cmd);
                        Some(LRESULT(0))
                    }
                    None => Some(LRESULT(0)),
                }
            }

            WM_MOUSEWHEEL => {
                let delta = i32::from(((wparam.0 >> 16) & 0xFFFF) as u16 as i16);
                let page = self.view.viewport().visible_row_capacity();
                let lines = self
                    .wheel
                    .take_lines(delta, Self::wheel_scroll_lines(), page);
                if lines != 0 {
                    self.apply(hwnd, &ViewCommand::ScrollLines(lines));
                }
                Some(LRESULT(0))
            }

            WM_VSCROLL => {
                let code = u32::try_from(wparam.0 & 0xFFFF).unwrap_or(0);
                let thumb = u32::try_from((wparam.0 >> 16) & 0xFFFF).unwrap_or(0);
                let action = ScrollAction::from_code(code, thumb);
                let vp = self.view.viewport();
                let page = vp.visible_row_capacity();
                let max = self.view.snapshot().row_count().saturating_sub(page.max(1));
                let next = action.apply(vp.scroll_row, page, max);
                self.view.scroll_to_row(next);
                request_repaint(hwnd);
                Some(LRESULT(0))
            }

            WM_LBUTTONDOWN => {
                // SAFETY: hwnd is valid. ReleaseCapture is done on WM_LBUTTONUP.
                unsafe {
                    SetCapture(hwnd);
                }
                self.dragging = true;
                let at = mouse_pos(lparam);
                self.apply(
                    hwnd,
                    &ViewCommand::ClickAt {
                        at,
                        select: modifiers().shift,
                    },
                );
                Some(LRESULT(0))
            }

            WM_LBUTTONDBLCLK => {
                let at = mouse_pos(lparam);
                self.apply(hwnd, &ViewCommand::SelectWordAt { at });
                Some(LRESULT(0))
            }

            WM_MOUSEMOVE if self.dragging => {
                let at = mouse_pos(lparam);
                self.apply(hwnd, &ViewCommand::DragTo { at });
                Some(LRESULT(0))
            }

            WM_LBUTTONUP => {
                if self.dragging {
                    self.dragging = false;
                    // SAFETY: Paired with SetCapture.
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
                Some(LRESULT(0))
            }

            WM_IME_STARTCOMPOSITION => {
                self.ime.start(self.view.caret().pos);
                self.update_candidate_window(hwnd);
                // Suppress the default handling; we draw the composition string ourselves
                // (spec §8.2)
                Some(LRESULT(0))
            }

            WM_IME_COMPOSITION => {
                let flags = lparam.0 as usize;
                if flags & GCS_RESULTSTR_BIT != 0 {
                    if let Some(text) = ime::read_result(hwnd) {
                        let transition = self.ime.commit(text);
                        // commit empties the state machine. Clear the underline at the same time
                        self.sync_ime_overlay();
                        if let ImeTransition::Commit(s) = transition {
                            self.apply(hwnd, &ViewCommand::InsertText(s));
                        }
                    }
                }
                if flags & GCS_COMPSTR_BIT != 0 {
                    if let Some(update) = ime::read_composition(hwnd) {
                        self.apply_composition(hwnd, update);
                    }
                }
                self.update_candidate_window(hwnd);
                Some(LRESULT(0))
            }

            WM_IME_ENDCOMPOSITION => {
                self.ime.cancel();
                self.sync_ime_overlay();
                request_repaint(hwnd);
                Some(LRESULT(0))
            }

            _ => None,
        }
    }
}

/// Extracts client coordinates from `lParam`.
fn mouse_pos(lparam: LPARAM) -> ViewClientPos {
    let x = i32::from((lparam.0 & 0xFFFF) as u16 as i16);
    let y = i32::from(((lparam.0 >> 16) & 0xFFFF) as u16 as i16);
    ClientPos { x, y }
}

fn modifiers() -> Modifiers {
    // SAFETY: GetKeyState is a side-effect-free query.
    unsafe {
        Modifiers {
            ctrl: GetKeyState(VK_CONTROL.0.into()) < 0,
            shift: GetKeyState(VK_SHIFT.0.into()) < 0,
            alt: GetKeyState(VK_MENU.0.into()) < 0,
        }
    }
}

fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut rect = RECT::default();
    // SAFETY: hwnd is valid. rect was initialized just above.
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rect);
    }
    (rect.right - rect.left, rect.bottom - rect.top)
}

fn request_repaint(hwnd: HWND) {
    // SAFETY: hwnd is valid. Direct2D paints the background, so no erase is done.
    unsafe {
        let _ = InvalidateRect(hwnd, None, false);
    }
}

/// Avoids unused warnings (a type kept as part of the public API).
const _: Option<PixelRect> = None;
