use eframe::egui;
use rust_log_view::application::{CommandRequest, JumpCommand};

use rust_log_view::domain::row_handle::RowHandle;
use rust_log_view::domain::row_projection::RowProjectionPort;
use rust_log_view::infra::row_projection_port::UnifiedRowProjector;
use rust_log_view::{
    domain::schema::{FieldType, LogSchema},
    infra::decoder::{DecodedRow, RowDecoder, build_decoder},
    types::DecoderPolicy,
};

use crate::app::{AppState, TableColumnState, TableSelection, TableSource};
use crate::ui::theme::{self, Palette};
mod resizing;
mod selection;
use resizing::{ClampResizePolicy, ResizePolicy};
use selection::{RectSelectionPolicy, SelectionPolicy};

const MIN_COL_WIDTH: f32 = 40.0;
const MAX_COL_WIDTH: f32 = 1600.0;
const DEFAULT_COL_WIDTH: f32 = 140.0;
const RAW_COL_WIDTH: f32 = 600.0;
const RESIZE_HANDLE_WIDTH: f32 = 4.0;
const LINE_NO_WIDTH: f32 = 80.0;
const CELL_HORIZONTAL_PADDING: f32 = 4.0;

trait CellRenderer {
    #[expect(clippy::too_many_arguments, reason = "legacy")]
    fn draw(
        &self,
        ui: &egui::Ui,
        rect: egui::Rect,
        text: &str,
        color: egui::Color32,
        selected: bool,
    );
}

struct LeftAlignedCellRenderer;

impl CellRenderer for LeftAlignedCellRenderer {
    fn draw(
        &self,
        ui: &egui::Ui,
        rect: egui::Rect,
        text: &str,
        color: egui::Color32,
        selected: bool,
    ) {
        if selected {
            ui.painter().rect_filled(
                rect,
                egui::CornerRadius::ZERO,
                Palette::for_ui(ui).selection_fill(),
            );
        }
        let content_rect = rect.shrink2(egui::vec2(CELL_HORIZONTAL_PADDING, 0.0));
        let clipped_painter = ui.painter().with_clip_rect(content_rect);
        let text_pos = egui::pos2(content_rect.left(), content_rect.center().y);
        clipped_painter.text(
            text_pos,
            egui::Align2::LEFT_CENTER,
            text,
            egui::TextStyle::Monospace.resolve(ui.style()),
            color,
        );
    }
}

