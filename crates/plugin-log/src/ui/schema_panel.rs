use std::path::Path;

use eframe::egui;

use rust_log_view::{
    domain::query::datetime_parser::parse_datetime_relaxed,
    domain::schema::{FieldType, LogSchema, SchemaField, SchemaRepository},
    infra::{decoder::split_delimited, schema_repository::JsonSchemaRepository},
};

use crate::app::{Action, AppState, ViewMode};

/// State of the GUI schema editor dialog (R-3).
///
/// Column definitions used to be hand-written JSON or an all-string preset;
/// this dialog covers the middle ground — name the columns, pick their
/// types, choose a delimiter, save.
#[derive(Default)]
pub struct SchemaEditorState {
    pub open: bool,
    pub name: String,
    pub format: SchemaFormat,
    pub delimiter_input: String,
    pub columns: Vec<EditorColumn>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum SchemaFormat {
    #[default]
    Delimited,
    JsonLines,
}

impl SchemaFormat {
    fn label(&self) -> &'static str {
        match self {
            Self::Delimited => "delimited",
            Self::JsonLines => "jsonl",
        }
    }

    fn from_str(s: &str) -> Self {
        match s {
            "jsonl" | "json-lines" | "jsonlines" => Self::JsonLines,
            _ => Self::Delimited,
        }
    }
}

#[derive(Clone, Debug)]
pub struct EditorColumn {
    pub name: String,
    pub field_type: FieldType,
}

impl SchemaEditorState {
    /// Seed the editor from the active file: the current schema when one is
    /// bound, otherwise column names inferred from the header row.
    fn seed_from(&mut self, state: &AppState) {
        self.error = None;
        if let Some(schema) = state.active().and_then(|f| f.schema.as_ref()) {
            self.name = schema.name.clone();
            self.format = SchemaFormat::from_str(&schema.format);
            self.delimiter_input = schema
                .delimiter
                .map(delimiter_to_input)
                .unwrap_or_else(|| ",".to_string());
            self.columns = schema
                .columns
                .iter()
                .map(|c| EditorColumn {
                    name: c.name.clone(),
                    field_type: c.field_type.clone(),
                })
                .collect();
            return;
        }

        self.name = state
            .active()
            .and_then(|f| f.domain.log_file.path.file_stem())
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "schema".to_string());
        self.format = SchemaFormat::Delimited;
        self.delimiter_input = ",".to_string();
        self.columns = infer_columns_from_header(state, ',');
    }

    fn delimiter(&self) -> Option<char> {
        parse_delimiter(&self.delimiter_input)
    }

    fn to_schema(&self) -> Result<LogSchema, String> {
        if self.name.trim().is_empty() {
            return Err("Schema name must not be empty.".into());
        }
        if self.columns.is_empty() {
            return Err("Add at least one column.".into());
        }
        if let Some(blank) = self.columns.iter().position(|c| c.name.trim().is_empty()) {
            return Err(format!("Column {} has no name.", blank + 1));
        }
        // Duplicate names would make `where col == …` ambiguous and hide a
        // column in the Table view.
        for (i, col) in self.columns.iter().enumerate() {
            if self.columns[..i].iter().any(|c| c.name == col.name) {
                return Err(format!("Duplicate column name '{}'.", col.name));
            }
        }
        let delimiter = match self.format {
            SchemaFormat::Delimited => Some(
                self.delimiter()
                    .ok_or_else(|| "Delimiter must be a single character (or \\t).".to_string())?,
            ),
            SchemaFormat::JsonLines => None,
        };
        Ok(LogSchema {
            name: self.name.trim().to_string(),
            format: self.format.label().to_string(),
            encoding: None,
            delimiter,
            columns: self
                .columns
                .iter()
                .map(|c| SchemaField {
                    name: c.name.trim().to_string(),
                    field_type: c.field_type.clone(),
                })
                .collect(),
            metadata: Default::default(),
        })
    }
}

/// Accept `,`, `\t`, `;`, a literal tab, … as a delimiter spelling.
fn parse_delimiter(input: &str) -> Option<char> {
    match input {
        "\\t" | "\\T" => Some('\t'),
        "\\s" => Some(' '),
        other => {
            let mut chars = other.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => Some(c),
                _ => None,
            }
        }
    }
}

fn delimiter_to_input(c: char) -> String {
    match c {
        '\t' => "\\t".to_string(),
        other => other.to_string(),
    }
}

