//! The text document: an `edicore` view in a tab, with input, painting and
//! file handling. Features do not live here; they reach in through the
//! methods on [`TextDocument`].

use std::any::Any;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use desk_shell::{Action, Actions, DocumentView, Event, FileType};
use edicore_layout::{FontMetrics, LayoutRow};
use edicore_render::sources::{Caret as RenderCaret, Selection};
use edicore_render::{ClientPos, FrameParams, Viewport};
use edicore_text::{Document, LineEndingPolicy, LogicalPos};
use edicore_view::{Clipboard, ClipboardError, CommandOutcome, EditorView, ViewCommand};
use egui::{Event as InputEvent, FontId, ImeEvent, Sense};

use crate::encoding::{self, TextEncoding};
use crate::keys::{self, command_for_key};
use crate::shared::Shared;
use crate::target::EguiTarget;

/// Width of the overview strip at the right edge.
const OVERVIEW_WIDTH: i32 = 14;
/// The horizontal scrollbar under the text, when lines do not wrap.
const HSCROLL_HEIGHT: i32 = 12;
/// While typing, the widest line is counted again at most this often; in
/// between, only the lines on screen can make it wider.
const RECOUNT_WIDEST: Duration = Duration::from_millis(300);
/// Shortest thumb, so it stays easy to grab on a very long line.
const MIN_THUMB: f32 = 24.0;
/// Half a period of the caret blink.
const BLINK_MS: u128 = 530;

/// One frame's clipboard: egui hands over paste text as an event and takes
/// copy text as an output, rather than offering a clipboard to call.
#[derive(Default)]
struct FrameClipboard {
    incoming: String,
    outgoing: Option<String>,
}

impl Clipboard for FrameClipboard {
    fn get_text(&mut self) -> Result<String, ClipboardError> {
        Ok(std::mem::take(&mut self.incoming))
    }

    fn set_text(&mut self, text: &str) -> Result<(), ClipboardError> {
        self.outgoing = Some(text.to_string());
        Ok(())
    }
}

fn metrics_for(ui: &egui::Ui) -> (FontMetrics, FontId) {
    let size = egui::TextStyle::Monospace.resolve(ui.style()).size;
    let (cell, font_size) = grid_font_size(size, |s| {
        ui.fonts(|f| f.glyph_width(&FontId::monospace(s), '0'))
    });
    let font = FontId::monospace(font_size);
    let row = ui.fonts(|f| f.row_height(&font));
    let metrics = FontMetrics {
        line_height: (row + 3.0).ceil() as i32,
        char_width: cell as i32,
        baseline: row.ceil() as i32,
        dpi: 96,
    };
    (metrics, font)
}

/// A column width in whole pixels, and the font size whose advance is
/// exactly that. The engine's grid is integers; a font drawn at a size whose
/// advance is 7.7 px would drift off it a little more each character. Iosevka
/// (half an em) and Consolas (0.55 em) both land on whole pixels this way.
pub fn grid_font_size(size: f32, advance_at: impl Fn(f32) -> f32) -> (f32, f32) {
    let ratio = advance_at(100.0) / 100.0;
    if !(ratio.is_finite() && ratio > 0.0) {
        return ((size / 2.0).round().max(3.0), size);
    }
    let cell = (size * ratio).round().max(3.0);
    (cell, cell / ratio)
}

#[expect(clippy::struct_excessive_bools, reason = "legacy")]
pub struct TextDocument {
    view: EditorView,
    shared: Shared,
    title: String,
    path: Option<PathBuf>,
    encoding: TextEncoding,
    /// `Document::undo_state` when last saved: undo back to it and the
    /// document counts as unchanged again.
    saved_state: u64,
    /// New from text with nothing behind it: unsaved until saved.
    force_dirty: bool,
    disk_mtime: Option<SystemTime>,
    /// A change on disk the user is being asked about: its modification
    /// time. Cleared by an answer, a save or a reload.
    disk_question: Option<SystemTime>,
    open_warning: Option<String>,
    preedit: String,
    /// Composing text this document committed itself (on a click, or on leaving the tab or
    /// window). If the IME still commits the same text before composing anything new, it is
    /// dropped rather than typed twice.
    taken_preedit: Option<String>,
    /// The egui pass this document was last drawn in, to notice its tab being left.
    shown_pass: u64,
    wheel_rows: f32,
    wheel_cols: f32,
    /// Rows and columns a selection drag past the text's edge has yet to
    /// scroll: it scrolls at a speed, a fraction at a time.
    drag_rows: f32,
    drag_cols: f32,
    last_activity: Instant,
    pending_copy: Option<String>,
    /// Commands from outside a frame (menus) wait here for an event to emit.
    pending_outcome: CommandOutcome,
    /// Overview being dragged.
    dragging_overview: bool,
    /// The horizontal scrollbar is pressed: where its thumb was grabbed (x,
    /// in points) and the first column showing then. `None` for a press on
    /// the track, which pages instead.
    dragging_hbar: Option<Option<(f32, u32)>>,
    /// Whether the horizontal scrollbar shows this frame.
    hbar_shown: bool,
    /// Width in columns of the widest row, for the layout version it was
    /// worked out for.
    widest: u32,
    widest_version: u64,
    /// Counted over every row, rather than kept up from the rows on screen.
    widest_exact: bool,
    widest_counted_at: Option<Instant>,
    /// Names this document's crash copy, and stays the same across a
    /// recovery so the copy keeps following it.
    recovery_id: String,
}

/// Everything needed to bring an unsaved document back.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecoverySnapshot {
    pub id: String,
    pub title: String,
    pub path: Option<PathBuf>,
    pub encoding: String,
    pub text: String,
    /// Kept on purpose when the app closed (an untitled tab), so it comes
    /// back without asking. A copy without it was left by a crash or an
    /// unexpected end, and the next start asks whether to restore it.
    #[serde(default)]
    pub kept: bool,
}

fn new_recovery_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{nanos:x}-{:x}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// What a background load hands back.
pub struct LoadedText {
    pub path: PathBuf,
    pub document: Document,
    pub encoding: TextEncoding,
    pub lossy: bool,
    pub mtime: Option<SystemTime>,
}

/// Read and decode a file. Runs off the UI thread.
pub fn load_file(path: &Path) -> Result<LoadedText, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let decoded = encoding::decode(&bytes);
    Ok(LoadedText {
        path: path.to_path_buf(),
        document: Document::from_text(&decoded.text),
        encoding: decoded.encoding,
        lossy: decoded.lossy,
        mtime,
    })
}

fn title_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string_lossy().to_string())
}