/// Excel-like decoded view of the active file.
#[expect(
    clippy::too_many_lines,
    clippy::excessive_nesting,
    clippy::unwrap_used,
    reason = "legacy"
)]
pub fn show(ui: &mut egui::Ui, state: &mut AppState) {
    let p = Palette::for_ui(ui);
    let selection_policy: Box<dyn SelectionPolicy> = Box::new(RectSelectionPolicy);
    let resize_policy: Box<dyn ResizePolicy> = Box::new(ClampResizePolicy);
    let Some(file) = state.active() else {
        ui.centered_and_justified(|ui| {
            ui.label("No file open.");
        });
        return;
    };

    let file_lines = file.domain.log_file.total_lines() as usize;
    if file_lines == 0 {
        ui.add_space(12.0);
        ui.colored_label(p.ink_dim, "  This file is empty.");
        return;
    }

    sync_columns(state);

    // R-4: the visible rows follow the chosen source. `visible_lines` holds
    // 0-based line indices; `None` means "every line", which lets the
    // all-lines case stay fully virtualized instead of materializing a
    // billion-element index vector.
    let source = state.active().map(|f| f.table_source).unwrap_or_default();
    let visible_lines: Option<Vec<usize>> = match source {
        TableSource::AllLines => None,
        TableSource::SearchResults => Some(
            state
                .active()
                .map(|f| {
                    f.search_matches
                        .iter()
                        .map(|m| m.line_number().saturating_sub(1) as usize)
                        .filter(|&i| i < file_lines)
                        .collect()
                })
                .unwrap_or_default(),
        ),
        TableSource::DslRows => Some(
            state
                .active()
                .map(|f| {
                    f.query_rows
                        .iter()
                        .map(|r| r.line_number().saturating_sub(1) as usize)
                        .filter(|&i| i < file_lines)
                        .collect()
                })
                .unwrap_or_default(),
        ),
    };
    let total_lines = visible_lines.as_ref().map_or(file_lines, |v| v.len());

    let columns: Vec<TableColumnState> = state
        .active()
        .map(|f| f.table_columns.clone())
        .unwrap_or_default();
    let selection = state.active().and_then(|f| f.table_selection);
    let policy = effective_policy(
        state.active().and_then(|f| f.schema.as_ref()),
        state.active().and_then(|f| f.decoder_policy),
    );
    let encoding = state.active().map(|f| f.domain.log_file.encoding).unwrap();
    let decoder: Box<dyn RowDecoder> = build_decoder(
        policy,
        state.active().and_then(|f| f.schema.as_ref()),
        encoding,
    );

    let r_max = total_lines.saturating_sub(1);
    let c_max = columns.len().saturating_sub(1);

    // ── Toolbar ──
    let mut open_cols_popup = false;
    let mut copy_request: Option<TableSelection> = None;
    let mut requested_source: Option<TableSource> = None;
    let search_count = state.active().map(|f| f.search_matches.len()).unwrap_or(0);
    let dsl_count = state.active().map(|f| f.query_rows.len()).unwrap_or(0);
    egui::Frame::NONE
        .fill(p.panel)
        .inner_margin(egui::Margin::symmetric(8, 5))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            crate::ui::schema_panel::SchemaPanel::show(ui, state);
            ui.horizontal(|ui| {
                ui.label("Rows:");
                // R-4: display-source switch.
                let mut selected = source;
                egui::ComboBox::from_id_salt("table_source_select")
                    .selected_text(selected.label())
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut selected, TableSource::AllLines, "All lines");
                        ui.selectable_value(
                            &mut selected,
                            TableSource::SearchResults,
                            format!(
                                "Search results ({})",
                                theme::format_count(search_count as u64)
                            ),
                        );
                        ui.selectable_value(
                            &mut selected,
                            TableSource::DslRows,
                            format!("DSL results ({})", theme::format_count(dsl_count as u64)),
                        );
                    });
                if selected != source {
                    requested_source = Some(selected);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(match source {
                        TableSource::AllLines => {
                            format!("{} lines", theme::format_count(total_lines as u64))
                        }
                        _ => format!(
                            "{} of {} lines",
                            theme::format_count(total_lines as u64),
                            theme::format_count(file_lines as u64)
                        ),
                    });
                    ui.separator();
                    if ui
                        .add_enabled(selection.is_some(), egui::Button::new("Copy as TSV"))
                        .on_hover_text("Copy the selected cells as tab-separated values")
                        .clicked()
                        && let Some(sel) = selection
                    {
                        copy_request = Some(sel);
                    }
                    if ui.button("Columns…").clicked() {
                        open_cols_popup = true;
                    }
                });
            });
        });
    if open_cols_popup {
        state.table_cols_popup_open = true;
    }
    if let Some(next) = requested_source {
        if let Some(file) = state.active_mut() {
            file.table_source = next;
            // Row indices mean something different now.
            file.table_selection = None;
        }
        // Re-render on the next frame with the new source rather than
        // finishing this one against a stale row list.
        ui.ctx().request_repaint();
        return;
    }
    if total_lines == 0 {
        ui.add_space(12.0);
        ui.colored_label(
            p.ink_dim,
            match source {
                TableSource::SearchResults => {
                    "  No search results. Run a search, or switch Rows to All lines."
                }
                TableSource::DslRows => {
                    "  No DSL results. Run a query, or switch Rows to All lines."
                }
                TableSource::AllLines => "  This file is empty.",
            },
        );
        return;
    }

    if let Some(err) = state
        .active()
        .and_then(|f| f.table_error.clone())
        .filter(|s| !s.is_empty())
    {
        ui.colored_label(p.error, format!("Could not read a row: {err}"));
    }

    let row_height = super::monospace_row_height(ui);

    enum ColMutation {
        Resize(usize, f32),
        SetVisible(usize, bool),
    }
    enum SelMutation {
        Set(TableSelection),
    }
    let mut col_muts: Vec<ColMutation> = Vec::new();
    let mut sel_muts: Vec<SelMutation> = Vec::new();
    let mut jump_to: Option<u64> = None;
    let mut detail_to: Option<(u64, String)> = None;
    let mut copy_text: Option<String> = None;
    let cell_renderer: Box<dyn CellRenderer> = Box::new(LeftAlignedCellRenderer);

    let visible: Vec<usize> = columns
        .iter()
        .enumerate()
        .filter(|(_, c)| c.visible)
        .map(|(i, _)| i)
        .collect();

    // Snapshot whether shift is held for "extend selection" gestures.
    let shift = ui.ctx().input(|i| i.modifiers.shift);
    // Ctrl+C copies the table selection ONLY when no text widget owns the
    // keyboard — otherwise a lingering table selection hijacks copy from
    // the search field and every other text input (N-18).
    let modifiers_copy = !ui.ctx().wants_keyboard_input()
        && ui
            .ctx()
            .input(|i| i.key_pressed(egui::Key::C) && i.modifiers.command);
    if modifiers_copy && let Some(sel) = selection {
        copy_request = Some(sel);
    }

    egui::ScrollArea::both()
        .id_salt("table_scroll")
        .auto_shrink(false)
        .show(ui, |ui| {
            // ── Header row ──
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;

                // Top-left corner: "select all" button.
                let corner_resp = ui.add_sized(
                    [LINE_NO_WIDTH, row_height],
                    egui::Button::new(egui::RichText::new("All").small().color(p.ink_dim))
                        .frame(false),
                );
                if corner_resp.on_hover_text("Select all").clicked() {
                    sel_muts.push(SelMutation::Set(TableSelection::all(r_max, c_max)));
                }

                for &i in &visible {
                    let col = &columns[i];
                    let label_text = if col.name == "raw" {
                        "raw: string".to_string()
                    } else if col.name.starts_with("col") && col.name[3..].parse::<usize>().is_ok()
                    {
                        let n: usize = col.name[3..].parse().unwrap_or(0);
                        format!("{}: {}", n + 1, col.ty)
                    } else {
                        format!("{}: {}", col.name, col.ty)
                    };

                    let cell_w = (col.width - RESIZE_HANDLE_WIDTH).max(MIN_COL_WIDTH);
                    // Clickable column header (selects entire column).
                    // Use exact-size allocation so header/data share a deterministic grid.
                    let (header_rect, _) = ui
                        .allocate_exact_size(egui::vec2(cell_w, row_height), egui::Sense::hover());
                    let header_resp = ui
                        .scope_builder(egui::UiBuilder::new().max_rect(header_rect), |ui| {
                            ui.add_sized(
                                [cell_w, row_height],
                                egui::Button::new(
                                    egui::RichText::new(&label_text)
                                        .monospace()
                                        .color(p.ink_dim),
                                )
                                .frame(false),
                            )
                        })
                        .inner;
                    if header_resp.clicked() {
                        if shift {
                            if let Some(prev) = selection {
                                sel_muts.push(SelMutation::Set(TableSelection {
                                    r0: 0,
                                    r1: r_max,
                                    c0: prev.c0.min(i),
                                    c1: prev.c1.max(i),
                                }));
                            } else {
                                sel_muts.push(SelMutation::Set(
                                    selection_policy.on_column_click(selection, i, r_max, shift),
                                ));
                            }
                        } else {
                            sel_muts.push(SelMutation::Set(
                                selection_policy.on_column_click(selection, i, r_max, shift),
                            ));
                        }
                    }
                    header_resp.context_menu(|ui| {
                        if ui.button("Select column").clicked() {
                            sel_muts.push(SelMutation::Set(
                                selection_policy.on_column_click(selection, i, r_max, shift),
                            ));
                            ui.close_menu();
                        }
                        if ui.button("Hide column").clicked() {
                            col_muts.push(ColMutation::SetVisible(i, false));
                            ui.close_menu();
                        }
                    });

                    // Resize handle
                    let (rect, drag_resp) = ui.allocate_exact_size(
                        egui::vec2(RESIZE_HANDLE_WIDTH, row_height),
                        egui::Sense::drag(),
                    );
                    let stroke_color = if drag_resp.hovered() || drag_resp.dragged() {
                        p.accent
                    } else {
                        p.rule
                    };
                    ui.painter().vline(
                        rect.center().x,
                        rect.y_range(),
                        egui::Stroke::new(1.0_f32, stroke_color),
                    );
                    if drag_resp.hovered() || drag_resp.dragged() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                    }
                    if drag_resp.dragged() {
                        let new_w = resize_policy.resize_width(
                            col.width,
                            drag_resp.drag_delta().x,
                            MIN_COL_WIDTH,
                            MAX_COL_WIDTH,
                            RESIZE_HANDLE_WIDTH,
                        );
                        col_muts.push(ColMutation::Resize(i, new_w));
                    }
                }
            });
            ui.separator();

            // ── Data rows (virtualized) ──
            // Edge to edge, and low enough that a row-number button doesn't
            // stretch the row past what `show_rows` was told.
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.spacing_mut().interact_size.y = row_height;
            egui::ScrollArea::vertical()
                .id_salt("table_rows_scroll")
                .auto_shrink(false)
                .show_rows(ui, row_height, total_lines, |ui, row_range| {
                    for row_idx in row_range {
                        let Some(line_no) = line_no_at(&visible_lines, row_idx) else {
                            continue;
                        };
                        let (cells, raw_full) =
                            decode_one(state, decoder.as_ref(), line_no, &columns);

                        if (row_idx / 3) % 2 == 1 {
                            let top = ui.cursor().top();
                            ui.painter().rect_filled(
                                egui::Rect::from_x_y_ranges(
                                    ui.clip_rect().x_range(),
                                    top..=top + row_height,
                                ),
                                0.0,
                                p.band,
                            );
                        }

                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;

                            // Row header (line_no): clicking it selects
                            // the whole row.
                            let line_resp = ui.add_sized(
                                [LINE_NO_WIDTH, row_height],
                                egui::Button::new(
                                    egui::RichText::new(format!("{line_no:>8}"))
                                        .monospace()
                                        .color(
                                            if state.active().and_then(|f| f.ui.selected_line)
                                                == Some(line_no)
                                            {
                                                p.accent
                                            } else {
                                                p.ink_dim
                                            },
                                        ),
                                )
                                .frame(false),
                            );
                            if line_resp.clicked() {
                                if shift {
                                    if let Some(prev) = selection {
                                        sel_muts.push(SelMutation::Set(TableSelection {
                                            r0: prev.r0.min(row_idx),
                                            r1: prev.r1.max(row_idx),
                                            c0: 0,
                                            c1: c_max,
                                        }));
                                    } else {
                                        sel_muts.push(SelMutation::Set(
                                            selection_policy
                                                .on_row_click(selection, row_idx, c_max, shift),
                                        ));
                                    }
                                } else {
                                    sel_muts.push(SelMutation::Set(TableSelection::row(
                                        row_idx, c_max,
                                    )));
                                }
                            }
                            line_resp.context_menu(|ui| {
                                if ui.button("Jump to line in Log View").clicked() {
                                    jump_to = Some(line_no);
                                    ui.close_menu();
                                }
                                if ui.button("Select row").clicked() {
                                    sel_muts.push(SelMutation::Set(TableSelection::row(
                                        row_idx, c_max,
                                    )));
                                    ui.close_menu();
                                }
                            });

                            for &i in &visible {
                                let col = &columns[i];
                                let (text, ty_name) = &cells[i];
                                let color = color_for_type(ty_name, p);
                                let cell_w = (col.width - RESIZE_HANDLE_WIDTH).max(MIN_COL_WIDTH);

                                // Cell with explicit left-aligned layout.
                                let in_sel =
                                    selection.map(|s| s.contains(row_idx, i)).unwrap_or(false);
                                let (cell_rect, cell_full) = ui.allocate_exact_size(
                                    egui::vec2(cell_w, row_height),
                                    egui::Sense::click(),
                                );
                                cell_renderer.draw(ui, cell_rect, text, color, in_sel);
                                if cell_full.clicked() {
                                    if shift {
                                        sel_muts.push(SelMutation::Set(
                                            selection_policy
                                                .on_cell_click(selection, row_idx, i, true),
                                        ));
                                    } else {
                                        sel_muts.push(SelMutation::Set(
                                            selection_policy
                                                .on_cell_click(selection, row_idx, i, false),
                                        ));
                                    }
                                }

                                // Right-click: Open Detail / Copy / Copy TSV
                                let copy_sel = selection;
                                cell_full.context_menu(|ui| {
                                    if ui.button("Open Detail").clicked() {
                                        detail_to = Some((line_no, raw_full.clone()));
                                        ui.close_menu();
                                    }
                                    if ui.button("Copy cell").clicked() {
                                        copy_text = Some(text.clone());
                                        ui.close_menu();
                                    }
                                    if ui.button("Copy line (raw)").clicked() {
                                        copy_text = Some(raw_full.clone());
                                        ui.close_menu();
                                    }
                                    let has_sel = copy_sel.is_some();
                                    if ui
                                        .add_enabled(
                                            has_sel,
                                            egui::Button::new("Copy selection as TSV"),
                                        )
                                        .clicked()
                                    {
                                        if let Some(sel) = copy_sel {
                                            copy_request = Some(sel);
                                        }
                                        ui.close_menu();
                                    }
                                });

                                // Match the resize handle gap so cells
                                // line up with header cells.
                                ui.add_space(RESIZE_HANDLE_WIDTH);
                            }
                        });
                    }
                });
        });

    // ── "Columns…" popover ──
    // The open flag persists on AppState so the window survives across
    // frames — a frame-local flag made it vanish after one frame (P0-5).
    if state.table_cols_popup_open {
        let mut keep_open = true;
        let mut close_clicked = false;
        egui::Window::new("Columns")
            .id(egui::Id::new("table_columns_popup"))
            .resizable(false)
            .collapsible(false)
            .open(&mut keep_open)
            .show(ui.ctx(), |ui| {
                for (i, col) in columns.iter().enumerate() {
                    let mut v = col.visible;
                    if ui.checkbox(&mut v, &col.name).changed() {
                        col_muts.push(ColMutation::SetVisible(i, v));
                    }
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Show all").clicked() {
                        for i in 0..columns.len() {
                            col_muts.push(ColMutation::SetVisible(i, true));
                        }
                    }
                    if ui.button("Close").clicked() {
                        close_clicked = true;
                    }
                });
            });
        state.table_cols_popup_open = keep_open && !close_clicked;
    }

    // ── Apply column / selection mutations ──
    if (!col_muts.is_empty() || !sel_muts.is_empty())
        && let Some(file) = state.active_mut()
    {
        for m in col_muts {
            match m {
                ColMutation::Resize(i, w) => {
                    if let Some(c) = file.table_columns.get_mut(i) {
                        c.width = w;
                    }
                }
                ColMutation::SetVisible(i, v) => {
                    if let Some(c) = file.table_columns.get_mut(i) {
                        c.visible = v;
                    }
                }
            }
        }
        for m in sel_muts {
            match m {
                SelMutation::Set(s) => file.table_selection = Some(s),
            }
        }
    }

    // ── Copy selection as TSV ──
    if let Some(sel) = copy_request {
        match build_tsv(state, decoder.as_ref(), &columns, sel, &visible_lines) {
            Ok(tsv) => {
                ui.ctx().copy_text(tsv);
                state.notify_info("Copied as TSV");
            }
            Err(e) => {
                state.notify_error(format!("Could not copy as TSV: {e}"));
            }
        }
    }

    if let Some(line) = jump_to
        && let Some(max_line) = state.active().map(|f| f.domain.log_file.total_lines())
    {
        let command = JumpCommand {
            raw_input: line.to_string(),
            max_line,
        };
        let _ = state.dispatch_command(CommandRequest::Jump(command));
    }
    if let Some((ln, c)) = detail_to {
        state.detail_window = Some((ln, c));
    }
    if let Some(text) = copy_text {
        ui.ctx().copy_text(text);
    }
}