/// Read the first non-empty line and turn its fields into column
/// definitions. Values that look like a header become the names; otherwise
/// the columns are numbered.
fn infer_columns_from_header(state: &AppState, delimiter: char) -> Vec<EditorColumn> {
    let Some(file) = state.active() else {
        return Vec::new();
    };
    let total = file.domain.log_file.total_lines();
    for ln in 1..=total.min(8) {
        let Ok(line) = file.domain.log_file.read_line(ln) else {
            continue;
        };
        let body = line.trim_end_matches(['\n', '\r']);
        if body.is_empty() {
            continue;
        }
        let parts = split_delimited(body, delimiter);
        // A header row is one where no field parses as a number: numeric
        // fields mean we are looking at data, not names.
        let looks_like_header = parts
            .iter()
            .all(|p| !p.trim().is_empty() && p.trim().parse::<f64>().is_err());
        return parts
            .iter()
            .enumerate()
            .map(|(i, p)| EditorColumn {
                name: if looks_like_header {
                    sanitize_column_name(p, i)
                } else {
                    format!("col{i}")
                },
                field_type: if looks_like_header {
                    FieldType::String
                } else {
                    infer_field_type(p)
                },
            })
            .collect();
    }
    Vec::new()
}

/// Turn a header cell into something the DSL lexer accepts as an
/// identifier: letters, digits and `_`, never starting with a digit.
fn sanitize_column_name(raw: &str, index: usize) -> String {
    let mut out = String::new();
    for c in raw.trim().chars() {
        if c.is_alphanumeric() || c == '_' {
            out.push(c);
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    let out = out.trim_matches('_').to_string();
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        format!("col{index}")
    } else {
        out
    }
}

/// Best-effort type guess for a sample value.
fn infer_field_type(sample: &str) -> FieldType {
    let t = sample.trim();
    if t.is_empty() {
        return FieldType::String;
    }
    if t.parse::<i64>().is_ok() {
        return FieldType::Integer;
    }
    if t.parse::<f64>().is_ok() {
        return FieldType::Decimal;
    }
    if matches!(
        t.to_ascii_lowercase().as_str(),
        "true" | "false" | "yes" | "no"
    ) {
        return FieldType::Boolean;
    }
    if parse_datetime_relaxed(t).is_some() {
        return FieldType::DateTime;
    }
    FieldType::String
}

pub struct SchemaPanel;

impl SchemaPanel {
    /// Render the schema controls for the Table view's toolbar:
    /// `Schema: <name>  [Edit…] [Load…] [CSV] [TSV] [Save] [Clear]`
    /// A schema only changes how the Table view reads the file, so these do
    /// not need to take up room above the log.
    pub fn show(ui: &mut egui::Ui, state: &mut AppState) {
        if state.active().is_none() {
            return;
        }

        let mut open_editor = false;
        ui.horizontal(|ui| {
            ui.label("Schema:");
            let label = state
                .active()
                .and_then(|f| f.schema.as_ref())
                .map(|s| format!("{} ({} cols)", s.name, s.columns.len()))
                .unwrap_or_else(|| "none".to_string());
            ui.label(egui::RichText::new(label).monospace());

            if ui
                .button("Edit…")
                .on_hover_text("Define columns, types and the delimiter without writing JSON")
                .clicked()
            {
                open_editor = true;
            }
            if ui
                .button("Load…")
                .on_hover_text("Load a schema from a JSON file")
                .clicked()
            {
                apply_schema_from_dialog(state);
            }
            if ui
                .button("CSV")
                .on_hover_text("Treat the file as comma-separated; columns auto-named col0..colN")
                .clicked()
            {
                apply_delimiter_preset(state, ',', "CSV (auto)");
            }
            if ui
                .button("TSV")
                .on_hover_text("Treat the file as tab-separated; columns auto-named col0..colN")
                .clicked()
            {
                apply_delimiter_preset(state, '\t', "TSV (auto)");
            }
            if ui
                .add_enabled(
                    state.active().map(|f| f.schema.is_some()).unwrap_or(false),
                    egui::Button::new("Save"),
                )
                .on_hover_text("Persist this schema for the current file path")
                .clicked()
            {
                save_schema(state);
            }
            if ui
                .add_enabled(
                    state.active().map(|f| f.schema.is_some()).unwrap_or(false),
                    egui::Button::new("Clear"),
                )
                .on_hover_text("Unbind schema and delete the persisted mapping for this file path")
                .clicked()
            {
                clear_schema(state);
            }
        });

        if open_editor {
            let mut editor = std::mem::take(&mut state.schema_editor);
            editor.seed_from(state);
            editor.open = true;
            state.schema_editor = editor;
        }
    }
}

/// R-3: the GUI schema editor dialog.
#[expect(clippy::too_many_lines, reason = "legacy")]
pub fn show_schema_editor(ctx: &egui::Context, state: &mut AppState) {
    if !state.schema_editor.open {
        return;
    }
    let mut is_open = true;
    let mut apply = false;
    let mut apply_and_save = false;
    let mut reinfer = false;

    // Take the editor out so the closure can borrow `state` for reads.
    let mut editor = std::mem::take(&mut state.schema_editor);

    egui::Window::new("Edit schema")
        .id(egui::Id::unique("schema_editor_window"))
        .collapsible(false)
        .resizable(true)
        .default_width(520.0)
        .open(&mut is_open)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label("Name:");
                ui.add(egui::TextEdit::singleline(&mut editor.name).desired_width(200.0));
            });
            ui.horizontal(|ui| {
                ui.label("Format:");
                ui.selectable_value(&mut editor.format, SchemaFormat::Delimited, "delimited");
                ui.selectable_value(&mut editor.format, SchemaFormat::JsonLines, "jsonl");
                if editor.format == SchemaFormat::Delimited {
                    ui.label("Delimiter:");
                    ui.add(
                        egui::TextEdit::singleline(&mut editor.delimiter_input)
                            .desired_width(40.0)
                            .hint_text(","),
                    )
                    .on_hover_text("A single character, or \\t for tab");
                    if ui
                        .button("Infer columns from header")
                        .on_hover_text("Read the first non-empty line and name the columns from it")
                        .clicked()
                    {
                        reinfer = true;
                    }
                }
            });
            ui.separator();

            let mut remove: Option<usize> = None;
            let mut move_up: Option<usize> = None;
            egui::ScrollArea::vertical()
                .id_salt("schema_editor_columns")
                .max_height(320.0)
                .show(ui, |ui| {
                    for (i, col) in editor.columns.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(format!("{:>2}.", i + 1));
                            ui.add(egui::TextEdit::singleline(&mut col.name).desired_width(180.0));
                            egui::ComboBox::from_id_salt(("schema_col_type", i))
                                .selected_text(col.field_type.label())
                                .show_ui(ui, |ui| {
                                    for t in [
                                        FieldType::String,
                                        FieldType::Integer,
                                        FieldType::Decimal,
                                        FieldType::DateTime,
                                        FieldType::Boolean,
                                    ] {
                                        let label = t.label();
                                        ui.selectable_value(&mut col.field_type, t, label);
                                    }
                                });
                            if ui
                                .add_enabled(i > 0, egui::Button::new("↑"))
                                .on_hover_text("Move up")
                                .clicked()
                            {
                                move_up = Some(i);
                            }
                            if ui.button("✕").on_hover_text("Remove column").clicked() {
                                remove = Some(i);
                            }
                        });
                    }
                });
            if let Some(i) = move_up {
                editor.columns.swap(i, i - 1);
            }
            if let Some(i) = remove {
                editor.columns.remove(i);
            }

            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("+ Add column").clicked() {
                    let idx = editor.columns.len();
                    editor.columns.push(EditorColumn {
                        name: format!("col{idx}"),
                        field_type: FieldType::String,
                    });
                }
            });

            if let Some(err) = &editor.error {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }

            ui.separator();
            ui.horizontal(|ui| {
                if ui
                    .add(crate::ui::theme::primary_button(ui, "Apply"))
                    .clicked()
                {
                    apply = true;
                }
                if ui
                    .button("Apply & Save")
                    .on_hover_text("Also persist this schema for the current file path")
                    .clicked()
                {
                    apply_and_save = true;
                }
            });
        });

    if reinfer {
        let delimiter = editor.delimiter().unwrap_or(',');
        editor.columns = infer_columns_from_header(state, delimiter);
        editor.error = None;
    }

    if apply || apply_and_save {
        match editor.to_schema() {
            Ok(schema) => {
                let cols = schema.columns.len();
                let name = schema.name.clone();
                if let Some(file) = state.active_mut() {
                    file.schema = Some(schema);
                    file.decoder_policy = None;
                    file.table_error = None;
                }
                if apply_and_save {
                    save_schema(state);
                }
                state.dispatch(Action::SwitchViewMode {
                    mode: ViewMode::Table,
                });
                state.notify_info(format!("Schema applied: {name} ({cols} columns)"));
                editor.error = None;
                is_open = false;
            }
            Err(e) => editor.error = Some(e),
        }
    }

    editor.open = is_open;
    state.schema_editor = editor;
}

