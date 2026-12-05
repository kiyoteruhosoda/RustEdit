//! Window and drawing smoke tests on a real Windows machine (spec §7 / §8).
//!
//! This is where we first verify more than "it links": that a window actually opens,
//! a Direct2D device is created, and one frame can be presented. Bugs that
//! cross-target `cargo check` cannot catch (missing symbols, a wrong swap chain
//! configuration, wrong arguments to COM calls) fail here.
//!
//! GitHub Actions' `windows-latest` runner has no GPU, so the D3D11 device
//! falls back to WARP (the software rasterizer).
//! That path is itself under test too.
//!
//! On non-Windows the whole file is not compiled.

// Test code is outside the coding rules (the rules check requires this exact list).
#![allow(
    clippy::too_many_lines,
    clippy::excessive_nesting,
    clippy::too_many_arguments,
    clippy::fn_params_excessive_bools,
    clippy::struct_excessive_bools,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stdout,
    clippy::print_stderr
)]
#![cfg(windows)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use edicore_d2d::{D2dTarget, DeviceIndependent, DeviceResources, FontSet};
use edicore_layout::LayoutEngine;
use edicore_render::sources::ImeClause;
use edicore_render::{
    FontMetrics, FrameParams, FullRedrawReason, ImeClauseKind, Invalidation, InvalidationSet,
    LayoutConfig, Renderer, Theme, Viewport,
};
use edicore_view::{
    Column, CompositionUpdate, Document, EditorView, LayoutPos, LayoutRow, NoClipboard, ViewCommand,
};
use edicore_win32::scroll::{WHEEL_DELTA, WHEEL_PAGESCROLL};
use edicore_win32::{EditorWindowHandler, Window, WindowHandler};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageW, WM_CHAR, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION,
    WM_MOUSEWHEEL,
};

const MONO: &str = "Consolas";

/// Handler that only records the message numbers it receives.
struct RecordingHandler {
    seen: Arc<Mutex<Vec<u32>>>,
}

impl WindowHandler for RecordingHandler {
    fn handle(&mut self, _hwnd: HWND, msg: u32, _w: WPARAM, _l: LPARAM) -> Option<LRESULT> {
        if let Ok(mut v) = self.seen.lock() {
            v.push(msg);
        }
        // Delegate everything to default handling (recording is the only purpose)
        None
    }
}

fn viewport(metrics: FontMetrics, width: i32, height: i32) -> Viewport {
    Viewport {
        width,
        height,
        gutter_width: edicore_render::gutter_width_for(100, metrics, 3),
        ruler_height: metrics.line_height,
        overview_width: 12,
        scroll_row: 0,
        scroll_col: 0,
        metrics,
    }
}

/// The window opens and messages reach the handler (spec §8.1 / E-2).
#[test]
fn window_opens_and_dispatches_messages() {
    edicore_win32::enable_per_monitor_dpi_v2();

    let window = Window::create("edicore smoke", 640, 480).expect("failed to create window");
    assert!(!window.hwnd().is_invalid());

    let seen = Arc::new(Mutex::new(Vec::new()));
    window.set_handler(Box::new(RecordingHandler {
        seen: Arc::clone(&seen),
    }));

    // Process pending messages. This must not block
    assert!(Window::pump_messages(), "WM_QUIT is not expected");

    let (w, h) = window.client_size();
    assert!(w > 0 && h > 0, "client area is 0: {w}x{h}");

    // Some message must have been received after the handler was set.
    // (Which messages arrive depends on OS timing, so only the count is checked)
    let count = seen.lock().map(|v| v.len()).unwrap_or(0);
    assert!(count > 0, "no message reached the handler");
}