/// Legacy UI entry point kept for compatibility.
/// It currently calls the same implementation as the New UI, keeping the flag switch
/// compatible.
pub fn show_legacy(ui: &mut egui::Ui, state: &mut AppState) {
    show(ui, state);
}

/// Materialize the selected rectangle as TSV. Hidden columns are skipped
/// — you copy what you see. The first row of TSV is column headers.
/// Map a Table row index to its 1-based log line number under the current
/// display source (R-4). `None` when the source list has no such row.
fn line_no_at(visible_lines: &Option<Vec<usize>>, row_idx: usize) -> Option<u64> {
    match visible_lines {
        None => Some(row_idx as u64 + 1),
        Some(v) => v.get(row_idx).map(|&i| i as u64 + 1),
    }
}

fn build_tsv(
    state: &AppState,
    decoder: &dyn RowDecoder,
    columns: &[TableColumnState],
    sel: TableSelection,
    visible_lines: &Option<Vec<usize>>,
) -> Result<String, String> {
    let visible_cols: Vec<usize> = (sel.c0..=sel.c1)
        .filter(|&i| columns.get(i).map(|c| c.visible).unwrap_or(false))
        .collect();
    if visible_cols.is_empty() {
        return Ok(String::new());
    }

    let mut out = String::new();

    // Header row
    let mut first = true;
    for &i in &visible_cols {
        if !first {
            out.push('\t');
        }
        out.push_str(&columns[i].name);
        first = false;
    }
    out.push('\n');

    // Data rows
    for r in sel.r0..=sel.r1 {
        let Some(line_no) = line_no_at(visible_lines, r) else {
            continue;
        };
        let (cells, _raw) = decode_one(state, decoder, line_no, columns);
        let mut first = true;
        for &i in &visible_cols {
            if !first {
                out.push('\t');
            }
            // Escape embedded newlines / tabs so the TSV stays one row
            // per logical row (Excel-friendly).
            let safe = cells[i]
                .0
                .replace('\\', "\\\\")
                .replace('\t', "\\t")
                .replace('\n', "\\n")
                .replace('\r', "\\r");
            out.push_str(&safe);
            first = false;
        }
        out.push('\n');
    }
    Ok(out)
}

