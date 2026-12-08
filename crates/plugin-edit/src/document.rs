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

mod document_view;

mod disk;
mod editing;
mod layout;
mod painting;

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
        ui.fonts_mut(|f| f.glyph_width(&FontId::monospace(s), '0'))
    });
    let font = FontId::monospace(font_size);
    let row = ui.fonts_mut(|f| f.row_height(&font));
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

    pub fn view(&self) -> &EditorView {
        &self.view
    }

    pub fn view_mut(&mut self) -> &mut EditorView {
        &mut self.view
    }

    pub fn encoding(&self) -> TextEncoding {
        self.encoding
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
                    ui.close();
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
        purpose: egui::IMEPurpose::Normal,
        rect: line,
        cursor_rect: line,
        should_interrupt_composition: false,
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
mod tests;