/// Write beside the target and rename over it, so a failure part-way cannot
/// leave the user's file half-written.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let name = path
        .file_name()
        .ok_or_else(|| "The file has no name.".to_string())?;
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(".rustedit-tmp");
    let tmp = path.with_file_name(tmp_name);
    std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    if let Ok(meta) = std::fs::metadata(path) {
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

impl TextDocument {
    fn build(document: Document, shared: &Shared) -> EditorView {
        let metrics = FontMetrics {
            line_height: 18,
            char_width: 7,
            baseline: 14,
            dpi: 96,
        };
        let viewport = Viewport {
            width: 800,
            height: 600,
            gutter_width: edicore_render::gutter_width_for(document.line_count(), metrics, 3),
            ruler_height: 0,
            overview_width: OVERVIEW_WIDTH,
            scroll_row: 0,
            scroll_col: 0,
            metrics,
        };
        let config = {
            let shared = shared.borrow();
            shared.layout_config(shared.wrap, 80)
        };
        EditorView::with_document(document, config, metrics, viewport)
    }

    pub fn empty(title: &str, shared: Shared) -> Self {
        Self::from_document(Document::new(), title.to_string(), shared)
    }

    pub fn from_text(title: &str, text: &str, shared: Shared) -> Self {
        let mut doc = Self::from_document(Document::from_text(text), title.to_string(), shared);
        doc.force_dirty = true;
        doc
    }

    fn from_document(document: Document, title: String, shared: Shared) -> Self {
        let view = Self::build(document, &shared);
        let saved_state = view.document().undo_state();
        Self {
            view,
            shared,
            title,
            path: None,
            encoding: TextEncoding::Utf8,
            saved_state,
            force_dirty: false,
            disk_mtime: None,
            disk_question: None,
            open_warning: None,
            preedit: String::new(),
            taken_preedit: None,
            shown_pass: 0,
            wheel_rows: 0.0,
            wheel_cols: 0.0,
            drag_rows: 0.0,
            drag_cols: 0.0,
            last_activity: Instant::now(),
            pending_copy: None,
            pending_outcome: CommandOutcome::default(),
            dragging_overview: false,
            dragging_hbar: None,
            hbar_shown: false,
            widest: 0,
            widest_version: u64::MAX,
            widest_exact: false,
            widest_counted_at: None,
            recovery_id: new_recovery_id(),
        }
    }

    pub fn from_loaded(loaded: LoadedText, shared: Shared) -> Self {
        let mut doc = Self::from_document(loaded.document, title_of(&loaded.path), shared);
        doc.path = Some(loaded.path);
        doc.encoding = loaded.encoding;
        doc.disk_mtime = loaded.mtime;
        doc.open_warning = loaded.lossy.then(lossy_warning);
        doc
    }

    /// Convert every line ending to `target`, as one undo step, and use it for
    /// new lines from now on.
    pub fn convert_line_endings(&mut self, target: LineEndingPolicy) {
        let text = self.view.document().to_string();
        let converted = convert_line_endings(&text, target);
        if converted != text {
            self.replace_all_text(&converted);
        }
        self.view.set_line_endings(target);
        self.last_activity = Instant::now();
    }

    /// A copy of the unsaved state, if there is anything unsaved.
    pub fn recovery_snapshot(&self) -> Option<RecoverySnapshot> {
        self.is_dirty().then(|| RecoverySnapshot {
            id: self.recovery_id.clone(),
            title: self.title.clone(),
            path: self.path.clone(),
            encoding: self.encoding.label().to_string(),
            text: self.view.document().to_string(),
            kept: false,
        })
    }

    pub fn recovery_id(&self) -> &str {
        &self.recovery_id
    }

    /// The document as it was when its copy was taken: unsaved, and saving
    /// goes back to the file it came from.
    pub fn recovered(snapshot: RecoverySnapshot, shared: Shared) -> Self {
        let mut doc = Self::from_text(&snapshot.title, &snapshot.text, shared);
        doc.recovery_id = snapshot.id;
        doc.encoding = TextEncoding::ALL
            .into_iter()
            .find(|e| e.label() == snapshot.encoding)
            .unwrap_or(TextEncoding::Utf8);
        if let Some(path) = snapshot.path {
            // The file is whatever is on disk now; that is not "changed on
            // disk" news, the recovered text is the change.
            doc.disk_mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
            doc.path = Some(path);
        }
        doc
    }

    /// The file's modification time, when it has changed on disk since it
    /// was opened, saved or last taken in.
    pub fn disk_change(&self) -> Option<SystemTime> {
        let path = self.path.as_ref()?;
        let on_disk = std::fs::metadata(path).and_then(|m| m.modified()).ok()?;
        (Some(on_disk) != self.disk_mtime).then_some(on_disk)
    }

    /// The change on disk the user is being asked about, if any.
    pub fn disk_question(&self) -> Option<SystemTime> {
        self.disk_question
    }

    /// Note that the user is being asked about the change made at `mtime`.
    pub fn ask_about_disk_change(&mut self, mtime: SystemTime) {
        self.disk_question = Some(mtime);
    }

    /// The answer "keep my changes": the change on disk asked about counts
    /// as seen, so saving (by hand or automatically) writes over it. A later
    /// change on disk is a new question.
    pub fn keep_over_disk(&mut self) {
        if let Some(mtime) = self.disk_question.take() {
            self.disk_mtime = Some(mtime);
        }
        // The text now differs from the file however far it is undone.
        self.force_dirty = true;
    }

    /// Take in the file as it is on disk now, replacing the text as one undo
    /// step, so Ctrl+Z still brings the old text back. The caret and the
    /// scroll stay where they were, as far as the new text allows.
    pub fn take_disk_version(&mut self) -> Result<(), String> {
        let Some(path) = self.path.clone() else {
            return Err("The document has no file to reload from.".to_string());
        };
        let loaded = load_file(&path)?;
        let text = loaded.document.to_string();
        if text != self.view.document().to_string() {
            let caret = self.view.caret().pos;
            let top = self.view.viewport().scroll_row;
            self.view.break_undo_group();
            self.replace_all_text(&text);
            self.view.break_undo_group();
            let _ = self.view.select_range(caret, caret);
            let _ = self.view.scroll_to_row(top);
            self.forget_widest();
        }
        self.view.set_line_endings(loaded.document.line_endings());
        self.encoding = loaded.encoding;
        self.saved_state = self.view.document().undo_state();
        self.force_dirty = false;
        self.disk_mtime = loaded.mtime;
        self.disk_question = None;
        self.open_warning = loaded.lossy.then(lossy_warning);
        Ok(())
    }

    pub fn view(&self) -> &EditorView {
        &self.view
    }

    pub fn view_mut(&mut self) -> &mut EditorView {
        &mut self.view
    }

    pub fn encoding(&self) -> TextEncoding {
        self.encoding
    }

    /// Text being composed by the IME and not yet in the document.
    pub fn preedit(&self) -> &str {
        &self.preedit
    }

    /// Commit what the IME is composing where the caret is now, and have the IME drop it.
    /// Called before a click moves the caret, and when the tab or window is left, so the
    /// composition stays where it was typed.
    pub fn commit_preedit(&mut self) {
        if self.preedit.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.preedit);
        self.exec(&ViewCommand::InsertText(text.clone()));
        desk_shell::ime::cancel_composition();
        self.taken_preedit = Some(text);
    }

    /// Run an editing command from outside the input loop (a menu, a plugin).
    pub fn exec(&mut self, command: &ViewCommand) {
        let mut clipboard = FrameClipboard::default();
        if let Ok(outcome) = self.view.apply(command, &mut clipboard) {
            self.note_outcome(outcome);
        }
        if let Some(text) = clipboard.outgoing {
            self.pending_copy = Some(text);
        }
    }

    /// Select a range and bring it into view.
    pub fn select(&mut self, start: LogicalPos, end: LogicalPos) {
        let outcome = self.view.select_range(start, end);
        self.note_outcome(outcome);
    }

    /// Replace the selection, or insert at the caret when there is none.
    pub fn replace_selection(&mut self, text: &str) {
        self.exec(&ViewCommand::InsertText(text.to_string()));
    }

    /// Replace the whole document as one undo step.
    pub fn replace_all_text(&mut self, text: &str) {
        let doc = self.view.document();
        let last = edicore_text::LogicalLine(doc.line_count().saturating_sub(1));
        let line: String = doc.line(last).into();
        let end = LogicalPos {
            line: last,
            byte: edicore_text::ByteOffset(u32::try_from(line.len()).unwrap_or(u32::MAX)),
        };
        let start = LogicalPos {
            line: edicore_text::LogicalLine(0),
            byte: edicore_text::ByteOffset(0),
        };
        self.view.replace_range(start, end, text);
        self.note_outcome(CommandOutcome {
            edited: true,
            caret_moved: true,
            ..CommandOutcome::default()
        });
    }

    fn note_outcome(&mut self, outcome: CommandOutcome) {
        self.pending_outcome = self.pending_outcome.merged(outcome);
        self.last_activity = Instant::now();
    }

    fn flush_outcome(&mut self, actions: &mut Actions) {
        let outcome = std::mem::take(&mut self.pending_outcome);
        if outcome.edited {
            actions.emit(Event::Edited);
        }
        if outcome.edited || outcome.caret_moved || outcome.selection_changed {
            actions.emit(Event::CursorMoved);
        }
    }

    fn apply(&mut self, command: &ViewCommand, clipboard: &mut FrameClipboard) {
        let scroll = !matches!(command, ViewCommand::ScrollLines(_));
        if let Ok(outcome) = self.view.apply(command, clipboard) {
            let moved = outcome.edited || outcome.caret_moved;
            self.note_outcome(outcome);
            if scroll && moved {
                let scrolled = self.view.scroll_to_caret();
                self.note_outcome(scrolled);
            }
        }
    }

    fn handle_keyboard(&mut self, ui: &egui::Ui) {
        let events = ui.input(|i| i.events.clone());
        let mut clipboard = FrameClipboard::default();
        // Shift+Space over several lines unindents; the space it also types is dropped.
        let mut swallow_space = false;
        for event in events {
            match event {
                InputEvent::Text(text) if swallow_space && keys::is_space(&text) => {
                    swallow_space = false;
                }
                InputEvent::Text(text) if self.preedit.is_empty() => {
                    self.apply(&keys::command_for_text(text), &mut clipboard);
                }
                InputEvent::Key {
                    key: egui::Key::Space,
                    pressed: true,
                    modifiers,
                    ..
                } if self.preedit.is_empty()
                    && modifiers.shift
                    && !(modifiers.command || modifiers.ctrl || modifiers.alt)
                    && self.view.selection_spans_lines() =>
                {
                    swallow_space = true;
                    let command = ViewCommand::Unindent(keys::SPACES.to_string());
                    self.apply(&command, &mut clipboard);
                }
                InputEvent::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } if self.preedit.is_empty() => {
                    if let Some(command) = command_for_key(key, modifiers) {
                        self.apply(&command, &mut clipboard);
                    }
                }
                InputEvent::Copy => self.apply(&ViewCommand::Copy, &mut clipboard),
                InputEvent::Cut => self.apply(&ViewCommand::Cut, &mut clipboard),
                InputEvent::Paste(text) => {
                    clipboard.incoming = text;
                    self.apply(&ViewCommand::Paste, &mut clipboard);
                }
                InputEvent::Ime(ImeEvent::Preedit(text)) => {
                    if !text.is_empty() {
                        self.taken_preedit = None;
                    }
                    self.preedit = text;
                }
                InputEvent::Ime(ImeEvent::Commit(text)) => {
                    self.preedit.clear();
                    if self.taken_preedit.take().as_ref() != Some(&text) {
                        self.apply(&keys::command_for_text(text), &mut clipboard);
                    }
                }
                InputEvent::Ime(ImeEvent::Disabled) => {
                    self.preedit.clear();
                    self.taken_preedit = None;
                }
                _ => {}
            }
        }
        if let Some(text) = clipboard.outgoing {
            self.pending_copy = Some(text);
        }
    }

    fn handle_pointer(&mut self, ui: &egui::Ui, rect: egui::Rect, resp: &egui::Response) {
        let mut clipboard = FrameClipboard::default();
        let client = |pos: egui::Pos2| ClientPos {
            x: (pos.x - rect.left()) as i32,
            y: (pos.y - rect.top()) as i32,
        };
        let overview = self.view.viewport().overview_rect();
        let press = ui.input(|i| i.pointer.primary_pressed());
        if let Some(pos) = resp.interact_pointer_pos() {
            let at = client(pos);
            let local = pos - rect.min.to_vec2();
            let on_hbar = (press || self.dragging_hbar.is_some())
                && at.x < overview.x
                && self.handle_hbar(ui, local, press);
            if press {
                self.dragging_overview = !on_hbar && at.x >= overview.x;
            }
            if on_hbar {
                // The scrollbar took it.
            } else if self.dragging_overview {
                if ui.input(|i| i.pointer.primary_down()) {
                    let total = self.view.snapshot().row_count();
                    let capacity = self.view.viewport().visible_row_capacity();
                    let fraction = (at.y as f32 / overview.h.max(1) as f32).clamp(0.0, 1.0);
                    let row = (fraction * total as f32) as u32;
                    let outcome = self.view.scroll_to_row(row.saturating_sub(capacity / 2));
                    self.note_outcome(outcome);
                }
            } else if resp.triple_clicked() {
                self.apply(&ViewCommand::SelectLineAt { at }, &mut clipboard);
            } else if resp.double_clicked() {
                self.apply(&ViewCommand::SelectWordAt { at }, &mut clipboard);
            } else if press && ui.rect_contains_pointer(rect) {
                let select = ui.input(|i| i.modifiers.shift);
                self.apply(&ViewCommand::ClickAt { at, select }, &mut clipboard);
            } else if resp.dragged() {
                let dt = ui.input(|i| i.stable_dt).min(MAX_DRAG_STEP_SECS);
                if self.scroll_past_edge(at, dt) {
                    // The pointer may stay still: keep going without it.
                    ui.ctx().request_repaint();
                }
                let at = self.inside_text_area(at);
                self.apply(&ViewCommand::DragTo { at }, &mut clipboard);
            }
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            self.dragging_overview = false;
            self.drag_rows = 0.0;
            self.drag_cols = 0.0;
        }

        if ui.rect_contains_pointer(rect) {
            let (delta, shift) = ui.input(|i| (i.raw_scroll_delta, i.modifiers.shift));
            let metrics = self.view.viewport().metrics;
            // A sideways wheel, or Shift with an ordinary one.
            let (dx, dy) = if shift {
                (delta.y, 0.0)
            } else {
                (delta.x, delta.y)
            };
            self.wheel_rows += -dy / metrics.line_height as f32;
            self.wheel_cols += -dx / metrics.char_width as f32;
            let rows = self.wheel_rows.trunc();
            let cols = self.wheel_cols.trunc();
            if rows != 0.0 {
                self.wheel_rows -= rows;
                let outcome = self
                    .view
                    .apply(&ViewCommand::ScrollLines(rows as i32), &mut clipboard);
                if let Ok(outcome) = outcome {
                    self.pending_outcome = self.pending_outcome.merged(outcome);
                }
            }
            if cols != 0.0 {
                self.wheel_cols -= cols;
                self.view.scroll_columns(cols as i32);
            }
        }
    }

    /// A selection drag with the pointer past the text's edge scrolls that
    /// way, faster the further out it is. True while it is scrolling.
    fn scroll_past_edge(&mut self, at: ClientPos, dt: f32) -> bool {
        let vp = self.view.viewport();
        let area = vp.text_area_rect();
        let line = vp.metrics.line_height.max(1) as f32;
        let char_w = vp.metrics.char_width.max(1) as f32;
        let rows = edge_scroll_speed(at.y as f32, area.y as f32, (area.y + area.h) as f32, line);
        let cols = edge_scroll_speed(at.x as f32, area.x as f32, (area.x + area.w) as f32, char_w);
        if rows == 0.0 {
            self.drag_rows = 0.0;
        }
        if cols == 0.0 {
            self.drag_cols = 0.0;
        }
        if rows == 0.0 && cols == 0.0 {
            return false;
        }
        self.drag_rows += rows * dt;
        self.drag_cols += cols * dt;
        let whole_rows = self.drag_rows.trunc();
        if whole_rows != 0.0 {
            self.drag_rows -= whole_rows;
            let top = i64::from(self.view.viewport().scroll_row) + whole_rows as i64;
            let outcome = self
                .view
                .scroll_to_row(u32::try_from(top.max(0)).unwrap_or(0));
            self.note_outcome(outcome);
        }
        let whole_cols = self.drag_cols.trunc();
        if whole_cols != 0.0 {
            self.drag_cols -= whole_cols;
            let outcome = self.view.scroll_columns(whole_cols as i32);
            self.note_outcome(outcome);
        }
        true
    }

    /// The nearest point inside the rows and columns in view: dragging past
    /// the edge selects up to it, and the scrolling brings more in.
    fn inside_text_area(&self, at: ClientPos) -> ClientPos {
        let vp = self.view.viewport();
        let area = vp.text_area_rect();
        let line = vp.metrics.line_height.max(1);
        let rows = i32::try_from(vp.visible_row_capacity().max(1)).unwrap_or(1);
        let bottom = (area.y + rows * line).min(area.y + area.h).max(area.y + 1);
        ClientPos {
            x: at.x.clamp(area.x, (area.x + area.w - 1).max(area.x)),
            y: at.y.clamp(area.y, bottom - 1),
        }
    }

    /// Client position of the caret's top-left, in points from the widget.
    fn caret_offset(&self) -> egui::Vec2 {
        let vp = self.view.viewport();
        let pos = self.view.caret_layout_pos();
        let text = vp.text_area_rect();
        let col = i64::from(pos.col.0) - i64::from(vp.scroll_col);
        let row = i64::from(pos.row.0) - i64::from(vp.scroll_row);
        egui::vec2(
            text.x as f32 + col as f32 * vp.metrics.char_width as f32,
            text.y as f32 + row as f32 * vp.metrics.line_height as f32,
        )
    }

    fn sync_sources(&self, focused: bool) {
        let shared = self.shared.borrow();
        let selection = self
            .view
            .selection()
            .map(|(start, end)| Selection::Normal { start, end });
        shared.selection.set_selection(selection);
        shared.caret.set_carets(vec![RenderCaret {
            pos: self.view.caret_layout_pos(),
            primary: true,
            overwrite: self.view.overwrite(),
        }]);
        let blink_on = (self.last_activity.elapsed().as_millis() / BLINK_MS).is_multiple_of(2);
        shared.caret.set_blink_visible(focused && blink_on);
    }

    /// Font, wrapping and size as the window drawing it has them: wrapping
    /// is the window's own choice ([`crate::shared::WRAP_FLAG`]).
    fn sync_layout(
        &mut self,
        ui: &egui::Ui,
        rect: egui::Rect,
        window: &desk_shell::WindowFlags,
    ) -> FontId {
        let (metrics, font) = metrics_for(ui);
        if self.view.viewport().metrics != metrics {
            self.view.set_metrics(metrics);
        }
        ui.fonts(|fonts| self.shared.borrow_mut().measure_ambiguous(fonts, &font));
        let config = {
            let current = *self.view.snapshot().config();
            let shared = self.shared.borrow();
            shared.layout_config(shared.wraps_in(window), current.window_columns)
        };
        if *self.view.snapshot().config() != config {
            self.view.set_layout_config(config);
        }
        self.view.set_ruler_visible(false);
        // Whole rows only: a part-row at the bottom would count as visible and
        // leave the caret half cut off when typing on the last line.
        let line_height = self.view.viewport().metrics.line_height.max(1);
        // Lines wider than the window, and not wrapped: a scrollbar under
        // the text, which then has that much less height.
        self.hbar_shown = self.needs_hbar(rect.width() as i32);
        let bar = if self.hbar_shown { HSCROLL_HEIGHT } else { 0 };
        let rows = (rect.height() as i32 - bar).max(0) / line_height;
        self.view.resize(rect.width() as i32, rows * line_height);
        font
    }

    fn forget_widest(&mut self) {
        self.widest_version = u64::MAX;
        self.widest_exact = false;
        self.widest_counted_at = None;
    }

    /// Columns in the widest row. Counting every row is cheap enough now and
    /// then, but not on every keystroke of a large file: in between, only the
    /// rows on screen (where the typing is) can make it wider.
    fn widest_cols(&mut self) -> u32 {
        let snapshot = self.view.snapshot();
        let version = snapshot.layout_version();
        if version == self.widest_version && self.widest_exact {
            return self.widest;
        }
        let due = self
            .widest_counted_at
            .is_none_or(|at| at.elapsed() >= RECOUNT_WIDEST);
        if due {
            self.widest = snapshot
                .iter_rows()
                .map(|r| r.width_cols)
                .max()
                .unwrap_or(0);
            self.widest_version = version;
            self.widest_exact = true;
            self.widest_counted_at = Some(Instant::now());
        } else if version != self.widest_version {
            let rows = self.view.viewport().visible_rows(snapshot.row_count());
            let on_screen = snapshot
                .iter_rows_in(rows)
                .map(|r| r.width_cols)
                .max()
                .unwrap_or(0);
            self.widest = self.widest.max(on_screen);
            self.widest_version = version;
            self.widest_exact = false;
            // Come back for the exact count once the typing pauses.
            if let Some(ctx) = &self.shared.borrow().ctx {
                ctx.request_repaint_after(RECOUNT_WIDEST);
            }
        }
        self.widest
    }

    /// Columns that fit across the text area of a view `width` wide.
    fn columns_across(&self, width: i32) -> u32 {
        let vp = self.view.viewport();
        let text = (width - vp.gutter_width - vp.overview_width).max(0);
        u32::try_from(text / vp.metrics.char_width.max(1)).unwrap_or(0)
    }

    fn needs_hbar(&mut self, width: i32) -> bool {
        if self.view.snapshot().config().is_wrapped() {
            return false;
        }
        let across = self.columns_across(width);
        // One more than the widest line: the caret sits after its end.
        self.widest_cols() + 1 > across || self.view.viewport().scroll_col > 0
    }

    /// The scrollbar's track and thumb, in points from the view's top-left:
    /// `(track, thumb, content columns, columns showing)`.
    fn hbar_geometry(&mut self) -> Option<(egui::Rect, egui::Rect, u32, u32)> {
        if !self.hbar_shown {
            return None;
        }
        let widest = self.widest_cols();
        let vp = self.view.viewport();
        let text = vp.text_area_rect();
        let track = egui::Rect::from_min_size(
            egui::pos2(text.x as f32, vp.height as f32),
            egui::vec2(text.w as f32, HSCROLL_HEIGHT as f32),
        );
        let across = vp.visible_column_capacity();
        let (x, w, content) = hbar_thumb(track.width(), widest + 1, across, vp.scroll_col);
        let thumb = egui::Rect::from_min_size(
            egui::pos2(track.left() + x, track.top()),
            egui::vec2(w, track.height()),
        );
        Some((track, thumb, content, across))
    }

    fn scroll_to_column(&mut self, col: u32) {
        let now = self.view.viewport().scroll_col;
        let delta = i64::from(col) - i64::from(now);
        let delta = i32::try_from(delta).unwrap_or(if delta < 0 { i32::MIN } else { i32::MAX });
        if delta != 0 {
            self.view.scroll_columns(delta);
        }
    }

    /// A press or drag on the horizontal scrollbar. True when it took the
    /// pointer, so the text does not see it.
    fn handle_hbar(&mut self, ui: &egui::Ui, at: egui::Pos2, press: bool) -> bool {
        let Some((track, thumb, content, across)) = self.hbar_geometry() else {
            self.dragging_hbar = None;
            return false;
        };
        if press {
            if !track.expand2(egui::vec2(0.0, 2.0)).contains(at) {
                self.dragging_hbar = None;
                return false;
            }
            if thumb.contains(at) {
                self.dragging_hbar = Some(Some((at.x, self.view.viewport().scroll_col)));
            } else {
                // The track either side of the thumb: a page that way.
                self.dragging_hbar = Some(None);
                let now = self.view.viewport().scroll_col;
                let page = across.saturating_sub(1).max(1);
                let col = if at.x < thumb.left() {
                    now.saturating_sub(page)
                } else {
                    (now + page).min(content.saturating_sub(across))
                };
                self.scroll_to_column(col);
            }
            return true;
        }
        let Some(grab) = self.dragging_hbar else {
            return false;
        };
        if !ui.input(|i| i.pointer.primary_down()) {
            self.dragging_hbar = None;
            return true;
        }
        if let Some((grab_x, start)) = grab {
            let col = hbar_column_for(
                at.x - grab_x,
                track.width(),
                thumb.width(),
                content,
                across,
                start,
            );
            self.scroll_to_column(col);
        }
        true
    }

    fn paint(&mut self, ui: &egui::Ui, rect: egui::Rect, font: FontId) {
        // The engine works out what changed for the benefit of Direct2D. egui
        // repaints from scratch, so that bookkeeping is simply dropped.
        let _ = self.view.take_invalidation();
        let params_line = self.view.caret().pos.line;
        let params_col = self.view.caret_layout_pos().col;
        let snapshot = self.view.snapshot().clone();
        let mut shared = self.shared.borrow_mut();
        let palette = shared.palette();
        let params = FrameParams {
            active_line: Some(params_line),
            caret_col: Some(params_col),
            ..FrameParams::default()
        };
        let mut target = EguiTarget::new(
            ui.painter_at(rect),
            rect.min,
            font,
            self.view.viewport().metrics.line_height,
            palette.ink,
        );
        if shared.display.control_chars {
            target = target.show_control_chars(palette.warn);
        }
        shared
            .renderer()
            .render(&snapshot, self.view.viewport(), &params, &mut target);

        // Marks as density, the same as the log view: one mark a pixel would
        // turn the whole strip one colour on a busy search.
        let strip = self.view.viewport().overview_rect();
        let strip_rect = egui::Rect::from_min_size(
            rect.min + egui::vec2(strip.x as f32, strip.y as f32),
            egui::vec2(strip.w as f32, rect.height() - strip.y as f32),
        );
        let total = snapshot.row_count();
        let bins = shared.overview_bins(strip_rect.height() as usize, total);
        let painter = ui.painter_at(rect);
        painter.rect_filled(strip_rect, 0.0, palette.panel);
        let most = bins.iter().copied().max().unwrap_or(0);
        if most > 0 {
            let scale = ((most + 1) as f32).ln();
            let inner = strip_rect.shrink2(egui::vec2(2.0, 0.0));
            for (i, &count) in bins.iter().enumerate() {
                if count > 0 {
                    let strength = ((count + 1) as f32).ln() / scale;
                    let y = strip_rect.top() + i as f32;
                    painter.rect_filled(
                        egui::Rect::from_x_y_ranges(inner.x_range(), y..=y + 1.0),
                        0.0,
                        desk_ui::theme::with_alpha(palette.hit, (60.0 + 195.0 * strength) as u8),
                    );
                }
            }
        }
        if total > 0 {
            let vp = self.view.viewport();
            let height = strip_rect.height();
            let top = strip_rect.top() + vp.scroll_row as f32 / total as f32 * height;
            let shown = vp.visible_row_capacity() as f32 / total as f32 * height;
            let window = egui::Rect::from_x_y_ranges(
                strip_rect.x_range(),
                top..=(top + shown.max(8.0)).min(strip_rect.bottom()),
            )
            .shrink2(egui::vec2(1.0, 0.0));
            painter.rect_filled(window, 1.0, desk_ui::theme::with_alpha(palette.ink, 36));
            painter.rect_stroke(
                window,
                1.0,
                egui::Stroke::new(1.0_f32, desk_ui::theme::with_alpha(palette.ink, 150)),
                egui::StrokeKind::Inside,
            );
        }
    }

    fn paint_hbar(&mut self, ui: &egui::Ui, rect: egui::Rect) {
        let Some((track, thumb, _, _)) = self.hbar_geometry() else {
            return;
        };
        let palette = self.shared.borrow().palette();
        let painter = ui.painter_at(rect);
        let offset = rect.min.to_vec2();
        // The whole strip, the corner under the line numbers included.
        let strip = egui::Rect::from_x_y_ranges(
            rect.left()..=rect.left() + track.right(),
            rect.top() + track.top()..=rect.top() + track.bottom(),
        );
        painter.rect_filled(strip, 0.0, palette.panel);
        let thumb = thumb.translate(offset).shrink2(egui::vec2(0.0, 2.0));
        let hot =
            self.dragging_hbar.is_some_and(|g| g.is_some()) || ui.rect_contains_pointer(thumb);
        let alpha = if hot { 150 } else { 80 };
        painter.rect_filled(thumb, 3.0, desk_ui::theme::with_alpha(palette.ink, alpha));
    }

    /// Text being composed is not in the document: it is drawn over the caret
    /// until the IME commits it.
    fn paint_preedit(&self, ui: &egui::Ui, rect: egui::Rect, font: &FontId) {
        if self.preedit.is_empty() {
            return;
        }
        let palette = self.shared.borrow().palette();
        let line_height = self.view.viewport().metrics.line_height as f32;
        let at = rect.min + self.caret_offset();
        let galley = ui
            .painter()
            .layout_no_wrap(self.preedit.clone(), font.clone(), palette.ink);
        let area = egui::Rect::from_min_size(at, egui::vec2(galley.size().x, line_height));
        let painter = ui.painter_at(rect);
        painter.rect_filled(area, 0.0, palette.raised);
        painter.galley(at, galley, palette.ink);
        painter.hline(
            area.x_range(),
            area.bottom() - 1.0,
            egui::Stroke::new(1.0_f32, palette.accent),
        );
    }

    fn show_context_menu(&self, resp: &egui::Response, actions: &mut Actions) {
        let items = actions.context_items().to_vec();
        if items.is_empty() {
            return;
        }
        resp.context_menu(|ui| {
            for item in items {
                if ui.button(item.title).clicked() {
                    actions.push(Action::RunCommand(item.id));
                    actions.push(Action::FocusDocument);
                    ui.close_menu();
                }
            }
        });
    }
}