fn sync_columns(state: &mut AppState) {
    let target: Vec<(String, &'static str)> =
        column_definitions(state.active().and_then(|f| f.schema.as_ref()));
    let Some(file) = state.active_mut() else {
        return;
    };
    let same = file.table_columns.len() == target.len()
        && file
            .table_columns
            .iter()
            .zip(target.iter())
            .all(|(c, (n, t))| c.name == *n && c.ty == *t);
    if same {
        return;
    }
    file.table_columns = target
        .into_iter()
        .map(|(name, ty)| TableColumnState {
            width: if name == "raw" {
                RAW_COL_WIDTH
            } else {
                DEFAULT_COL_WIDTH
            },
            name,
            ty,
            visible: true,
        })
        .collect();
    // Clear stale selection when the column structure changes.
    file.table_selection = None;
}

fn decode_one(
    state: &AppState,
    decoder: &dyn RowDecoder,
    line_no: u64,
    columns: &[TableColumnState],
) -> (Vec<(String, &'static str)>, String) {
    let Some(file) = state.active() else {
        return (
            columns.iter().map(|c| (String::new(), c.ty)).collect(),
            String::new(),
        );
    };

    let raw = match file.domain.log_file.read_line_raw(line_no) {
        Ok(r) => r,
        Err(_) => {
            return (
                columns
                    .iter()
                    .map(|c| ("[read error]".to_string(), c.ty))
                    .collect(),
                String::new(),
            );
        }
    };

    let row = match decoder.decode_row(&raw) {
        Ok(r) => r,
        Err(_) => {
            return (
                columns
                    .iter()
                    .map(|c| ("[decode error]".to_string(), c.ty))
                    .collect(),
                String::from_utf8_lossy(&raw).to_string(),
            );
        }
    };

    let handle = RowHandle::new(0, line_no, 0, file.decode_refresh_nonce as u32);
    let projector = UnifiedRowProjector::new(&file.domain.log_file, decoder, Default::default());
    let raw_text = projector
        .project(handle)
        .map(|p| p.visual)
        .unwrap_or_else(|_| row.raw_text.clone());
    (project_row_into_columns(&row, columns, &raw_text), raw_text)
}

fn project_row_into_columns(
    row: &DecodedRow,
    columns: &[TableColumnState],
    projected_raw: &str,
) -> Vec<(String, &'static str)> {
    columns
        .iter()
        .map(|col| {
            if col.name == "raw" {
                (projected_raw.to_string(), "string")
            } else {
                let cell = row.field(&col.name).map(|f| f.typed.to_display_cell());
                cell.unwrap_or_else(|| ("".to_string(), col.ty))
            }
        })
        .collect()
}

fn column_definitions(schema: Option<&LogSchema>) -> Vec<(String, &'static str)> {
    match schema {
        Some(s) => s
            .columns
            .iter()
            .map(|c| (c.name.clone(), type_label(&c.field_type)))
            .collect(),
        None => vec![("raw".to_string(), "string")],
    }
}

fn type_label(ty: &FieldType) -> &'static str {
    match ty {
        FieldType::String => "string",
        FieldType::Integer => "integer",
        FieldType::Decimal => "decimal",
        FieldType::DateTime => "datetime",
        FieldType::Boolean => "boolean",
    }
}

fn effective_policy(
    schema: Option<&LogSchema>,
    file_override: Option<DecoderPolicy>,
) -> DecoderPolicy {
    if let Some(p) = file_override {
        return p;
    }
    match schema.map(|s| s.format.as_str()) {
        Some("delimited") => DecoderPolicy::Delimited,
        Some("jsonl") | Some("json-lines") | Some("jsonlines") => DecoderPolicy::JsonLines,
        _ => DecoderPolicy::Raw,
    }
}

fn color_for_type(ty: &str, p: &Palette) -> egui::Color32 {
    match ty {
        "integer" | "decimal" => p.accent,
        "boolean" => p.ok,
        "datetime" => p.ink_dim,
        "null" => p.ink_dim,
        _ => p.ink,
    }
}