/// Build a string-typed delimited schema from the first non-empty line of
/// the active file and apply it. The resulting schema has one column per
/// detected field, all typed `string`, named `col0..colN-1`.
fn apply_delimiter_preset(state: &mut AppState, delimiter: char, name: &str) {
    let Some(file) = state.active() else {
        return;
    };
    let total = file.domain.log_file.total_lines();
    if total == 0 {
        state
            .debug_log
            .error("Cannot infer columns: file is empty.");
        return;
    }

    // Sample up to the first 8 lines and pick the maximum field count
    // we observe — this avoids being thrown off by a header-less first
    // line that happens to be empty after splitting.
    let mut col_count = 0usize;
    let probe_limit = total.min(8);
    for ln in 1..=probe_limit {
        if let Ok(line) = file.domain.log_file.read_line(ln) {
            let body = line.trim_end_matches(['\n', '\r']);
            if body.is_empty() {
                continue;
            }
            let n = split_delimited(body, delimiter).len();
            if n > col_count {
                col_count = n;
            }
        }
    }
    if col_count == 0 {
        state
            .debug_log
            .error("Cannot infer columns: no usable line found.");
        return;
    }

    let columns: Vec<SchemaField> = (0..col_count)
        .map(|i| SchemaField {
            name: format!("col{i}"),
            field_type: FieldType::String,
        })
        .collect();
    let schema = LogSchema {
        name: name.to_string(),
        format: "delimited".to_string(),
        encoding: None,
        delimiter: Some(delimiter),
        columns,
        metadata: Default::default(),
    };

    let cols = schema.columns.len();
    let display_name = schema.name.clone();
    if let Some(file) = state.active_mut() {
        file.schema = Some(schema);
        file.decoder_policy = None;
        file.table_error = None;
    }
    state.dispatch(Action::SwitchViewMode {
        mode: ViewMode::Table,
    });
    state.debug_log.info(format!(
        "Schema preset applied: {display_name} ({cols} columns, delim={:?})",
        delimiter
    ));
}

