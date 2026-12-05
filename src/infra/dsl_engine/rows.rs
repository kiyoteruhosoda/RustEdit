//! Row-level helpers: sort order, context windows and building an output row.

use super::*;

// ── Sorting (R-2) ────────────────────────────────────────────────────────────

/// Order two rows by one key. Nulls sort last in ascending order (and first
/// in descending), which keeps "missing" out of the way of the values the
/// user actually asked to rank.
pub(super) fn compare_for_sort(
    a: Option<&QueryValue>,
    b: Option<&QueryValue>,
) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (a, b) = (
        a.unwrap_or(&QueryValue::Null),
        b.unwrap_or(&QueryValue::Null),
    );
    match (a.is_null(), b.is_null()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        (false, false) => {}
    }
    match (a, b) {
        (QueryValue::Integer(x), QueryValue::Integer(y)) => x.cmp(y),
        (QueryValue::Decimal(x), QueryValue::Decimal(y)) => {
            x.partial_cmp(y).unwrap_or(Ordering::Equal)
        }
        (QueryValue::Integer(x), QueryValue::Decimal(y)) => {
            (*x as f64).partial_cmp(y).unwrap_or(Ordering::Equal)
        }
        (QueryValue::Decimal(x), QueryValue::Integer(y)) => {
            x.partial_cmp(&(*y as f64)).unwrap_or(Ordering::Equal)
        }
        (QueryValue::DateTime(x), QueryValue::DateTime(y)) => x.cmp(y),
        (QueryValue::Boolean(x), QueryValue::Boolean(y)) => x.cmp(y),
        // Mixed / string values fall back to their textual form so the
        // order is at least total and deterministic.
        _ => a
            .as_text()
            .unwrap_or_default()
            .cmp(&b.as_text().unwrap_or_default()),
    }
}

// ── Context expansion ─────────────────────────────────────────────────────────

/// Given the `match_indices` (sorted) plus context window sizes, return a
/// merged sorted list of (line_index, is_match) pairs to emit.
pub(super) fn expand_context_windows(
    match_indices: &[usize],
    total: usize,
    before: u64,
    after: u64,
) -> Vec<(usize, bool)> {
    if total == 0 || match_indices.is_empty() {
        return Vec::new();
    }

    // Compute (start, end) windows clamped to [0, total).
    let mut windows: Vec<(usize, usize)> = match_indices
        .iter()
        .map(|&i| {
            let start = i.saturating_sub(before as usize);
            let end = (i.saturating_add(after as usize)).min(total - 1);
            (start, end)
        })
        .collect();
    windows.sort_unstable();

    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(windows.len());
    for (s, e) in windows {
        match merged.last_mut() {
            Some(last) if s <= last.1 + 1 => last.1 = last.1.max(e),
            _ => merged.push((s, e)),
        }
    }

    let match_set: std::collections::BTreeSet<usize> = match_indices.iter().copied().collect();
    let mut out = Vec::new();
    for (s, e) in merged {
        for i in s..=e {
            out.push((i, match_set.contains(&i)));
        }
    }
    out
}

// ── Row construction ─────────────────────────────────────────────────────────

pub(super) fn build_row(entry: &LineEntry, decoded: &DecodedRow, projected: &[String]) -> QueryRow {
    let values: Vec<QueryValue> = projected
        .iter()
        .map(|col| project_value(col, entry, decoded))
        .collect();
    QueryRow {
        line_number: entry.line_number(),
        byte_offset: entry.byte_offset(),
        row: entry.row,
        byte_len: entry.byte_len,
        render_metadata: decoded.render_metadata.clone(),
        columns: projected.to_vec(),
        values,
    }
}

pub(super) fn project_value(col: &str, entry: &LineEntry, decoded: &DecodedRow) -> QueryValue {
    if let Some(sf) = SpecialField::from_name(col) {
        return special_value(sf, entry, decoded);
    }
    decoded
        .field(col)
        .map(|f| f.typed.clone())
        .unwrap_or(QueryValue::Null)
}

pub(super) fn special_value(
    field: SpecialField,
    entry: &LineEntry,
    decoded: &DecodedRow,
) -> QueryValue {
    match field {
        SpecialField::LineNo => QueryValue::Integer(entry.line_number() as i64),
        SpecialField::Offset => QueryValue::Integer(entry.byte_offset() as i64),
        // N-21: `byteLength` is measured on the SAME text as `raw` — the
        // decoded line without its terminator — so `where byteLength == 5`
        // matches a `hello` line under LF, CRLF and a missing final newline
        // alike. The physical on-disk extent stays available as
        // `rawByteLength`.
        SpecialField::ByteLength => {
            QueryValue::Integer(strip_newline_str(&decoded.raw_text).len() as i64)
        }
        SpecialField::RawByteLength => QueryValue::Integer(entry.byte_len as i64),
        SpecialField::Raw => QueryValue::String(strip_newline(decoded.raw_text.clone())),
        SpecialField::HasNonPrintable => {
            QueryValue::Boolean(decoded.render_metadata.has_non_printable())
        }
        SpecialField::NonPrintableCount => {
            QueryValue::Integer(decoded.render_metadata.non_printable_count as i64)
        }
        SpecialField::HasInvalidBytes => {
            QueryValue::Boolean(decoded.render_metadata.has_invalid_bytes)
        }
    }
}
