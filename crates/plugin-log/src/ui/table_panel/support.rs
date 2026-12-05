//! Helpers of the table: copying rows as TSV, columns from the schema, decoding and projecting a row, colours by type.

use super::*;

/// Materialize the selected rectangle as TSV. Hidden columns are skipped
/// — you copy what you see. The first row of TSV is column headers.
/// Map a Table row index to its 1-based log line number under the current
/// display source (R-4). `None` when the source list has no such row.
pub(super) fn line_no_at(visible_lines: &Option<Vec<usize>>, row_idx: usize) -> Option<u64> {
    match visible_lines {
        None => Some(row_idx as u64 + 1),
        Some(v) => v.get(row_idx).map(|&i| i as u64 + 1),
    }
}

pub(super) fn build_tsv(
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

pub(super) fn sync_columns(state: &mut AppState) {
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

pub(super) fn decode_one(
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

pub(super) fn project_row_into_columns(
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

pub(super) fn column_definitions(schema: Option<&LogSchema>) -> Vec<(String, &'static str)> {
    match schema {
        Some(s) => s
            .columns
            .iter()
            .map(|c| (c.name.clone(), type_label(&c.field_type)))
            .collect(),
        None => vec![("raw".to_string(), "string")],
    }
}

pub(super) fn type_label(ty: &FieldType) -> &'static str {
    match ty {
        FieldType::String => "string",
        FieldType::Integer => "integer",
        FieldType::Decimal => "decimal",
        FieldType::DateTime => "datetime",
        FieldType::Boolean => "boolean",
    }
}

pub(super) fn effective_policy(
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

pub(super) fn color_for_type(ty: &str, p: &Palette) -> egui::Color32 {
    match ty {
        "integer" | "decimal" => p.accent,
        "boolean" => p.ok,
        "datetime" => p.ink_dim,
        "null" => p.ink_dim,
        _ => p.ink,
    }
}