/// Drop the in-memory schema *and* delete the persisted mapping for the
/// active file's path. Without the disk delete, `poll_index` would
/// silently re-apply the saved schema next time the file is opened.
fn clear_schema(state: &mut AppState) {
    let file_path = match state.active() {
        Some(f) => f.domain.log_file.path.clone(),
        None => return,
    };

    if let Some(file) = state.active_mut() {
        file.schema = None;
        file.decoder_policy = None;
        file.table_error = None;
    }

    let repo_root = schema_repo_dir();
    match JsonSchemaRepository::new(repo_root).and_then(|r| r.delete_for_file(&file_path)) {
        Ok(()) => state
            .debug_log
            .info("Schema cleared (persisted mapping removed)."),
        Err(e) => state.notify_error(format!("Schema clear: persisted mapping not removed: {e}")),
    }
}

fn apply_schema_from_dialog(state: &mut AppState) {
    let Some(path) = rfd::FileDialog::new()
        .add_filter("Schema JSON", &["json"])
        .pick_file()
    else {
        return;
    };

    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => {
            state.notify_error(format!("Schema read error: {e}"));
            return;
        }
    };
    let schema: LogSchema = match serde_json::from_slice(&bytes) {
        Ok(s) => s,
        Err(e) => {
            state.notify_error(format!("Schema parse error: {e}"));
            return;
        }
    };
    if let Err(e) = schema.validate() {
        state.notify_error(format!("Invalid schema: {e}"));
        return;
    }

    let cols = schema.columns.len();
    let format = schema.format.clone();
    let name = schema.name.clone();
    if let Some(file) = state.active_mut() {
        file.schema = Some(schema);
        file.decoder_policy = None; // recomputed from schema.format on next render
        file.table_error = None;
    }
    // Auto-jump to the Table view so the user sees the result immediately.
    state.dispatch(Action::SwitchViewMode {
        mode: ViewMode::Table,
    });
    state.debug_log.info(format!(
        "Schema applied: {name} ({cols} columns, format={format})"
    ));
}

fn save_schema(state: &mut AppState) {
    let (file_path, schema) = match state.active() {
        Some(f) => match &f.schema {
            Some(s) => (f.domain.log_file.path.clone(), s.clone()),
            None => return,
        },
        None => return,
    };

    let repo_root = schema_repo_dir();
    let repo = match JsonSchemaRepository::new(repo_root) {
        Ok(r) => r,
        Err(e) => {
            state.notify_error(format!("Schema store error: {e}"));
            return;
        }
    };
    match repo.save_for_file(&file_path, &schema) {
        Ok(()) => state.notify_info("Schema saved for this file path."),
        Err(e) => state.notify_error(format!("Schema save error: {e}")),
    }
}