/// The horizontal scrollbar's thumb on a track `track` points wide, for rows
/// up to `widest` columns, `across` of them showing from column `scroll`:
/// `(left, width, content columns)`. Content stretches to cover a scroll past
/// the widest row, so the thumb never leaves the track.
pub fn hbar_thumb(track: f32, widest: u32, across: u32, scroll: u32) -> (f32, f32, u32) {
    let content = widest.max(scroll.saturating_add(across)).max(1);
    let width = (track * across as f32 / content as f32).clamp(MIN_THUMB.min(track), track);
    let room = content.saturating_sub(across);
    let left = if room == 0 {
        0.0
    } else {
        (track - width) * scroll as f32 / room as f32
    };
    (left, width, content)
}

/// The first column to show while the thumb, grabbed when `start` was first,
/// has been dragged `dx` points.
#[expect(clippy::too_many_arguments, reason = "legacy")]
pub fn hbar_column_for(
    dx: f32,
    track: f32,
    thumb: f32,
    content: u32,
    across: u32,
    start: u32,
) -> u32 {
    let room = content.saturating_sub(across);
    let travel = (track - thumb).max(1.0);
    let col = start as f32 + dx / travel * room as f32;
    (col.round().max(0.0) as u32).min(room)
}

/// Where the IME should put its windows: the caret's line.
///
/// ⚠ Not the editor's rect. egui-winit hands `rect`, not `cursor_rect`, to the
/// OS, and on Windows winit then places the candidate list *outside* that area
/// and the composition at its bottom edge: for a full-window editor, nowhere
/// near the text being typed.
pub fn ime_area(
    editor: egui::Rect,
    caret: egui::Vec2,
    metrics: FontMetrics,
) -> egui::output::IMEOutput {
    let line = egui::Rect::from_min_size(
        editor.min + caret,
        egui::vec2(metrics.char_width.max(1) as f32, metrics.line_height as f32),
    )
    .intersect(editor);
    egui::output::IMEOutput {
        rect: line,
        cursor_rect: line,
    }
}