/// A Direct2D device is created and one frame can be presented (spec §7.1 / §7.5 / E-1).
///
/// On runners without a GPU it falls back to WARP.
#[test]
fn one_frame_renders_and_presents() {
    let window = Window::create("edicore render smoke", 640, 480).expect("create window");
    let _ = Window::pump_messages();

    let shared = DeviceIndependent::new().expect("ID2D1Factory1");
    let (w, h) = window.client_size();
    let mut device = DeviceResources::new(
        &shared,
        window.hwnd(),
        u32::try_from(w).unwrap_or(1),
        u32::try_from(h).unwrap_or(1),
    )
    .expect("failed to create the D3D11/D2D device and swap chain (including WARP)");

    let mut font = FontSet::new(MONO, 10.0, 96).expect("font");
    let metrics = font.metrics();

    // Mix full-width, half-width, tabs and emoji, and go through the fallback path too
    let doc = Document::from_text("fn main() {\n\tprintln!(\"日本語 🎉\");\n}\n");
    let snapshot = LayoutEngine::new(LayoutConfig::default(), metrics).rebuild_all(&doc);
    let vp = viewport(metrics, w, h);

    let mut renderer = Renderer::new(Theme::default());
    let mut invalidation = InvalidationSet::new();
    invalidation.push(Invalidation::All(FullRedrawReason::LayoutRebuilt));

    let mut brushes = HashMap::new();
    let mut target = D2dTarget::new(&mut device, &mut font, &mut brushes);
    renderer.render_invalidated(
        &snapshot,
        &vp,
        &FrameParams::default(),
        &invalidation,
        &mut target,
    );
    target.present().expect("Present1 failed");
}

/// Resizing the swap chain works (the `WM_SIZE` path in spec §8.3).
#[test]
fn swapchain_resize_succeeds() {
    let window = Window::create("edicore resize smoke", 640, 480).expect("create window");
    let _ = Window::pump_messages();

    let shared = DeviceIndependent::new().expect("factory");
    let mut device =
        DeviceResources::new(&shared, window.hwnd(), 640, 480).expect("device resources");
    assert_eq!(device.size(), (640, 480));

    device.resize(800, 600).expect("resize failed");
    assert_eq!(device.size(), (800, 600));

    // Setting the same size again does nothing
    device.resize(800, 600).expect("no-op resize");
    assert_eq!(device.size(), (800, 600));

    // Drawing still works after resizing (the back buffer was rebound)
    let mut font = FontSet::new(MONO, 10.0, 96).expect("font");
    let metrics = font.metrics();
    let doc = Document::from_text("resized\n");
    let snapshot = LayoutEngine::new(LayoutConfig::default(), metrics).rebuild_all(&doc);
    let mut renderer = Renderer::new(Theme::default());
    let mut invalidation = InvalidationSet::new();
    invalidation.push(Invalidation::All(FullRedrawReason::DeviceReset));

    let mut brushes = HashMap::new();
    let mut target = D2dTarget::new(&mut device, &mut font, &mut brushes);
    renderer.render_invalidated(
        &snapshot,
        &viewport(metrics, 800, 600),
        &FrameParams::default(),
        &invalidation,
        &mut target,
    );
    target.present().expect("Present1 after resize");
}

// ---------------------------------------------------------------------------
// Verifying the input paths by synthesizing messages
//
// From here on, real window messages are synthesized with `SendMessageW` and sent
// through `EditorWindowHandler`'s handling paths. This covers in CI the items that
// could previously be checked only by eye on a real machine (wheel scroll line count,
// IME clause underline) (docs/edicore_windows_verification_ja.md).
//
// Unlike `PostMessage`, `SendMessageW` calls the WndProc directly without the queue.
// No message loop needs to run, so the tests do not depend on "when it gets
// processed".
// ---------------------------------------------------------------------------

/// Thin wrapper that lets the test side peek into `EditorWindowHandler` too.
///
/// `set_handler` takes ownership of the handler, so the state after sending cannot be
/// checked as is. Share it via `Rc<RefCell<_>>` (it holds COM, so it cannot cross threads).
struct SharedHandler(Rc<RefCell<EditorWindowHandler>>);

impl WindowHandler for SharedHandler {
    fn handle(&mut self, hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        // On reentry during handling (SendMessage issued from message handling), fall back
        // to default handling. Do not let the RefCell panic
        self.0.try_borrow_mut().ok()?.handle(hwnd, msg, w, l)
    }
}

/// Builds the window and handler and loads a document of `line_count` lines.
fn editor(window: &Window, line_count: usize) -> Rc<RefCell<EditorWindowHandler>> {
    let hwnd = window.hwnd();
    let font = FontSet::new(MONO, 10.0, 96).expect("font");
    let metrics = font.metrics();
    let (w, h) = window.client_size();

    let text: String = (0..line_count).map(|i| format!("line {i}\n")).collect();
    let view = EditorView::with_document(
        Document::from_text(&text),
        LayoutConfig::default(),
        metrics,
        viewport(metrics, w, h),
    );

    let handler = Rc::new(RefCell::new(
        EditorWindowHandler::new(hwnd, view, font, 10.0, 96).expect("create handler"),
    ));
    window.set_handler(Box::new(SharedHandler(Rc::clone(&handler))));
    handler
}