/// Try to auto-load a previously-saved schema for the given file path.
/// Returns `Some(schema)` on success.
pub fn try_load_for(file_path: &Path) -> Option<LogSchema> {
    let repo_root = schema_repo_dir();
    let repo = JsonSchemaRepository::new(repo_root).ok()?;
    repo.load_for_file(file_path).ok().flatten()
}

fn schema_repo_dir() -> std::path::PathBuf {
    let base = std::env::var("APPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            std::env::var("HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|_| std::path::PathBuf::from("."))
                .join(".local")
                .join("share")
        });
    base.join("RustLogView").join("schemas")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(columns: &[(&str, FieldType)]) -> SchemaEditorState {
        SchemaEditorState {
            open: true,
            name: "test".into(),
            format: SchemaFormat::Delimited,
            delimiter_input: ",".into(),
            columns: columns
                .iter()
                .map(|(n, t)| EditorColumn {
                    name: (*n).into(),
                    field_type: t.clone(),
                })
                .collect(),
            error: None,
        }
    }

    #[test]
    fn delimiter_accepts_a_char_or_the_tab_escape() {
        assert_eq!(parse_delimiter(","), Some(','));
        assert_eq!(parse_delimiter("\\t"), Some('\t'));
        assert_eq!(parse_delimiter("\t"), Some('\t'));
        assert_eq!(parse_delimiter("　"), Some('　'));
        assert_eq!(parse_delimiter(""), None);
        assert_eq!(parse_delimiter(",,"), None);
    }

    #[test]
    fn delimiter_round_trips_through_the_input_spelling() {
        for c in [',', '\t', ';', '|'] {
            assert_eq!(parse_delimiter(&delimiter_to_input(c)), Some(c));
        }
    }

    #[test]
    fn editor_builds_a_valid_delimited_schema() {
        let schema = editor(&[("level", FieldType::String), ("code", FieldType::Integer)])
            .to_schema()
            .expect("valid");
        assert_eq!(schema.format, "delimited");
        assert_eq!(schema.delimiter, Some(','));
        assert_eq!(schema.columns.len(), 2);
        assert!(schema.validate().is_ok());
    }

    #[test]
    fn jsonl_schema_carries_no_delimiter() {
        let mut e = editor(&[("level", FieldType::String)]);
        e.format = SchemaFormat::JsonLines;
        e.delimiter_input = "not-a-delimiter".into();
        let schema = e.to_schema().expect("delimiter is irrelevant for jsonl");
        assert_eq!(schema.delimiter, None);
        assert_eq!(schema.format, "jsonl");
    }

    #[test]
    fn editor_rejects_incomplete_definitions() {
        let mut e = editor(&[]);
        assert!(e.to_schema().is_err(), "no columns");

        e = editor(&[("", FieldType::String)]);
        assert!(e.to_schema().is_err(), "blank column name");

        e = editor(&[("a", FieldType::String), ("a", FieldType::Integer)]);
        assert!(e.to_schema().is_err(), "duplicate column name");

        e = editor(&[("a", FieldType::String)]);
        e.name = "  ".into();
        assert!(e.to_schema().is_err(), "blank schema name");

        e = editor(&[("a", FieldType::String)]);
        e.delimiter_input = "".into();
        assert!(e.to_schema().is_err(), "unusable delimiter");
    }

    #[test]
    fn header_names_become_dsl_safe_identifiers() {
        assert_eq!(sanitize_column_name("status code", 0), "status_code");
        assert_eq!(sanitize_column_name("elapsed(ms)", 1), "elapsed_ms");
        assert_eq!(sanitize_column_name("  level  ", 2), "level");
        // Nothing usable / leading digit → positional fallback.
        assert_eq!(sanitize_column_name("!!!", 3), "col3");
        assert_eq!(sanitize_column_name("2xx", 4), "col4");
    }

    #[test]
    fn field_types_are_guessed_from_a_sample() {
        assert_eq!(infer_field_type("500"), FieldType::Integer);
        assert_eq!(infer_field_type("1.5"), FieldType::Decimal);
        assert_eq!(infer_field_type("true"), FieldType::Boolean);
        assert_eq!(infer_field_type("ERROR"), FieldType::String);
        assert_eq!(infer_field_type(""), FieldType::String);
        assert_eq!(
            infer_field_type("2026-04-01T12:00:00Z"),
            FieldType::DateTime
        );
    }
}