fn line_ending_label(policy: LineEndingPolicy) -> &'static str {
    match policy {
        LineEndingPolicy::Crlf => "CRLF",
        LineEndingPolicy::Lf => "LF",
        LineEndingPolicy::Cr => "CR",
        LineEndingPolicy::Mixed => "Mixed",
        _ => "Other",
    }
}

/// `text` with every CR LF, CR and LF made `target`. Other kinds of line
/// break (form feed and the like) are content, and are left alone.
pub fn convert_line_endings(text: &str, target: LineEndingPolicy) -> String {
    let unified = text.replace("\r\n", "\n").replace('\r', "\n");
    match target {
        LineEndingPolicy::Crlf => unified.replace('\n', "\r\n"),
        LineEndingPolicy::Cr => unified.replace('\n', "\r"),
        _ => unified,
    }
}

fn lossy_warning() -> String {
    "Some bytes in this file are not valid text and show as �. Saving will change them.".to_string()
}

impl TextDocument {
    /// The first line with text in it, trimmed and cut short, while the
    /// document has no file: what an untitled tab is called, as in Notepad.
    fn first_line_name(&self) -> Option<String> {
        if self.path.is_some() {
            return None;
        }
        let doc = self.view.document();
        (0..doc.line_count().min(FIRST_LINE_SCAN))
            .map(|i| doc.line(edicore_text::LogicalLine(i)))
            .find_map(|line| name_from_line(line.chars()))
    }
}