/// Builds `WM_MOUSEWHEEL`'s `wParam` (rotation in the high word, signed).
fn wheel_wparam(delta: i32) -> WPARAM {
    let delta = i16::try_from(delta).expect("rotation does not fit in i16");
    WPARAM((delta as u16 as usize) << 16)
}

/// The wheel scrolls by the amount of `SPI_GETWHEELSCROLLLINES`
/// (spec §8.1 / §8.4).
///
/// Automates the on-device check "wheel scroll line count". How many lines one notch
/// scrolls is set by the user's settings, so the test computes the expected value from
/// the same setting (the runner's setting cannot be assumed).
#[test]
fn mouse_wheel_scrolls_the_configured_number_of_lines() {
    let window = Window::create("edicore wheel smoke", 640, 480).expect("create window");
    let _ = Window::pump_messages();
    let hwnd = window.hwnd();
    let handler = editor(&window, 500);

    let page = handler.borrow().view().viewport().visible_row_capacity();
    let setting = EditorWindowHandler::wheel_scroll_lines();
    if setting == 0 {
        // Nothing to verify on a runner set to "do not scroll with the wheel"
        return;
    }
    let per_notch = if setting == WHEEL_PAGESCROLL {
        page.max(1)
    } else {
        setting
    };
    assert!(page > 0, "no visible lines in the viewport; cannot verify");

    // Toward 1 notch = down per_notch lines
    // SAFETY: hwnd is valid. SendMessageW just calls the WndProc synchronously.
    unsafe {
        SendMessageW(hwnd, WM_MOUSEWHEEL, wheel_wparam(-WHEEL_DELTA), LPARAM(0));
    }
    assert_eq!(
        handler.borrow().view().viewport().scroll_row,
        per_notch,
        "one notch should scroll {per_notch} lines (SPI setting {setting})"
    );

    // Away 1 notch = back to the start
    // SAFETY: Same as above.
    unsafe {
        SendMessageW(hwnd, WM_MOUSEWHEEL, wheel_wparam(WHEEL_DELTA), LPARAM(0));
    }
    assert_eq!(
        handler.borrow().view().viewport().scroll_row,
        0,
        "reverse rotation should return to the original position"
    );

    // High-resolution wheel: 4 quarter notches make one notch. If the remainder were
    // discarded, the total would fall short (spec §8.4)
    for _ in 0..4 {
        // SAFETY: Same as above.
        unsafe {
            SendMessageW(
                hwnd,
                WM_MOUSEWHEEL,
                wheel_wparam(-WHEEL_DELTA / 4),
                LPARAM(0),
            );
        }
    }
    assert_eq!(
        handler.borrow().view().viewport().scroll_row,
        per_notch,
        "1/4 notch × 4 should equal one notch (remainder carried over)"
    );

    // Zero rotation does nothing
    // SAFETY: Same as above.
    unsafe {
        SendMessageW(hwnd, WM_MOUSEWHEEL, wheel_wparam(0), LPARAM(0));
    }
    assert_eq!(handler.borrow().view().viewport().scroll_row, per_notch);
}

/// Composition state of "にほんご" (the first 2 characters are converted, the last 2 are the
/// target clause).
fn composition_update() -> CompositionUpdate {
    CompositionUpdate {
        text: "にほんご".to_owned(),
        clauses: vec![
            ImeClause {
                bytes: 0..6,
                kind: ImeClauseKind::Converted,
            },
            ImeClause {
                bytes: 6..12,
                kind: ImeClauseKind::TargetConverted,
            },
        ],
        caret_byte: 12,
    }
}