/// How far down an untitled document is searched for a line to name it by.
const FIRST_LINE_SCAN: u32 = 100;
/// Longest name taken from the first line, in characters.
const FIRST_LINE_CHARS: usize = 40;

/// A tab name from one line: surrounding whitespace dropped, runs of
/// whitespace (tabs included) as one space, at most [`FIRST_LINE_CHARS`].
/// `None` for a blank line.
fn name_from_line(chars: impl Iterator<Item = char>) -> Option<String> {
    let mut name = String::new();
    let mut count = 0;
    let mut gap = false;
    for c in chars.skip_while(|c| c.is_whitespace() || *c == '\u{feff}') {
        if c.is_whitespace() || c.is_control() {
            gap = true;
            continue;
        }
        if count + usize::from(gap) >= FIRST_LINE_CHARS {
            name.push('…');
            return Some(name);
        }
        if gap {
            name.push(' ');
            count += 1;
            gap = false;
        }
        name.push(c);
        count += 1;
    }
    (!name.is_empty()).then_some(name)
}

/// A file name to offer when saving an untitled document: the name taken
/// from its first line, without the characters Windows refuses in a file
/// name, plus `.txt`.
fn file_name_from(name: &str) -> Option<String> {
    let cleaned: String = name
        .trim_end_matches('…')
        .chars()
        .map(|c| if r#"\/:*?"<>|"#.contains(c) { ' ' } else { c })
        .collect();
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    // Windows drops trailing dots and spaces from a file name.
    let cleaned = cleaned.trim_end_matches(['.', ' ']);
    (!cleaned.is_empty()).then(|| format!("{cleaned}.txt"))
}

/// The type text documents are saved as by default and the open dialog can narrow to.
#[must_use]
pub fn text_files() -> FileType {
    FileType::new("Text files", &["txt"])
}

impl DocumentView for TextDocument {
    fn title(&self) -> String {
        self.first_line_name().unwrap_or_else(|| self.title.clone())
    }

    fn given_title(&self) -> String {
        self.title.clone()
    }

    fn poll(&mut self, ctx: &egui::Context, actions: &mut Actions) {
        // Not drawn last pass: its tab was left, so what was being composed stays here.
        if !self.preedit.is_empty() && self.shown_pass + 1 < ctx.cumulative_pass_nr() {
            self.commit_preedit();
            self.flush_outcome(actions);
        }
    }

    fn file_types(&self) -> Vec<FileType> {
        vec![text_files()]
    }

    fn suggested_file_name(&self) -> Option<String> {
        match &self.path {
            Some(path) => path.file_name().map(|n| n.to_string_lossy().to_string()),
            None => self.first_line_name().and_then(|n| file_name_from(&n)),
        }
    }

    fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn is_dirty(&self) -> bool {
        // An Untitled tab typed in and emptied again holds nothing to lose.
        if self.path.is_none() && self.view.document().len_bytes() == 0 {
            return false;
        }
        self.force_dirty || self.view.document().undo_state() != self.saved_state
    }

    fn can_save(&self) -> bool {
        true
    }

    fn save(&mut self, path: Option<&Path>) -> Result<(), String> {
        let target = path
            .map(Path::to_path_buf)
            .or_else(|| self.path.clone())
            .ok_or_else(|| "The document has no file name.".to_string())?;
        let text = self.view.document().to_string();
        let bytes = encoding::encode(&text, self.encoding).map_err(|c| {
            format!(
                "{} cannot hold the character “{c}”. Choose UTF-8 in the status bar, then save.",
                self.encoding
            )
        })?;
        write_atomic(&target, &bytes)?;
        self.title = title_of(&target);
        self.path = Some(target.clone());
        self.saved_state = self.view.document().undo_state();
        self.view.break_undo_group();
        self.force_dirty = false;
        self.disk_mtime = std::fs::metadata(&target).and_then(|m| m.modified()).ok();
        self.disk_question = None;
        self.open_warning = None;
        Ok(())
    }

    fn follow_move(&mut self, to: &Path) -> bool {
        self.title = title_of(to);
        self.path = Some(to.to_path_buf());
        // A rename keeps the file's time, so a later change on disk still
        // shows; read it again in case the new place is another drive.
        if let Ok(mtime) = std::fs::metadata(to).and_then(|m| m.modified()) {
            self.disk_mtime = Some(mtime);
        }
        true
    }

    fn reload(&mut self) -> Result<(), String> {
        let Some(path) = self.path.clone() else {
            return Err("The document has no file to reload from.".to_string());
        };
        let loaded = load_file(&path)?;
        self.view = Self::build(loaded.document, &self.shared);
        self.forget_widest();
        self.encoding = loaded.encoding;
        self.saved_state = self.view.document().undo_state();
        self.force_dirty = false;
        self.disk_mtime = loaded.mtime;
        self.disk_question = None;
        self.open_warning = loaded.lossy.then(lossy_warning);
        Ok(())
    }

    fn show(&mut self, ui: &mut egui::Ui, take_focus: bool, actions: &mut Actions) {
        self.shared.borrow_mut().ctx = Some(ui.ctx().clone());
        if let Some(warning) = self.open_warning.take() {
            actions.error(warning);
        }

        self.shown_pass = ui.ctx().cumulative_pass_nr();

        let rect = ui.available_rect_before_wrap();
        let id = ui.id().with("text_document");
        let resp = ui.interact(rect, id, Sense::click_and_drag());
        if take_focus || resp.clicked() || resp.drag_started() {
            resp.request_focus();
        }
        let focused = resp.has_focus();
        // A composition is committed where it is before anything moves the caret under it: a
        // mouse press anywhere, the window losing focus, or the keyboard going elsewhere.
        let pressed = ui.input(|i| i.pointer.any_pressed());
        let window_focused = ui.input(|i| i.focused);
        if pressed || !window_focused || !focused {
            self.commit_preedit();
        }
        if focused {
            // Tab and the arrows belong to the text, not to focus navigation.
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: false,
                    },
                );
            });
        }

        let font = self.sync_layout(ui, rect, actions.window());
        if focused {
            self.handle_keyboard(ui);
        }
        self.handle_pointer(ui, rect, &resp);
        self.show_context_menu(&resp, actions);
        if resp.hovered() {
            let over_text = resp.hover_pos().is_some_and(|p| {
                let text = self.view.viewport().text_area_rect();
                let x = (p.x - rect.left()) as i32;
                let y = (p.y - rect.top()) as i32;
                // Not over the scrollbar under the text.
                x >= text.x && x < text.x + text.w && y < text.y + text.h
            });
            if over_text {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
            }
        }

        if let Some(text) = self.pending_copy.take() {
            ui.ctx().copy_text(text);
        }

        self.sync_sources(focused);
        self.paint(ui, rect, font.clone());
        self.paint_hbar(ui, rect);
        self.paint_preedit(ui, rect, &font);

        if focused {
            let ime = ime_area(rect, self.caret_offset(), self.view.viewport().metrics);
            ui.ctx().output_mut(|o| o.ime = Some(ime));
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(BLINK_MS as u64));
        }

        self.flush_outcome(actions);
    }

    fn status(&mut self, ui: &mut egui::Ui, _actions: &mut Actions) {
        let mut choice = None;
        let can_reopen = self.can_reopen();
        ui.menu_button(self.encoding.label(), |ui| {
            if self.path.is_some() {
                desk_ui::theme::section_label(ui, "Reopen with");
                for encoding in TextEncoding::ALL {
                    let item = ui
                        .add_enabled(can_reopen, egui::Button::new(encoding.label()))
                        .on_disabled_hover_text("Save or undo the changes first");
                    if item.clicked() {
                        choice = Some(EncodingChoice::Reopen(encoding));
                        ui.close_menu();
                    }
                }
                ui.separator();
            }
            desk_ui::theme::section_label(ui, "Save with");
            for encoding in TextEncoding::ALL {
                if ui
                    .radio(self.encoding == encoding, encoding.label())
                    .clicked()
                {
                    choice = Some(EncodingChoice::Save(encoding));
                    ui.close_menu();
                }
            }
        })
        .response
        .on_hover_text("Encoding: reopen the file as another, or save in another");
        match choice {
            Some(EncodingChoice::Reopen(encoding)) => match self.reopen_with(encoding) {
                Ok(()) => _actions.emit(Event::Edited),
                Err(e) => _actions.error(e),
            },
            Some(EncodingChoice::Save(encoding)) => self.save_with(encoding),
            None => {}
        }
        ui.separator();
        let current = self.view.document().line_endings();
        let mut convert = None;
        ui.menu_button(line_ending_label(current), |ui| {
            for target in [LineEndingPolicy::Lf, LineEndingPolicy::Crlf] {
                let label = match target {
                    LineEndingPolicy::Crlf => "CRLF (Windows)",
                    _ => "LF (Unix, macOS)",
                };
                if ui.radio(current == target, label).clicked() {
                    convert = Some(target);
                    ui.close_menu();
                }
            }
        })
        .response
        .on_hover_text("Line endings. Choose one to convert the whole file");
        if let Some(target) = convert
            && target != current
        {
            self.convert_line_endings(target);
            self.flush_outcome(_actions);
        }
        ui.separator();
        ui.label(self.code_at_caret())
            .on_hover_text("The character at the caret");
        ui.separator();
        let caret = self.view.caret();
        ui.label(format!(
            "Ln {}, Col {}",
            desk_ui::theme::format_count(u64::from(caret.pos.line.0) + 1),
            u64::from(self.view.caret_layout_pos().col.0) + 1
        ));
        if self.view.overwrite() {
            ui.separator();
            ui.label("Overwrite");
        }
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

enum EncodingChoice {
    Reopen(TextEncoding),
    Save(TextEncoding),
}

impl TextDocument {
    /// Reopening replaces the text, so it waits until nothing would be lost.
    pub fn can_reopen(&self) -> bool {
        self.path.is_some() && !self.is_dirty()
    }

    /// Read the file again as `encoding`, for a file that was guessed wrong.
    pub fn reopen_with(&mut self, encoding: TextEncoding) -> Result<(), String> {
        if !self.can_reopen() {
            return Err("Save or undo the changes before reopening.".to_string());
        }
        let Some(path) = self.path.clone() else {
            return Err("The document has no file to reopen.".to_string());
        };
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        let decoded = encoding::decode_with(&bytes, encoding);
        self.view = Self::build(Document::from_text(&decoded.text), &self.shared);
        self.forget_widest();
        self.encoding = decoded.encoding;
        self.saved_state = self.view.document().undo_state();
        self.force_dirty = false;
        self.disk_mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        self.disk_question = None;
        self.open_warning = decoded.lossy.then(lossy_warning);
        Ok(())
    }

    /// Write in `encoding` from the next save on.
    pub fn save_with(&mut self, encoding: TextEncoding) {
        if encoding != self.encoding {
            self.encoding = encoding;
            // It changes what Save would write, so there is something to save.
            self.force_dirty = true;
        }
    }

    /// What is under the caret, as Sakura shows it: the code point, and the
    /// bytes it takes in a Japanese encoding; at a line end, the line break.
    pub fn code_at_caret(&self) -> String {
        let pos = self.view.caret().pos;
        let doc = self.view.document();
        let line = doc.line(pos.line);
        let byte = pos.byte.0 as usize;
        if byte >= line.len_bytes() {
            return match doc.line_break(pos.line) {
                Some(br) => line_break_name(br).to_string(),
                None => "EOF".to_string(),
            };
        }
        let c = line.char(line.byte_to_char(byte));
        code_label(c, self.encoding)
    }
}

fn line_break_name(br: edicore_text::LineBreak) -> &'static str {
    use edicore_text::LineBreak;
    match br {
        LineBreak::Crlf => "CRLF",
        LineBreak::Lf => "LF",
        LineBreak::Cr => "CR",
        _ => "Line break",
    }
}

/// `U+3042`, and for Shift_JIS and EUC-JP the bytes too: `U+3042 (82A0)`.
pub fn code_label(c: char, encoding: TextEncoding) -> String {
    let unicode = format!("U+{:04X}", u32::from(c));
    if !matches!(encoding, TextEncoding::ShiftJis | TextEncoding::EucJp) {
        return unicode;
    }
    match encoding::encode(c.encode_utf8(&mut [0u8; 4]), encoding) {
        Ok(bytes) => {
            let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
            format!("{unicode} ({hex})")
        }
        Err(_) => format!("{unicode} (not in {encoding})"),
    }
}

/// The longest step a frame's edge scrolling covers: a stalled frame does
/// not jump the text a long way.
const MAX_DRAG_STEP_SECS: f32 = 0.05;

/// How fast, in rows or columns a second, a drag at `pos` scrolls when the
/// text spans `lo..hi`: none inside, the way the pointer went outside, and
/// faster the further out, so a short way out reads and a long way races.
pub fn edge_scroll_speed(pos: f32, lo: f32, hi: f32, unit: f32) -> f32 {
    const BASE: f32 = 8.0;
    const PER_UNIT_OUT: f32 = 6.0;
    const MAX: f32 = 400.0;
    let unit = unit.max(1.0);
    let speed = |out: f32| (BASE + out / unit * PER_UNIT_OUT).min(MAX);
    if pos < lo {
        -speed(lo - pos)
    } else if pos >= hi {
        speed(pos - hi)
    } else {
        0.0
    }
}