/// `WM_IME_*` drives the state machine and the clause underline drawing source correctly
/// (spec §8.2).
///
/// Automates the on-device check "IME clause underline". The CI runner has no IME
/// installed and `ImmGetCompositionStringW` returns nothing, so everything past the
/// IMM32 read (`EditorWindowHandler::apply_composition`) is called directly from the test.
/// The shape of the underline itself is covered by `edicore-render`'s golden comparisons,
/// so what is checked here is the wiring **message → state machine → drawing source**.
#[test]
fn ime_messages_drive_the_clause_underline_source() {
    let window = Window::create("edicore ime smoke", 640, 480).expect("create window");
    let _ = Window::pump_messages();
    let hwnd = window.hwnd();
    let handler = editor(&window, 20);

    // Put the composition start away from the origin to also check logical → layout conversion
    let origin = LayoutPos {
        row: LayoutRow(1),
        col: Column(3),
    };
    handler
        .borrow_mut()
        .view_mut()
        .apply(
            &ViewCommand::GoToLayoutPos {
                at: origin,
                select: false,
            },
            &mut NoClipboard,
        )
        .expect("move caret");

    // WM_IME_STARTCOMPOSITION: composition starts. No default handling (we draw it ourselves)
    // SAFETY: hwnd is valid.
    let handled = unsafe { SendMessageW(hwnd, WM_IME_STARTCOMPOSITION, WPARAM(0), LPARAM(0)) };
    assert_eq!(handled, LRESULT(0), "IME default drawing not suppressed");
    assert!(
        handler.borrow().ime().is_composing(),
        "composition did not start"
    );
    assert!(
        handler.borrow().ime_underlines().composition().is_none(),
        "must not draw an underline while the string is still empty"
    );

    // Update of the composition string (equivalent to GCS_COMPSTR in WM_IME_COMPOSITION)
    let doc_version = handler.borrow().view().document().version();
    handler
        .borrow_mut()
        .apply_composition(hwnd, composition_update());

    {
        let h = handler.borrow();
        let drawn = h
            .ime_underlines()
            .composition()
            .expect("composition was not passed to the clause underline source");
        assert_eq!(
            drawn.origin, origin,
            "composition start was not converted to a layout position"
        );
        assert_eq!(drawn.text, "にほんご");
        assert_eq!(drawn.clauses.len(), 2, "clauses were merged into one");
        assert_eq!(drawn.clauses[0].kind, ImeClauseKind::Converted);
        assert_eq!(drawn.clauses[1].kind, ImeClauseKind::TargetConverted);
        assert_eq!(drawn.caret_byte, 12);
        assert_eq!(
            h.view().document().version(),
            doc_version,
            "composition string entered the Document (violates spec §4.4)"
        );
    }

    // WM_CHAR during composition is swallowed (committing is WM_IME_COMPOSITION's job)
    // SAFETY: hwnd is valid.
    unsafe {
        SendMessageW(hwnd, WM_CHAR, WPARAM(u32::from('a') as usize), LPARAM(0));
    }
    assert_eq!(
        handler.borrow().view().document().version(),
        doc_version,
        "WM_CHAR during composition entered the text"
    );

    // The composition display does not break even if IMM32 returns nothing (no IME)
    // SAFETY: hwnd is valid. Sets the GCS_COMPSTR bit in lParam.
    unsafe {
        SendMessageW(hwnd, WM_IME_COMPOSITION, WPARAM(0), LPARAM(0x0008));
    }
    assert!(
        handler.borrow().ime_underlines().composition().is_some(),
        "must not clear the composition display just because IMM32 returned empty"
    );

    // WM_IME_ENDCOMPOSITION: the uncommitted part is discarded and the underline disappears
    // SAFETY: hwnd is valid.
    let handled = unsafe { SendMessageW(hwnd, WM_IME_ENDCOMPOSITION, WPARAM(0), LPARAM(0)) };
    assert_eq!(handled, LRESULT(0));
    assert!(!handler.borrow().ime().is_composing());
    assert!(
        handler.borrow().ime_underlines().composition().is_none(),
        "underline remains after composition ended"
    );
    assert_eq!(
        handler.borrow().view().document().version(),
        doc_version,
        "cancelled composition entered the text"
    );
}

/// The clipboard round-trips (spec §12 M4).
#[test]
fn clipboard_round_trips_unicode() {
    use edicore_view::Clipboard;

    let window = Window::create("edicore clipboard smoke", 200, 100).expect("create window");
    let _ = Window::pump_messages();

    let mut clip = edicore_win32::Win32Clipboard::new(window.hwnd());
    let text = "日本語 🎉 mixed\ttext";
    clip.set_text(text).expect("write to clipboard");
    assert_eq!(clip.get_text().expect("read"), text);

    // The empty string round-trips too
    clip.set_text("").expect("write empty string");
    assert_eq!(clip.get_text().expect("read"), "");
}