/// The display row of a position.
pub fn row_of(view: &EditorView, pos: LogicalPos) -> LayoutRow {
    view.snapshot().to_layout(pos).row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scrollbar_thumb_shows_how_much_of_the_widest_line_is_in_view() {
        // A quarter of the width showing, scrolled to the start and the end.
        let (left, width, content) = hbar_thumb(400.0, 400, 100, 0);
        assert_eq!((left, width, content), (0.0, 100.0, 400));
        let (left, width, _) = hbar_thumb(400.0, 400, 100, 300);
        assert_eq!((left, width), (300.0, 100.0));
        // A very long line: the thumb stays big enough to grab.
        let (_, width, _) = hbar_thumb(400.0, 100_000, 100, 0);
        assert_eq!(width, MIN_THUMB);
        // Scrolled further than the widest line (it got shorter): the thumb
        // sits at the end rather than off the track.
        let (left, width, content) = hbar_thumb(400.0, 150, 100, 200);
        assert_eq!(content, 300);
        assert!(left + width <= 400.0 + 0.01);
    }

    #[test]
    fn a_drag_past_the_edge_scrolls_that_way_faster_further_out() {
        // Inside the text: still.
        assert_eq!(edge_scroll_speed(50.0, 0.0, 100.0, 10.0), 0.0);
        assert_eq!(edge_scroll_speed(0.0, 0.0, 100.0, 10.0), 0.0);
        // Out below or right: forward; above or left: back.
        let near = edge_scroll_speed(101.0, 0.0, 100.0, 10.0);
        let far = edge_scroll_speed(200.0, 0.0, 100.0, 10.0);
        assert!(near > 0.0 && far > near);
        assert!(edge_scroll_speed(-30.0, 0.0, 100.0, 10.0) < 0.0);
        // Never beyond a cap, however far.
        assert!(edge_scroll_speed(1.0e6, 0.0, 100.0, 10.0) <= 400.0);
    }

    #[test]
    fn dragging_the_thumb_moves_the_text_in_step() {
        // 300 points of travel for 300 columns of room: a column a point.
        assert_eq!(hbar_column_for(30.0, 400.0, 100.0, 400, 100, 0), 30);
        assert_eq!(hbar_column_for(-30.0, 400.0, 100.0, 400, 100, 10), 0);
        // Never past the end, however far the pointer goes.
        assert_eq!(hbar_column_for(5000.0, 400.0, 100.0, 400, 100, 0), 300);
    }

    #[test]
    fn the_code_of_a_character_shows_its_bytes_in_japanese_encodings() {
        assert_eq!(code_label('a', TextEncoding::Utf8), "U+0061");
        assert_eq!(code_label('あ', TextEncoding::ShiftJis), "U+3042 (82A0)");
        assert_eq!(code_label('\u{3000}', TextEncoding::EucJp), "U+3000 (A1A1)");
        assert_eq!(
            code_label('😀', TextEncoding::ShiftJis),
            "U+1F600 (not in Shift_JIS)"
        );
    }

    #[test]
    fn reopening_reads_the_file_again_in_the_chosen_encoding() {
        let dir = std::env::temp_dir().join(format!("rustedit-reopen-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.txt");
        std::fs::write(
            &path,
            encoding::encode("日本語", TextEncoding::ShiftJis).unwrap(),
        )
        .unwrap();
        let loaded = load_file(&path).unwrap();
        let mut doc = TextDocument::from_loaded(loaded, crate::shared::EditShared::new());

        doc.reopen_with(TextEncoding::EucJp).unwrap();
        assert_eq!(doc.encoding(), TextEncoding::EucJp);
        doc.reopen_with(TextEncoding::ShiftJis).unwrap();
        assert_eq!(doc.view.document().to_string(), "日本語");
        assert!(!doc.is_dirty());

        // Unsaved changes are not thrown away by a reopen.
        doc.save_with(TextEncoding::Utf8);
        assert!(doc.is_dirty());
        assert!(doc.reopen_with(TextEncoding::ShiftJis).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn saving_writes_atomically_and_keeps_the_encoding() {
        let dir = std::env::temp_dir().join(format!("rustedit-doc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sjis.txt");
        let original = encoding::encode("日本語\r\n", TextEncoding::ShiftJis).unwrap();
        std::fs::write(&path, &original).unwrap();

        let shared = crate::shared::EditShared::new();
        let loaded = load_file(&path).unwrap();
        assert_eq!(loaded.encoding, TextEncoding::ShiftJis);
        let mut doc = TextDocument::from_loaded(loaded, shared);
        assert!(!doc.is_dirty());

        doc.exec(&ViewCommand::InsertText("追記".to_string()));
        assert!(doc.is_dirty());
        doc.save(None).unwrap();
        assert!(!doc.is_dirty());

        let bytes = std::fs::read(&path).unwrap();
        let decoded = encoding::decode(&bytes);
        assert_eq!(decoded.encoding, TextEncoding::ShiftJis);
        assert_eq!(decoded.text, "追記日本語\r\n");
        // Nothing left behind beside it.
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(names.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_save_leaves_the_file_and_the_dirty_mark_alone() {
        let dir = std::env::temp_dir().join(format!("rustedit-fail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.txt");
        let original = encoding::encode("あ", TextEncoding::ShiftJis).unwrap();
        std::fs::write(&path, &original).unwrap();
        let mut doc =
            TextDocument::from_loaded(load_file(&path).unwrap(), crate::shared::EditShared::new());
        doc.exec(&ViewCommand::InsertText("😀".to_string()));
        let error = doc.save(None).unwrap_err();
        assert!(error.contains('😀'), "{error}");
        assert!(doc.is_dirty());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_ime_is_placed_on_the_caret_line_not_the_whole_editor() {
        let editor = egui::Rect::from_min_size(egui::pos2(0.0, 50.0), egui::vec2(1000.0, 700.0));
        let metrics = FontMetrics {
            line_height: 20,
            char_width: 7,
            baseline: 15,
            dpi: 96,
        };
        let ime = ime_area(editor, egui::vec2(140.0, 200.0), metrics);
        assert_eq!(ime.rect.min, egui::pos2(140.0, 250.0));
        assert_eq!(ime.rect.height(), 20.0);
        assert!(ime.rect.width() < 20.0);
        assert_eq!(ime.rect, ime.cursor_rect);
    }

    #[test]
    fn line_endings_convert_both_ways_and_leave_other_breaks() {
        let mixed = "a\r\nb\nc\rd\u{0C}e";
        assert_eq!(
            convert_line_endings(mixed, LineEndingPolicy::Lf),
            "a\nb\nc\nd\u{0C}e"
        );
        assert_eq!(
            convert_line_endings(mixed, LineEndingPolicy::Crlf),
            "a\r\nb\r\nc\r\nd\u{0C}e"
        );
        assert_eq!(convert_line_endings("", LineEndingPolicy::Crlf), "");
    }

    #[test]
    fn converting_line_endings_is_one_undo_and_sets_new_lines() {
        let mut doc = TextDocument::from_text("t", "one\ntwo\n", crate::shared::EditShared::new());
        doc.convert_line_endings(LineEndingPolicy::Crlf);
        assert_eq!(doc.view().document().to_string(), "one\r\ntwo\r\n");
        assert_eq!(doc.view().document().line_endings(), LineEndingPolicy::Crlf);
        // Enter now inserts the new kind.
        doc.exec(&ViewCommand::Move {
            motion: edicore_view::Motion::DocEnd,
            select: false,
        });
        doc.exec(&ViewCommand::InsertText("three".into()));
        doc.exec(&ViewCommand::InsertNewline);
        assert!(doc.view().document().to_string().ends_with("three\r\n"));
        doc.exec(&ViewCommand::Undo);
        doc.exec(&ViewCommand::Undo);
        doc.exec(&ViewCommand::Undo);
        assert_eq!(doc.view().document().to_string(), "one\ntwo\n");
    }

    #[test]
    fn the_font_is_sized_so_columns_are_whole_pixels() {
        // Consolas: 0.5498 em.
        let (cell, size) = grid_font_size(14.0, |s| s * 0.5498);
        assert_eq!(cell, 8.0);
        assert!((size * 0.5498 - 8.0).abs() < 1e-3);
        // Iosevka: half an em, already whole at 14.
        assert_eq!(grid_font_size(14.0, |s| s * 0.5), (7.0, 14.0));
        // No usable metrics: fall back instead of dividing by zero.
        assert_eq!(grid_font_size(14.0, |_| 0.0), (7.0, 14.0));
    }

    #[test]
    fn replacing_everything_undoes_in_one_step() {
        let mut doc = TextDocument::from_text("t", "one\ntwo\n", crate::shared::EditShared::new());
        doc.replace_all_text("x");
        assert_eq!(doc.view().document().to_string(), "x");
        doc.exec(&ViewCommand::Undo);
        assert_eq!(doc.view().document().to_string(), "one\ntwo\n");
    }
}
