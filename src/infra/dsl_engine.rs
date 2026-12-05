//! DSL execution engine for the log-viewer pipeline language defined in
//! `docs/ログビューア DSL 仕様書案.md`.
//!
//! ```text
//! where <condition>
//! | context before <N> after <N>
//! | select <field>, <field>
//! | limit <N>
//! ```
//!
//! # Stage order (N-24)
//!
//! Stages run in the order the user wrote them. `where A | limit 10 | where B`
//! keeps the first ten rows matching `A` and then filters *those* by `B` —
//! it is NOT rewritten into `where A && B | limit 10`. A `select` narrows
//! what later stages may name: referencing a dropped column afterwards is a
//! plan-time error rather than a silent `null`.
//!
//! # One read per line (N-26)
//!
//! Each line is read and decoded exactly once. The leading run of
//! `where` / `limit` / `select` / `export` stages is fused into the scan, and
//! the projected row (plus any sort keys) is built at that moment. When the
//! query asks for `context`, the surrounding lines are captured from the same
//! scan through a bounded before-ring / after-countdown, so the expansion
//! does not go back to disk for lines it already saw.

use std::collections::{HashMap, VecDeque};

use regex::Regex;
use time::PrimitiveDateTime;

use crate::{
    domain::{
        query::{
            LogicalPlan, LogicalStage, SortSpec,
            ast::{
                CompOp, Condition, FieldRef, Literal, Pipeline, SortDirection, SpecialField,
                StringFn,
            },
            datetime_parser::{DateTimeLiteral, offset_of, parse_datetime_literal, utc},
            parse,
        },
        schema::{FieldType, LogSchema},
    },
    error::LogViewError,
    infra::{
        decoder::{DecodedRow, RowDecoder},
        physical_plan::{DslPlanExecutor, ExecutionContext, ExecutionEvent},
        reader::{FileReader, strip_newline, strip_newline_str},
        search_engine::CancelToken,
    },
    types::{LineEntry, LineIndex, QueryResult, QueryRow, QueryValue},
};

const CANCEL_CHECK_INTERVAL: u64 = 1000;

/// Projection used when the query never says `select` (spec §9.2).
fn default_projection() -> Vec<String> {
    vec!["lineNo".to_string(), "raw".to_string()]
}

// ── Public API ────────────────────────────────────────────────────────────────

/// Execute a DSL query string.
#[expect(clippy::too_many_arguments, reason = "legacy")]
pub fn execute_dsl(
    src: &str,
    index: &LineIndex,
    reader: &FileReader,
    decoder: &dyn RowDecoder,
    cancel: &CancelToken,
    on_row: &mut dyn FnMut(&QueryRow),
) -> Result<QueryResult, LogViewError> {
    let pipeline = parse(src)?;
    execute_pipeline(&pipeline, index, reader, decoder, cancel, on_row)
}

/// Execute a parsed pipeline (lower-level entry point used by tests).
#[expect(clippy::too_many_arguments, reason = "legacy")]
pub fn execute_pipeline(
    pipeline: &Pipeline,
    index: &LineIndex,
    reader: &FileReader,
    decoder: &dyn RowDecoder,
    cancel: &CancelToken,
    on_row: &mut dyn FnMut(&QueryRow),
) -> Result<QueryResult, LogViewError> {
    let executor = DslPlanExecutor;
    let ctx = ExecutionContext { tab_id: None };
    executor.execute_pipeline(
        pipeline,
        index,
        reader,
        decoder,
        cancel,
        &ctx,
        |_event: ExecutionEvent| {},
        on_row,
    )
}

/// Compile and run a parsed pipeline. Called by the physical-plan executor,
/// which owns progress / cancellation reporting.
#[expect(clippy::too_many_arguments, reason = "legacy")]
pub(crate) fn execute_pipeline_compiled(
    pipeline: &Pipeline,
    index: &LineIndex,
    reader: &FileReader,
    decoder: &dyn RowDecoder,
    cancel: &CancelToken,
    on_row: &mut dyn FnMut(&QueryRow),
) -> Result<QueryResult, LogViewError> {
    let logical_plan = LogicalPlan::from_pipeline(pipeline);
    let plan = Plan::from_logical_plan(&logical_plan, decoder)?;
    plan.run(index, reader, decoder, cancel, on_row)
}

// ── Plan (compiled, order-preserving pipeline) ────────────────────────────────

/// One executable stage. The list is kept in the user's order (N-24).
enum PhysicalStage {
    Where(CompiledCondition),
    Limit(u64),
    Context {
        before: u64,
        after: u64,
    },
    /// `select` only changes which columns later stages may name — the
    /// projection itself is applied once, when the row is built.
    Select,
    Sort {
        spec: SortSpec,
        /// Slot of this stage's key inside `EmitRow::sort_keys`.
        key_slot: usize,
    },
    Export {
        path: String,
        columns: Vec<String>,
    },
}

impl PhysicalStage {
    /// Stages that force materialization: their output depends on rows the
    /// scan has not produced yet.
    fn is_blocking(&self) -> bool {
        matches!(self, Self::Context { .. } | Self::Sort { .. })
    }
}

struct Plan {
    stages: Vec<PhysicalStage>,
    /// Index of the first stage that forces materialization, or
    /// `stages.len()` when the whole plan streams.
    first_blocking: usize,
    /// Columns of the rows handed to the caller — the LAST `select`, or the
    /// default projection.
    projection: Vec<String>,
    /// Fields each `sort` stage orders by, in stage order.
    sort_key_fields: Vec<String>,
    /// Whether the decoded row must be retained past the scan (a later
    /// `where`, or an `export` that projects differently).
    keep_decoded: bool,
}

impl Plan {
    fn from_logical_plan(
        logical_plan: &LogicalPlan,
        decoder: &dyn RowDecoder,
    ) -> Result<Self, LogViewError> {
        let schema = decoder.schema();
        let known = FieldNames::of(decoder);
        let projection = logical_plan
            .final_projection()
            .map(|c| c.to_vec())
            .unwrap_or_else(default_projection);

        // `visible` tracks what the *current* point of the pipeline can name:
        // `None` until a `select` narrows it (N-24). A later stage naming a
        // dropped column is an error, not a silent null.
        let mut visible: Option<Vec<String>> = None;
        let mut stages = Vec::with_capacity(logical_plan.stages.len());
        let mut sort_key_fields = Vec::new();
        let mut current_projection = projection.clone();
        // Before the first `select`, an export writes the default projection.
        if logical_plan
            .stages
            .iter()
            .any(|s| matches!(s, LogicalStage::Select(_)))
        {
            current_projection = default_projection();
        }

        for stage in &logical_plan.stages {
            match stage {
                LogicalStage::Where(cond) => {
                    // N-22: an unknown column used to resolve to Null and
                    // silently return zero rows, so a typo was
                    // indistinguishable from "no matches".
                    check_condition_fields(cond, &known, visible.as_deref())?;
                    stages.push(PhysicalStage::Where(compile_condition(cond, schema)?));
                }
                LogicalStage::Context { before, after } => stages.push(PhysicalStage::Context {
                    before: *before,
                    after: *after,
                }),
                LogicalStage::Select(cols) => {
                    for c in cols {
                        check_field("select", c, &known, visible.as_deref())?;
                    }
                    visible = Some(cols.clone());
                    current_projection = cols.clone();
                    stages.push(PhysicalStage::Select);
                }
                LogicalStage::Limit(n) => stages.push(PhysicalStage::Limit(*n)),
                LogicalStage::Sort(spec) => {
                    check_field("sort", &spec.field, &known, visible.as_deref())?;
                    let key_slot = sort_key_fields.len();
                    sort_key_fields.push(spec.field.clone());
                    stages.push(PhysicalStage::Sort {
                        spec: spec.clone(),
                        key_slot,
                    });
                }
                LogicalStage::Export(path) => stages.push(PhysicalStage::Export {
                    path: path.clone(),
                    columns: current_projection.clone(),
                }),
            }
        }

        let first_blocking = stages
            .iter()
            .position(PhysicalStage::is_blocking)
            .unwrap_or(stages.len());
        // Only the materialized tail can still need the decoded row: an
        // export inside the streamed prefix projects its own columns while
        // the line is being scanned.
        let keep_decoded = stages[first_blocking..].iter().any(|s| match s {
            PhysicalStage::Where(_) => true,
            PhysicalStage::Export { columns, .. } => columns != &projection,
            _ => false,
        });

        Ok(Self {
            stages,
            first_blocking,
            projection,
            sort_key_fields,
            keep_decoded,
        })
    }

    /// True when a full `limit` at `stage_idx` may stop the scan outright.
    ///
    /// An `export` written BEFORE the limit must still receive every row the
    /// query would have produced (`export "all.csv" | limit 10` writes the
    /// whole file and shows ten rows), so stopping early would silently
    /// truncate its output — the scan cut-off is an optimization and must not
    /// change what reaches disk.
    fn limit_may_stop_scan(&self, stage_idx: usize) -> bool {
        !self.stages[..stage_idx]
            .iter()
            .any(|s| matches!(s, PhysicalStage::Export { .. }))
    }

    fn max_context(&self) -> (u64, u64) {
        self.stages
            .iter()
            .fold((0, 0), |(b, a), stage| match stage {
                PhysicalStage::Context { before, after } => (b.max(*before), a.max(*after)),
                _ => (b, a),
            })
    }

    #[expect(clippy::too_many_arguments, reason = "legacy")]
    fn run(
        &self,
        index: &LineIndex,
        reader: &FileReader,
        decoder: &dyn RowDecoder,
        cancel: &CancelToken,
        on_row: &mut dyn FnMut(&QueryRow),
    ) -> Result<QueryResult, LogViewError> {
        let first_blocking = self.first_blocking;
        let streaming = first_blocking == self.stages.len();

        let mut scan = ScanState::new(self);
        let total = index.len();
        let mut cancelled = false;
        let mut scanned = 0u64;
        let mut rows: Vec<EmitRow> = Vec::new();

        for i in 0..total {
            if scan.saturated {
                break;
            }
            if scanned.is_multiple_of(CANCEL_CHECK_INTERVAL) && cancel.is_cancelled() {
                cancelled = true;
                break;
            }
            let Some(entry) = index.entry_at(i) else {
                break;
            };
            scanned += 1;
            let raw = reader.read_raw(&entry)?;
            let decoded = decoder.decode_row(&raw)?;

            let outcome = scan.feed(self, i, &entry, &decoded)?;
            if let ScanOutcome::Emit(row) = outcome {
                if streaming {
                    on_row(&row.row);
                }
                rows.push(*row);
            }
        }
        // Exports that sit inside the streamed prefix write exactly the rows
        // that reached them, which is not the same set as the final result.
        for (stage_idx, buffered) in std::mem::take(&mut scan.export_buffers) {
            if let PhysicalStage::Export { path, columns } = &self.stages[stage_idx] {
                write_export(path, columns, &buffered)?;
            }
        }

        // Materialized phase: everything from the first blocking stage on.
        for stage in self.stages.iter().skip(first_blocking) {
            match stage {
                PhysicalStage::Where(cond) => {
                    rows.retain(|r| match &r.decoded {
                        Some(d) => eval_condition(cond, &r.entry, d),
                        None => true,
                    });
                }
                PhysicalStage::Limit(n) => rows.truncate(*n as usize),
                PhysicalStage::Context { before, after } => {
                    rows = self.expand_context(
                        rows, *before, *after, total, index, reader, decoder, &mut scan,
                    )?;
                }
                PhysicalStage::Select => {}
                PhysicalStage::Sort { spec, key_slot } => {
                    // Stable sort: an earlier `sort` stage stays the tie
                    // breaker, which is what "sort a | sort b" means.
                    let dir = spec.direction;
                    let slot = *key_slot;
                    rows.sort_by(|a, b| {
                        let ord = compare_for_sort(a.sort_keys.get(slot), b.sort_keys.get(slot));
                        match dir {
                            SortDirection::Asc => ord,
                            SortDirection::Desc => ord.reverse(),
                        }
                    });
                }
                PhysicalStage::Export { path, columns } => {
                    let projected = self.project_rows(&rows, columns);
                    write_export(path, columns, &projected)?;
                }
            }
        }

        if !streaming {
            for row in &rows {
                on_row(&row.row);
            }
        }

        Ok(QueryResult {
            columns: self.projection.clone(),
            rows: rows.into_iter().map(|r| r.row).collect(),
            scanned,
            cancelled,
        })
    }

    /// Rows re-projected onto `columns` (only used by an `export` whose
    /// projection differs from the final one).
    fn project_rows(&self, rows: &[EmitRow], columns: &[String]) -> Vec<QueryRow> {
        if columns == self.projection.as_slice() {
            return rows.iter().map(|r| r.row.clone()).collect();
        }
        rows.iter()
            .map(|r| match &r.decoded {
                Some(d) => build_row(&r.entry, d, columns),
                None => r.row.clone(),
            })
            .collect()
    }

    /// Expand `before` / `after` windows around the current rows, reusing the
    /// lines the scan already decoded (N-26) and only reading the ones it
    /// never saw.
    #[expect(clippy::too_many_arguments, reason = "legacy")]
    fn expand_context(
        &self,
        rows: Vec<EmitRow>,
        before: u64,
        after: u64,
        total: usize,
        index: &LineIndex,
        reader: &FileReader,
        decoder: &dyn RowDecoder,
        scan: &mut ScanState,
    ) -> Result<Vec<EmitRow>, LogViewError> {
        if (before == 0 && after == 0) || rows.is_empty() {
            return Ok(rows);
        }
        let mut match_indices: Vec<usize> = rows.iter().map(|r| r.idx).collect();
        match_indices.sort_unstable();
        let plan_windows = expand_context_windows(&match_indices, total, before, after);

        let mut existing: HashMap<usize, EmitRow> = rows.into_iter().map(|r| (r.idx, r)).collect();
        let mut out = Vec::with_capacity(plan_windows.len());
        for (idx, is_match) in plan_windows {
            if let Some(row) = existing.remove(&idx) {
                out.push(row);
                continue;
            }
            let (entry, decoded) = match scan.context_cache.remove(&idx) {
                Some(hit) => hit,
                None => {
                    let Some(entry) = index.entry_at(idx) else {
                        continue;
                    };
                    let raw = reader.read_raw(&entry)?;
                    let decoded = decoder.decode_row(&raw)?;
                    (entry, decoded)
                }
            };
            out.push(self.make_row(idx, entry, decoded, is_match));
        }
        Ok(out)
    }

    fn make_row(
        &self,
        idx: usize,
        entry: LineEntry,
        decoded: DecodedRow,
        is_match: bool,
    ) -> EmitRow {
        let row = build_row(&entry, &decoded, &self.projection);
        let sort_keys = self
            .sort_key_fields
            .iter()
            .map(|f| project_value(f, &entry, &decoded))
            .collect();
        EmitRow {
            idx,
            entry,
            decoded: self.keep_decoded.then_some(decoded),
            row,
            sort_keys,
            is_match,
        }
    }
}

fn write_export(path: &str, columns: &[String], rows: &[QueryRow]) -> Result<(), LogViewError> {
    crate::infra::export_writer::ExportWriter::write_query_rows(
        columns,
        rows,
        std::path::Path::new(path),
        crate::types::ExportEncoding::Utf8,
    )?;
    Ok(())
}

/// A row that survived the scan, together with everything later stages need.
struct EmitRow {
    idx: usize,
    entry: LineEntry,
    /// Retained only when a later stage evaluates fields (`Plan::keep_decoded`).
    decoded: Option<DecodedRow>,
    row: QueryRow,
    sort_keys: Vec<QueryValue>,
    /// False for lines pulled in purely as `context`.
    #[allow(dead_code)]
    is_match: bool,
}

enum ScanOutcome {
    Emit(Box<EmitRow>),
    Drop,
}

/// Per-scan mutable state: the streamed prefix's limit counters and export
/// buffers, plus the bounded context cache (N-26).
struct ScanState {
    limit_counts: Vec<u64>,
    export_buffers: Vec<(usize, Vec<QueryRow>)>,
    /// True once a `limit` in the streamed prefix is full: no later line can
    /// reach the output, so the scan can stop.
    saturated: bool,
    context_before: u64,
    context_after: u64,
    ring: VecDeque<(usize, LineEntry, DecodedRow)>,
    after_left: u64,
    context_cache: HashMap<usize, (LineEntry, DecodedRow)>,
    /// Whether the context cache is worth filling at all. When nothing
    /// precedes the first blocking stage every scanned line already becomes
    /// an `EmitRow`, so the cache would hold a second copy of the entire file
    /// that `expand_context` never reads.
    caches_context: bool,
}

impl ScanState {
    fn new(plan: &Plan) -> Self {
        let (context_before, context_after) = plan.max_context();
        let wants_context = context_before > 0 || context_after > 0;
        Self {
            limit_counts: vec![0; plan.stages.len()],
            export_buffers: Vec::new(),
            saturated: false,
            context_before,
            context_after,
            ring: VecDeque::new(),
            after_left: 0,
            context_cache: HashMap::new(),
            caches_context: wants_context && plan.first_blocking > 0,
        }
    }

    fn export_buffer(&mut self, stage_idx: usize) -> &mut Vec<QueryRow> {
        if let Some(pos) = self
            .export_buffers
            .iter()
            .position(|(i, _)| *i == stage_idx)
        {
            return &mut self.export_buffers[pos].1;
        }
        self.export_buffers.push((stage_idx, Vec::new()));
        let last = self.export_buffers.len() - 1;
        &mut self.export_buffers[last].1
    }

    /// Push one scanned line through the streamed prefix of the plan.
    fn feed(
        &mut self,
        plan: &Plan,
        idx: usize,
        entry: &LineEntry,
        decoded: &DecodedRow,
    ) -> Result<ScanOutcome, LogViewError> {
        let wants_context = self.caches_context;
        if wants_context && self.after_left > 0 {
            self.context_cache
                .insert(idx, (entry.clone(), decoded.clone()));
            self.after_left -= 1;
        }

        let mut built: Option<QueryRow> = None;
        let mut passed = true;
        for (stage_idx, stage) in plan.stages.iter().enumerate() {
            if stage.is_blocking() {
                break;
            }
            match stage {
                PhysicalStage::Where(cond) => {
                    if !eval_condition(cond, entry, decoded) {
                        passed = false;
                        break;
                    }
                }
                PhysicalStage::Limit(n) => {
                    if self.limit_counts[stage_idx] >= *n {
                        // Nothing downstream of a full `limit` can ever emit
                        // again — stop the scan after this line, unless an
                        // earlier `export` still needs the rest of the file.
                        self.saturated = plan.limit_may_stop_scan(stage_idx);
                        passed = false;
                        break;
                    }
                    self.limit_counts[stage_idx] += 1;
                }
                PhysicalStage::Select => {}
                PhysicalStage::Export { columns, .. } => {
                    // The export writes the projection in effect AT ITS OWN
                    // position, which is not necessarily the final one: with
                    // `export "f" | select lineNo` the file's header still
                    // names the default columns.
                    let row = if columns.as_slice() == plan.projection.as_slice() {
                        built
                            .get_or_insert_with(|| build_row(entry, decoded, &plan.projection))
                            .clone()
                    } else {
                        build_row(entry, decoded, columns)
                    };
                    self.export_buffer(stage_idx).push(row);
                }
                PhysicalStage::Context { .. } | PhysicalStage::Sort { .. } => break,
            }
        }

        if wants_context {
            if passed {
                for (i, e, d) in self.ring.drain(..) {
                    self.context_cache.insert(i, (e, d));
                }
                self.after_left = self.context_after;
            }
            if self.context_before > 0 {
                self.ring.push_back((idx, entry.clone(), decoded.clone()));
                while self.ring.len() > self.context_before as usize {
                    self.ring.pop_front();
                }
            }
        }

        if !passed {
            return Ok(ScanOutcome::Drop);
        }
        let row = built.unwrap_or_else(|| build_row(entry, decoded, &plan.projection));
        let sort_keys = plan
            .sort_key_fields
            .iter()
            .map(|f| project_value(f, entry, decoded))
            .collect();
        Ok(ScanOutcome::Emit(Box::new(EmitRow {
            idx,
            entry: entry.clone(),
            decoded: plan.keep_decoded.then(|| decoded.clone()),
            row,
            sort_keys,
            is_match: true,
        })))
    }
}

// ── Field-name validation (N-22 / N-24) ──────────────────────────────────────

/// The set of named fields a query may reference, or `None` when the
/// decoder discovers its fields per row and nothing can be validated.
struct FieldNames(Option<Vec<String>>);

impl FieldNames {
    fn of(decoder: &dyn RowDecoder) -> FieldNames {
        FieldNames(decoder.known_field_names())
    }

    /// Reject `name` unless it is a special field or a known column.
    fn check(&self, stage: &str, name: &str) -> Result<(), LogViewError> {
        if SpecialField::from_name(name).is_some() {
            return Ok(());
        }
        let Some(known) = &self.0 else {
            return Ok(()); // dynamic field set — resolved at evaluation time
        };
        if known.iter().any(|c| c == name) {
            return Ok(());
        }
        let hint = if known.is_empty() {
            "no schema is applied, so only the built-in fields are available".to_string()
        } else {
            format!("known fields: {}", known.join(", "))
        };
        Err(LogViewError::Schema(format!(
            "{stage}: unknown field '{name}' ({hint})"
        )))
    }
}

/// Validate one field reference at its position in the pipeline.
///
/// `visible` is `Some` once a `select` has narrowed the row: after
/// `select lineNo`, a later `| where level == "x"` names a column the row no
/// longer carries, and saying so beats matching nothing (N-24).
fn check_field(
    stage: &str,
    name: &str,
    known: &FieldNames,
    visible: Option<&[String]>,
) -> Result<(), LogViewError> {
    if let Some(cols) = visible {
        // `lineNo` and `line_no` name the same special field, so a `select`
        // written with one spelling must not reject the other.
        let canon = |c: &str| {
            SpecialField::from_name(c)
                .map(|s| s.canonical_name().to_string())
                .unwrap_or_else(|| c.to_string())
        };
        let wanted = canon(name);
        if cols.iter().any(|c| c == name || canon(c) == wanted) {
            return Ok(());
        }
        return Err(LogViewError::Schema(format!(
            "{stage}: field '{name}' is not selected (available: {})",
            cols.join(", ")
        )));
    }
    known.check(stage, name)
}

fn check_condition_fields(
    cond: &Condition,
    known: &FieldNames,
    visible: Option<&[String]>,
) -> Result<(), LogViewError> {
    match cond {
        Condition::And(l, r) | Condition::Or(l, r) => {
            check_condition_fields(l, known, visible)?;
            check_condition_fields(r, known, visible)
        }
        Condition::Not(c) => check_condition_fields(c, known, visible),
        Condition::Compare { field, .. }
        | Condition::Between { field, .. }
        | Condition::StringCall { field, .. }
        | Condition::NullCheck { field, .. } => match field {
            FieldRef::Special(s) => check_field("where", s.canonical_name(), known, visible),
            FieldRef::Named(name) => check_field("where", name, known, visible),
        },
    }
}

// ── Sorting (R-2) ────────────────────────────────────────────────────────────

/// Order two rows by one key. Nulls sort last in ascending order (and first
/// in descending), which keeps "missing" out of the way of the values the
/// user actually asked to rank.
fn compare_for_sort(a: Option<&QueryValue>, b: Option<&QueryValue>) -> std::cmp::Ordering {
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
fn expand_context_windows(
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

fn build_row(entry: &LineEntry, decoded: &DecodedRow, projected: &[String]) -> QueryRow {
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

fn project_value(col: &str, entry: &LineEntry, decoded: &DecodedRow) -> QueryValue {
    if let Some(sf) = SpecialField::from_name(col) {
        return special_value(sf, entry, decoded);
    }
    decoded
        .field(col)
        .map(|f| f.typed.clone())
        .unwrap_or(QueryValue::Null)
}

fn special_value(field: SpecialField, entry: &LineEntry, decoded: &DecodedRow) -> QueryValue {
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

// ── Compiled condition (regexes pre-built) ───────────────────────────────────

/// The right-hand side of a comparison, after compilation.
///
/// N-25: a datetime literal without an offset is NOT an instant yet. It is
/// resolved against the offset of the value it is compared with, so
/// `between "2026-04-01" and "2026-04-02"` means midnight-to-midnight IN THE
/// LOG'S timezone rather than in UTC.
#[derive(Debug, Clone)]
enum Operand {
    Value(QueryValue),
    LocalDateTime(PrimitiveDateTime),
}

impl Operand {
    /// The value to compare against `lhs`.
    fn resolve_against(&self, lhs: &QueryValue) -> QueryValue {
        match self {
            Self::Value(v) => v.clone(),
            Self::LocalDateTime(naive) => {
                let offset = offset_of(lhs).unwrap_or_else(utc);
                DateTimeLiteral::Local(*naive)
                    .resolve(offset)
                    .map(QueryValue::DateTime)
                    .unwrap_or(QueryValue::Null)
            }
        }
    }
}

enum CompiledCondition {
    And(Box<CompiledCondition>, Box<CompiledCondition>),
    Or(Box<CompiledCondition>, Box<CompiledCondition>),
    Not(Box<CompiledCondition>),
    Compare {
        field: FieldRef,
        op: CompOp,
        value: Operand,
    },
    Contains {
        field: FieldRef,
        needle: String,
    },
    StartsWith {
        field: FieldRef,
        prefix: String,
    },
    EndsWith {
        field: FieldRef,
        suffix: String,
    },
    Regex {
        field: FieldRef,
        re: Regex,
    },
    StringEmpty {
        field: FieldRef,
        negated: bool,
    },
    HasNonPrintable {
        field: FieldRef,
    },
    /// Pre-compiled `LIKE` pattern. The regex is anchored and already
    /// has SQL `%`/`_` semantics applied; nothing else to do at eval time.
    Like {
        field: FieldRef,
        re: Regex,
    },
    Between {
        field: FieldRef,
        low: Operand,
        high: Operand,
    },
    NullCheck {
        field: FieldRef,
        is_null: bool,
    },
}

fn compile_condition(
    cond: &Condition,
    schema: Option<&LogSchema>,
) -> Result<CompiledCondition, LogViewError> {
    Ok(match cond {
        Condition::And(l, r) => CompiledCondition::And(
            Box::new(compile_condition(l, schema)?),
            Box::new(compile_condition(r, schema)?),
        ),
        Condition::Or(l, r) => CompiledCondition::Or(
            Box::new(compile_condition(l, schema)?),
            Box::new(compile_condition(r, schema)?),
        ),
        Condition::Not(c) => CompiledCondition::Not(Box::new(compile_condition(c, schema)?)),
        Condition::Compare { field, op, value } => {
            let typed = lift_literal(value, field, schema)?;
            CompiledCondition::Compare {
                field: field.clone(),
                op: *op,
                value: typed,
            }
        }
        Condition::StringCall { field, call } => match call {
            StringFn::Contains(s) => CompiledCondition::Contains {
                field: field.clone(),
                needle: s.clone(),
            },
            StringFn::StartsWith(s) => CompiledCondition::StartsWith {
                field: field.clone(),
                prefix: s.clone(),
            },
            StringFn::EndsWith(s) => CompiledCondition::EndsWith {
                field: field.clone(),
                suffix: s.clone(),
            },
            StringFn::Regex(s) => CompiledCondition::Regex {
                field: field.clone(),
                re: Regex::new(s)?,
            },
            StringFn::Like(p) => CompiledCondition::Like {
                field: field.clone(),
                re: Regex::new(&like_to_regex(p))?,
            },
            StringFn::IsEmpty => CompiledCondition::StringEmpty {
                field: field.clone(),
                negated: false,
            },
            StringFn::IsNotEmpty => CompiledCondition::StringEmpty {
                field: field.clone(),
                negated: true,
            },
            StringFn::HasNonPrintable => CompiledCondition::HasNonPrintable {
                field: field.clone(),
            },
        },
        Condition::Between { field, low, high } => CompiledCondition::Between {
            field: field.clone(),
            low: lift_literal(low, field, schema)?,
            high: lift_literal(high, field, schema)?,
        },
        Condition::NullCheck { field, is_null } => CompiledCondition::NullCheck {
            field: field.clone(),
            is_null: *is_null,
        },
    })
}

/// Mirror of `domain::query::evaluator::like_to_regex` — kept here so
/// the compile pass doesn't reach across the layer boundary.
fn like_to_regex(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 4);
    out.push('^');
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(next @ ('%' | '_' | '\\')) => {
                    if matches!(next, '\\') {
                        out.push_str(r"\\");
                    } else {
                        out.push(next);
                    }
                }
                Some(other) => {
                    out.push_str(&regex::escape("\\"));
                    out.push_str(&regex::escape(&other.to_string()));
                }
                None => out.push_str(&regex::escape("\\")),
            },
            '%' => out.push_str(".*"),
            '_' => out.push('.'),
            other => out.push_str(&regex::escape(&other.to_string())),
        }
    }
    out.push('$');
    out
}

/// Coerce a literal into the type expected by the field, where known.
///
/// A datetime literal keeps its "did it carry an offset?" distinction
/// (N-25) instead of being pinned to UTC here.
fn lift_literal(
    lit: &Literal,
    field: &FieldRef,
    schema: Option<&LogSchema>,
) -> Result<Operand, LogViewError> {
    let target_type = field_type_of(field, schema);
    let coerced = match (lit, target_type) {
        (Literal::String(s), Some(FieldType::DateTime)) => {
            return Ok(match parse_datetime_literal(s) {
                Some(DateTimeLiteral::Fixed(dt)) => Operand::Value(QueryValue::DateTime(dt)),
                Some(DateTimeLiteral::Local(naive)) => Operand::LocalDateTime(naive),
                // Not a datetime at all — `null`, per the type rules, so the
                // comparison simply never matches.
                None => Operand::Value(QueryValue::Null),
            });
        }
        (Literal::String(s), Some(FieldType::Integer)) => FieldType::Integer.parse(s),
        (Literal::String(s), Some(FieldType::Decimal)) => FieldType::Decimal.parse(s),
        (Literal::String(s), Some(FieldType::Boolean)) => FieldType::Boolean.parse(s),
        (Literal::String(s), _) => QueryValue::String(s.clone()),
        (Literal::Integer(n), _) => QueryValue::Integer(*n),
        (Literal::Decimal(d), _) => QueryValue::Decimal(*d),
        (Literal::Boolean(b), _) => QueryValue::Boolean(*b),
        (Literal::Null, _) => QueryValue::Null,
    };
    Ok(Operand::Value(coerced))
}

fn field_type_of(field: &FieldRef, schema: Option<&LogSchema>) -> Option<FieldType> {
    match field {
        FieldRef::Special(SpecialField::LineNo)
        | FieldRef::Special(SpecialField::Offset)
        | FieldRef::Special(SpecialField::ByteLength)
        | FieldRef::Special(SpecialField::RawByteLength)
        | FieldRef::Special(SpecialField::NonPrintableCount) => Some(FieldType::Integer),
        FieldRef::Special(SpecialField::Raw) => Some(FieldType::String),
        FieldRef::Special(SpecialField::HasNonPrintable)
        | FieldRef::Special(SpecialField::HasInvalidBytes) => Some(FieldType::Boolean),
        FieldRef::Named(name) => schema
            .and_then(|s| s.field(name))
            .map(|f| f.field_type.clone()),
    }
}

// ── Evaluation ───────────────────────────────────────────────────────────────

fn eval_condition(cond: &CompiledCondition, entry: &LineEntry, row: &DecodedRow) -> bool {
    match cond {
        CompiledCondition::And(l, r) => {
            eval_condition(l, entry, row) && eval_condition(r, entry, row)
        }
        CompiledCondition::Or(l, r) => {
            eval_condition(l, entry, row) || eval_condition(r, entry, row)
        }
        CompiledCondition::Not(c) => !eval_condition(c, entry, row),
        CompiledCondition::Compare { field, op, value } => {
            let lhs = resolve_value(field, entry, row);
            let rhs = value.resolve_against(&lhs);
            compare_typed(&lhs, *op, &rhs)
        }
        CompiledCondition::Contains { field, needle } => string_view(field, entry, row)
            .map(|s| s.contains(needle.as_str()))
            .unwrap_or(false),
        CompiledCondition::StartsWith { field, prefix } => string_view(field, entry, row)
            .map(|s| s.starts_with(prefix.as_str()))
            .unwrap_or(false),
        CompiledCondition::EndsWith { field, suffix } => string_view(field, entry, row)
            .map(|s| s.ends_with(suffix.as_str()))
            .unwrap_or(false),
        CompiledCondition::Regex { field, re } => string_view(field, entry, row)
            .map(|s| re.is_match(&s))
            .unwrap_or(false),
        CompiledCondition::StringEmpty { field, negated } => {
            let empty = string_view(field, entry, row)
                .map(|s| s.is_empty())
                .unwrap_or(true);
            if *negated { !empty } else { empty }
        }
        CompiledCondition::HasNonPrintable { field } => string_view(field, entry, row)
            .map(|s| has_non_printable(&s))
            .unwrap_or(false),
        CompiledCondition::Like { field, re } => string_view(field, entry, row)
            .map(|s| re.is_match(&s))
            .unwrap_or(false),
        CompiledCondition::Between { field, low, high } => {
            let lhs = resolve_value(field, entry, row);
            if lhs.is_null() {
                return false;
            }
            let (low, high) = (low.resolve_against(&lhs), high.resolve_against(&lhs));
            compare_typed(&lhs, CompOp::Ge, &low) && compare_typed(&lhs, CompOp::Le, &high)
        }
        CompiledCondition::NullCheck { field, is_null } => {
            let lhs = resolve_value(field, entry, row);
            if *is_null {
                lhs.is_null()
            } else {
                !lhs.is_null()
            }
        }
    }
}

fn has_non_printable(text: &str) -> bool {
    text.contains("\\x00")
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

fn resolve_value(field: &FieldRef, entry: &LineEntry, row: &DecodedRow) -> QueryValue {
    match field {
        FieldRef::Special(s) => special_value(*s, entry, row),
        FieldRef::Named(name) => row
            .field(name)
            .map(|f| f.typed.clone())
            .unwrap_or(QueryValue::Null),
    }
}

fn string_view(field: &FieldRef, entry: &LineEntry, row: &DecodedRow) -> Option<String> {
    match field {
        FieldRef::Special(SpecialField::Raw) => Some(strip_newline(row.raw_text.clone())),
        _ => resolve_value(field, entry, row).as_text(),
    }
}

fn compare_typed(lhs: &QueryValue, op: CompOp, rhs: &QueryValue) -> bool {
    use std::cmp::Ordering;
    let ord: Option<Ordering> = match (lhs, rhs) {
        (QueryValue::Null, _) | (_, QueryValue::Null) => None,
        (QueryValue::Integer(a), QueryValue::Integer(b)) => Some(a.cmp(b)),
        (QueryValue::Decimal(a), QueryValue::Decimal(b)) => a.partial_cmp(b),
        (QueryValue::Integer(a), QueryValue::Decimal(b)) => (*a as f64).partial_cmp(b),
        (QueryValue::Decimal(a), QueryValue::Integer(b)) => a.partial_cmp(&(*b as f64)),
        (QueryValue::String(a), QueryValue::String(b)) => Some(a.cmp(b)),
        (QueryValue::DateTime(a), QueryValue::DateTime(b)) => Some(a.cmp(b)),
        (QueryValue::Boolean(a), QueryValue::Boolean(b)) => Some(a.cmp(b)),
        _ => None,
    };
    match (op, ord) {
        (CompOp::Eq, Some(Ordering::Equal)) => true,
        // `!=` must be the exact negation of `==`: incomparable operands
        // (type mismatch, Null involved) are "not equal", so Ne is true
        // even when no ordering exists.
        (CompOp::Ne, o) => o != Some(Ordering::Equal),
        (CompOp::Lt, Some(Ordering::Less)) => true,
        (CompOp::Le, Some(o)) => o != Ordering::Greater,
        (CompOp::Gt, Some(Ordering::Greater)) => true,
        (CompOp::Ge, Some(o)) => o != Ordering::Less,
        _ => false,
    }
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        domain::schema::{FieldType, LogSchema, SchemaField},
        infra::{
            decoder::{DelimitedDecoder, JsonlDecoder, RawDecoder, RowDecoder},
            index_builder::IndexBuilder,
            reader::FileReader,
            search_engine::cancel_pair,
        },
        types::FileEncoding,
    };
    use std::collections::BTreeMap;
    use std::io::Write;
    use tempfile::NamedTempFile;

    fn write_file(content: &[u8]) -> NamedTempFile {
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(content).unwrap();
        f.flush().unwrap();
        f
    }

    fn setup(content: &[u8]) -> (NamedTempFile, LineIndex, FileReader) {
        let f = write_file(content);
        let idx = IndexBuilder::build(f.path(), Some(FileEncoding::Utf8), |_| {}).unwrap();
        let reader = FileReader::open(f.path(), FileEncoding::Utf8).unwrap();
        (f, idx, reader)
    }

    fn run_dsl(content: &[u8], decoder: Box<dyn RowDecoder>, src: &str) -> QueryResult {
        let (_f, idx, reader) = setup(content);
        let (token, _) = cancel_pair();
        let mut emitted: Vec<u64> = Vec::new();
        let mut cb = |row: &QueryRow| {
            emitted.push(row.line_number());
        };
        execute_dsl(src, &idx, &reader, decoder.as_ref(), &token, &mut cb).unwrap()
    }

    #[test]
    fn jsonl_query_survives_blank_and_malformed_lines() {
        // N-5 regression: one blank / non-JSON line aborted the whole query
        // with "JSON Lines parse error" and zero results.
        let r = run_dsl(
            b"{\"a\":1}\n\n{\"a\":2}\nstack trace line\n",
            Box::new(JsonlDecoder::new(FileEncoding::Utf8, None)),
            "where raw.contains(\"a\")",
        );
        assert_eq!(r.scanned, 4);
        // Lines 1, 3 and 4 contain "a"; the blank line simply doesn't match.
        assert_eq!(r.rows.len(), 3);
    }

    #[test]
    fn where_raw_contains() {
        let r = run_dsl(
            b"INFO ok\nERROR boom\nWARN slow\nERROR retry\n",
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            "where raw.contains(\"ERROR\")",
        );
        assert_eq!(r.rows.len(), 2);
        assert_eq!(r.rows[0].line_number(), 2);
        assert_eq!(r.rows[1].line_number(), 4);
    }

    #[test]
    fn where_raw_has_non_printable_detects_visible_nul_marker() {
        let r = run_dsl(
            b"INFO ok\nbad\x00line\nWARN\n",
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            "where raw.hasNonPrintable()",
        );
        assert_eq!(r.rows.len(), 1);
        assert_eq!(r.rows[0].line_number(), 2);
    }

    #[test]
    fn where_raw_regex_with_context() {
        let r = run_dsl(
            b"a\nb\nERROR1\nc\nd\nWARN1\ne\nf\n",
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            "where raw.regex(\"ERROR|WARN\") | context before 1 after 1",
        );
        // Match lines: 3, 6 → windows [2,4] + [5,7] merge into [2,7]
        let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
        assert_eq!(lines, vec![2, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn where_lineno_range() {
        let r = run_dsl(
            b"a\nb\nc\nd\ne\nf\ng\n",
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            "where lineNo >= 3 && lineNo <= 5",
        );
        let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
        assert_eq!(lines, vec![3, 4, 5]);
    }

    #[test]
    fn select_explicit_columns() {
        let r = run_dsl(
            b"hello\nworld\n",
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            "where lineNo >= 1 | select lineNo, raw",
        );
        assert_eq!(r.columns, vec!["lineNo", "raw"]);
        assert_eq!(r.rows[0].values[0], QueryValue::Integer(1));
        match &r.rows[0].values[1] {
            QueryValue::String(s) => assert_eq!(s, "hello"),
            other => panic!("expected string raw, got {other:?}"),
        }
    }

    #[test]
    fn limit_clauses() {
        let r = run_dsl(
            b"a\nb\nc\nd\ne\n",
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            "where lineNo >= 1 | limit 2",
        );
        assert_eq!(r.rows.len(), 2);
    }

    #[test]
    fn unknown_field_in_select_errors() {
        let (_f, idx, reader) = setup(b"x\n");
        let (token, _) = cancel_pair();
        let res = execute_dsl(
            "where lineNo >= 1 | select bogus",
            &idx,
            &reader,
            &RawDecoder::new(FileEncoding::Utf8),
            &token,
            &mut |_| {},
        );
        assert!(res.is_err());
    }

    fn level_msg_schema() -> LogSchema {
        LogSchema {
            name: "test".into(),
            format: "csv".into(),
            encoding: None,
            delimiter: Some(','),
            columns: vec![
                SchemaField {
                    name: "level".into(),
                    field_type: FieldType::String,
                },
                SchemaField {
                    name: "statusCode".into(),
                    field_type: FieldType::Integer,
                },
                SchemaField {
                    name: "message".into(),
                    field_type: FieldType::String,
                },
            ],
            metadata: BTreeMap::new(),
        }
    }

    #[test]
    fn typed_compare_with_schema() {
        let r = run_dsl(
            b"INFO,200,ok\nERROR,500,boom\nWARN,404,slow\nERROR,503,timeout\n",
            Box::new(DelimitedDecoder::new(
                FileEncoding::Utf8,
                ',',
                Some(level_msg_schema()),
            )),
            "where level == \"ERROR\" && statusCode >= 500",
        );
        let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
        assert_eq!(lines, vec![2, 4]);
    }

    #[test]
    fn null_check_for_unparseable_typed_field() {
        // statusCode is Integer; "abc" → null
        let r = run_dsl(
            b"INFO,200,ok\nINFO,abc,bad\nINFO,404,not-found\n",
            Box::new(DelimitedDecoder::new(
                FileEncoding::Utf8,
                ',',
                Some(level_msg_schema()),
            )),
            "where statusCode == null",
        );
        assert_eq!(r.rows.len(), 1);
        assert_eq!(r.rows[0].line_number(), 2);
    }

    #[test]
    fn jsonl_typed_decode_with_schema() {
        let schema = LogSchema {
            name: "j".into(),
            format: "jsonl".into(),
            encoding: None,
            delimiter: None,
            columns: vec![
                SchemaField {
                    name: "level".into(),
                    field_type: FieldType::String,
                },
                SchemaField {
                    name: "statusCode".into(),
                    field_type: FieldType::Integer,
                },
            ],
            metadata: BTreeMap::new(),
        };
        let r = run_dsl(
            b"{\"level\":\"INFO\",\"statusCode\":200}\n{\"level\":\"ERROR\",\"statusCode\":500}\n",
            Box::new(JsonlDecoder::new(FileEncoding::Utf8, Some(schema))),
            "where level == \"ERROR\"",
        );
        assert_eq!(r.rows.len(), 1);
        assert_eq!(r.rows[0].line_number(), 2);
    }

    #[test]
    fn not_operator_excludes_lines() {
        let r = run_dsl(
            b"INFO ok\nDEBUG hi\nERROR boom\n",
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            "where !raw.contains(\"DEBUG\")",
        );
        assert_eq!(r.rows.len(), 2);
    }

    #[test]
    fn limit_applies_to_match_lines_then_context_expands() {
        let r = run_dsl(
            b"x\nERROR\nx\nERROR\nx\nERROR\nx\n",
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            "where raw.contains(\"ERROR\") | limit 2 | context before 1 after 1",
        );
        // Limit caps to first 2 ERROR matches (lines 2 and 4)
        // Context windows [1,3] + [3,5] → merged [1,5]
        let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
        assert_eq!(lines, vec![1, 2, 3, 4, 5]);
    }

    #[test]
    fn limit_zero_returns_no_rows() {
        let r = run_dsl(
            b"a\nb\nc\n",
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            "where lineNo >= 1 | limit 0",
        );
        assert_eq!(r.rows.len(), 0, "limit 0 must yield zero rows (N-9)");
    }

    #[test]
    fn ne_matches_on_type_mismatch() {
        // level is a String column; comparing it to an integer can never be
        // equal, so `!=` must match every row (N-6: `!=` is the negation
        // of `==`, not "comparable and different").
        let r = run_dsl(
            b"INFO,200,ok\nERROR,500,boom\n",
            Box::new(DelimitedDecoder::new(
                FileEncoding::Utf8,
                ',',
                Some(level_msg_schema()),
            )),
            "where level != 5",
        );
        assert_eq!(r.rows.len(), 2);
    }

    #[test]
    fn ne_still_filters_equal_values() {
        let r = run_dsl(
            b"INFO,200,ok\nERROR,500,boom\nINFO,404,miss\n",
            Box::new(DelimitedDecoder::new(
                FileEncoding::Utf8,
                ',',
                Some(level_msg_schema()),
            )),
            "where level != \"INFO\"",
        );
        let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
        assert_eq!(lines, vec![2]);
    }

    // ── LIKE translation (N-23: the only implementation left) ───────────

    #[test]
    fn like_to_regex_translates_wildcards() {
        assert_eq!(like_to_regex("foo%bar"), "^foo.*bar$");
        assert_eq!(like_to_regex("a_b"), "^a.b$");
    }

    #[test]
    fn like_to_regex_escapes_regex_metachars() {
        assert_eq!(like_to_regex("a.b"), r"^a\.b$");
        assert_eq!(like_to_regex("(x)"), r"^\(x\)$");
    }

    #[test]
    fn like_to_regex_honours_backslash_escapes() {
        // `\%` matches a literal percent, not "anything".
        let re = Regex::new(&like_to_regex(r"\%")).unwrap();
        assert!(re.is_match("%"));
        assert!(!re.is_match("anything"));
    }

    // ── N-20: string literal escapes ────────────────────────────────────

    #[test]
    fn contains_matches_a_quoted_substring() {
        // Before N-20 the escape reached `contains` as `\"hi\"`, so there
        // was no way to search for a quoted phrase at all.
        let r = run_dsl(
            b"say \"hi\" there\nplain line\n",
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            "where raw.contains(\"\\\"hi\\\"\")",
        );
        assert_eq!(r.rows.len(), 1);
        assert_eq!(r.rows[0].line_number(), 1);
    }

    #[test]
    fn regex_escapes_are_untouched_by_literal_expansion() {
        // `\d` is regex syntax, not a string escape: it must survive.
        let r = run_dsl(
            b"code 404\nno digits here\n",
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            "where raw.regex(\"\\d{3}\")",
        );
        assert_eq!(r.rows.len(), 1);
        assert_eq!(r.rows[0].line_number(), 1);
    }

    // ── N-21: byteLength basis ──────────────────────────────────────────

    #[test]
    fn byte_length_excludes_the_line_terminator() {
        for content in [
            &b"hello\nworld\n"[..],
            b"hello\r\nworld\r\n",
            b"hello\nworld", // no final newline
        ] {
            let r = run_dsl(
                content,
                Box::new(RawDecoder::new(FileEncoding::Utf8)),
                "where byteLength == 5",
            );
            assert_eq!(
                r.rows.len(),
                2,
                "byteLength must not depend on the terminator: {content:?}"
            );
        }
    }

    #[test]
    fn raw_byte_length_keeps_the_physical_extent() {
        let r = run_dsl(
            b"hello\r\n",
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            "where lineNo == 1 | select byteLength, rawByteLength",
        );
        assert_eq!(r.rows[0].values[0], QueryValue::Integer(5));
        assert_eq!(r.rows[0].values[1], QueryValue::Integer(7));
    }

    // ── N-22: unknown field diagnostics ─────────────────────────────────

    #[test]
    fn unknown_field_in_where_errors() {
        let (_f, idx, reader) = setup(b"INFO,200,ok\n");
        let (token, _) = cancel_pair();
        let decoder = DelimitedDecoder::new(FileEncoding::Utf8, ',', Some(level_msg_schema()));
        let err = execute_dsl(
            "where levle == \"INFO\"",
            &idx,
            &reader,
            &decoder,
            &token,
            &mut |_| {},
        )
        .expect_err("a typo must be reported, not silently match nothing");
        assert!(
            err.to_string().contains("levle"),
            "diagnostic should name the field: {err}"
        );
    }

    #[test]
    fn unknown_field_in_where_errors_without_a_schema() {
        let (_f, idx, reader) = setup(b"x\n");
        let (token, _) = cancel_pair();
        assert!(
            execute_dsl(
                "where level == \"INFO\"",
                &idx,
                &reader,
                &RawDecoder::new(FileEncoding::Utf8),
                &token,
                &mut |_| {},
            )
            .is_err()
        );
    }

    #[test]
    fn dynamic_field_sets_are_not_rejected() {
        // Schema-less JSON Lines discovers its keys per row, so a named
        // field cannot be validated up front and must still work.
        let r = run_dsl(
            b"{\"level\":\"ERROR\"}\n{\"level\":\"INFO\"}\n",
            Box::new(JsonlDecoder::new(FileEncoding::Utf8, None)),
            "where level == \"ERROR\"",
        );
        assert_eq!(r.rows.len(), 1);
    }

    // ── R-2: sort / export stages ───────────────────────────────────────

    #[test]
    fn sort_orders_rows_by_a_projected_column() {
        let r = run_dsl(
            b"INFO,404,c\nERROR,500,a\nWARN,200,b\n",
            Box::new(DelimitedDecoder::new(
                FileEncoding::Utf8,
                ',',
                Some(level_msg_schema()),
            )),
            "where lineNo >= 1 | select lineNo, statusCode | sort statusCode asc",
        );
        let codes: Vec<&QueryValue> = r.rows.iter().map(|x| &x.values[1]).collect();
        assert_eq!(
            codes,
            vec![
                &QueryValue::Integer(200),
                &QueryValue::Integer(404),
                &QueryValue::Integer(500)
            ]
        );
    }

    #[test]
    fn sort_desc_reverses_the_order_and_streams_sorted_rows() {
        let (_f, idx, reader) = setup(b"a\nb\nc\n");
        let (token, _) = cancel_pair();
        let mut emitted: Vec<u64> = Vec::new();
        execute_dsl(
            "where lineNo >= 1 | sort lineNo desc",
            &idx,
            &reader,
            &RawDecoder::new(FileEncoding::Utf8),
            &token,
            &mut |row| emitted.push(row.line_number()),
        )
        .unwrap();
        // `on_row` must see the SORTED order, not the scan order.
        assert_eq!(emitted, vec![3, 2, 1]);
    }

    #[test]
    fn sort_without_a_select_orders_by_the_underlying_field() {
        // The default projection is `lineNo, raw` even under a schema
        // (spec §9.2), so the key is not a column of the row — the
        // documented `| sort <field>` must still order the result.
        let (_f, idx, reader) = setup(b"INFO,404,c\nERROR,500,a\nWARN,200,b\n");
        let (token, _) = cancel_pair();
        let decoder = DelimitedDecoder::new(FileEncoding::Utf8, ',', Some(level_msg_schema()));
        let mut emitted: Vec<u64> = Vec::new();
        let r = execute_dsl(
            "where lineNo >= 1 | sort statusCode asc",
            &idx,
            &reader,
            &decoder,
            &token,
            &mut |row| emitted.push(row.line_number()),
        )
        .expect("sorting by a field the default projection drops must still work");
        assert_eq!(emitted, vec![3, 1, 2]);
        let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
        assert_eq!(lines, vec![3, 1, 2]);
    }

    #[test]
    fn sort_on_an_unselected_field_errors() {
        let (_f, idx, reader) = setup(b"INFO,200,ok\n");
        let (token, _) = cancel_pair();
        let decoder = DelimitedDecoder::new(FileEncoding::Utf8, ',', Some(level_msg_schema()));
        let err = execute_dsl(
            "where lineNo >= 1 | select lineNo | sort statusCode",
            &idx,
            &reader,
            &decoder,
            &token,
            &mut |_| {},
        )
        .expect_err("sorting by a column that was not selected must be reported");
        assert!(err.to_string().contains("statusCode"), "{err}");
    }

    #[test]
    fn sort_on_an_unknown_field_errors() {
        let (_f, idx, reader) = setup(b"a\n");
        let (token, _) = cancel_pair();
        assert!(
            execute_dsl(
                "where lineNo >= 1 | sort nope",
                &idx,
                &reader,
                &RawDecoder::new(FileEncoding::Utf8),
                &token,
                &mut |_| {},
            )
            .is_err()
        );
    }

    #[test]
    fn export_stage_writes_the_result_rows() {
        let dir = tempfile::TempDir::new().unwrap();
        let out = dir.path().join("hits.csv");
        let (_f, idx, reader) = setup(b"ERROR one\nINFO two\nERROR three\n");
        let (token, _) = cancel_pair();
        let dsl = format!(
            "where raw.contains(\"ERROR\") | select lineNo, raw | export \"{}\"",
            out.display()
        );
        execute_dsl(
            &dsl,
            &idx,
            &reader,
            &RawDecoder::new(FileEncoding::Utf8),
            &token,
            &mut |_| {},
        )
        .unwrap();

        let text = std::fs::read_to_string(&out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "lineNo,raw");
        assert_eq!(lines[1], "1,ERROR one");
        assert_eq!(lines[2], "3,ERROR three");
    }

    // ── N-24: stage order is the written order ──────────────────────────

    /// `where A | limit N | where B` must filter the FIRST N rows matching
    /// A by B — not run `where A && B` and then take N.
    #[test]
    fn stages_evaluate_in_written_order() {
        let content = b"a1\na2\nb3\na4\nb5\na6\n";
        let r = run_dsl(
            content,
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            "where raw.contains(\"a\") | limit 2 | where raw.contains(\"4\")",
        );
        // `where a` → lines 1,2,4,6; `limit 2` → lines 1,2; `where 4` → none.
        assert!(
            r.rows.is_empty(),
            "the second where must see only the limited rows, got {:?}",
            r.rows.iter().map(|x| x.line_number()).collect::<Vec<_>>()
        );

        // The reordered spelling is a different query and still works.
        let r = run_dsl(
            content,
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            "where raw.contains(\"a\") | where raw.contains(\"4\") | limit 2",
        );
        let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
        assert_eq!(lines, vec![4]);
    }

    #[test]
    fn limit_before_where_caps_the_scan_not_the_matches() {
        let r = run_dsl(
            b"x\nERROR one\nx\nERROR two\n",
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            "limit 2 | where raw.contains(\"ERROR\")",
        );
        // First two lines only; just one of them is an ERROR.
        let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
        assert_eq!(lines, vec![2]);
    }

    #[test]
    fn two_limits_apply_in_sequence() {
        let r = run_dsl(
            b"a\nb\nc\nd\ne\n",
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            "where lineNo >= 1 | limit 3 | limit 2",
        );
        assert_eq!(r.rows.len(), 2);
    }

    #[test]
    fn where_after_select_cannot_name_a_dropped_column() {
        let (_f, idx, reader) = setup(b"INFO,200,ok\n");
        let (token, _) = cancel_pair();
        let decoder = DelimitedDecoder::new(FileEncoding::Utf8, ',', Some(level_msg_schema()));
        let err = execute_dsl(
            "select lineNo | where level == \"INFO\"",
            &idx,
            &reader,
            &decoder,
            &token,
            &mut |_| {},
        )
        .expect_err("a column dropped by `select` must not silently match nothing");
        assert!(err.to_string().contains("level"), "{err}");
    }

    #[test]
    fn where_before_select_still_sees_every_column() {
        let r = run_dsl(
            b"INFO,200,ok\nERROR,500,boom\n",
            Box::new(DelimitedDecoder::new(
                FileEncoding::Utf8,
                ',',
                Some(level_msg_schema()),
            )),
            "where level == \"ERROR\" | select lineNo",
        );
        assert_eq!(r.columns, vec!["lineNo"]);
        assert_eq!(r.rows.len(), 1);
    }

    #[test]
    fn a_second_sort_is_primary_and_the_first_breaks_ties() {
        let r = run_dsl(
            b"b,2,x\na,2,x\nc,1,x\n",
            Box::new(DelimitedDecoder::new(
                FileEncoding::Utf8,
                ',',
                Some(level_msg_schema()),
            )),
            "where lineNo >= 1 | sort level asc | sort statusCode asc",
        );
        // statusCode ascending → line 3 (1) first; the level sort orders the
        // two remaining rows a, b.
        let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
        assert_eq!(lines, vec![3, 2, 1]);
    }

    #[test]
    fn a_where_after_context_filters_the_expanded_rows() {
        let r = run_dsl(
            b"a\nERROR\nc\n",
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            "where raw.contains(\"ERROR\") | context before 1 after 1 | where lineNo >= 2",
        );
        let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
        assert_eq!(lines, vec![2, 3]);
    }

    // ── N-26: one read + decode per line ────────────────────────────────

    /// Counts `decode_row` calls. Every decode is paired with exactly one
    /// `read_raw`, so this measures the read count too.
    struct CountingDecoder {
        inner: RawDecoder,
        decodes: std::sync::atomic::AtomicUsize,
    }

    impl CountingDecoder {
        fn new() -> Self {
            Self {
                inner: RawDecoder::new(FileEncoding::Utf8),
                decodes: std::sync::atomic::AtomicUsize::new(0),
            }
        }
        fn count(&self) -> usize {
            self.decodes.load(std::sync::atomic::Ordering::Relaxed)
        }
    }

    impl RowDecoder for CountingDecoder {
        fn decode_row(&self, raw: &[u8]) -> Result<DecodedRow, LogViewError> {
            self.decodes
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.inner.decode_row(raw)
        }
        fn schema(&self) -> Option<&LogSchema> {
            self.inner.schema()
        }
        fn policy(&self) -> crate::types::DecoderPolicy {
            self.inner.policy()
        }
        fn known_field_names(&self) -> Option<Vec<String>> {
            self.inner.known_field_names()
        }
    }

    fn decode_count_for(content: &[u8], dsl: &str) -> (usize, usize) {
        let (_f, idx, reader) = setup(content);
        let (token, _) = cancel_pair();
        let decoder = CountingDecoder::new();
        let r = execute_dsl(dsl, &idx, &reader, &decoder, &token, &mut |_| {}).unwrap();
        (decoder.count(), r.rows.len())
    }

    #[test]
    fn each_line_is_decoded_once() {
        // 6 lines, 3 of them matching: the emit pass used to decode the
        // matches a SECOND time (N-26).
        let (decodes, rows) = decode_count_for(
            b"ERROR a\nx\nERROR b\nx\nERROR c\nx\n",
            "where raw.contains(\"ERROR\")",
        );
        assert_eq!(rows, 3);
        assert_eq!(decodes, 6, "one decode per scanned line, no re-read");
    }

    #[test]
    fn context_lines_come_from_the_scan_not_a_second_read() {
        let (decodes, rows) = decode_count_for(
            b"a\nb\nERROR\nd\ne\nf\n",
            "where raw.contains(\"ERROR\") | context before 2 after 2",
        );
        assert_eq!(rows, 5);
        assert_eq!(
            decodes, 6,
            "the context window was already decoded during the scan"
        );
    }

    #[test]
    fn a_saturated_limit_stops_the_scan_early() {
        let (decodes, rows) = decode_count_for(
            b"hit\nhit\nhit\nhit\nhit\nhit\n",
            "where raw.contains(\"hit\") | limit 2",
        );
        assert_eq!(rows, 2);
        // Line 3 is the one that finds the limit full and stops the scan.
        assert!(
            decodes <= 3,
            "scan must stop at the limit, decoded {decodes}"
        );
    }

    #[test]
    fn an_export_before_a_limit_still_receives_every_row() {
        // The scan cut-off is an optimization: `export | limit` must write
        // the whole file, not just the rows the limit happened to let past.
        let dir = tempfile::TempDir::new().unwrap();
        let out = dir.path().join("all.csv");
        let r = run_dsl(
            b"l1\nl2\nl3\nl4\nl5\nl6\n",
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            &format!("export \"{}\" | limit 2", out.display()),
        );
        assert_eq!(r.rows.len(), 2, "the limit still caps the visible rows");
        let written = std::fs::read_to_string(&out).unwrap();
        let lines: Vec<&str> = written.lines().skip(1).collect();
        assert_eq!(lines.len(), 6, "export was truncated: {written}");
    }

    #[test]
    fn an_export_writes_the_projection_in_effect_at_its_own_position() {
        // `export | select lineNo` exports the DEFAULT projection; the row
        // values must line up with the header the export writes, not with
        // the query's final one.
        let dir = tempfile::TempDir::new().unwrap();
        let out = dir.path().join("out.csv");
        let r = run_dsl(
            b"aaa\nbbb\n",
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            &format!("export \"{}\" | select lineNo", out.display()),
        );
        assert_eq!(r.columns, vec!["lineNo"]);
        let written = std::fs::read_to_string(&out).unwrap();
        assert_eq!(
            written.lines().collect::<Vec<_>>(),
            vec!["lineNo,raw", "1,aaa", "2,bbb"],
            "exported cells must match the exported header"
        );
    }

    // ── N-25: bare datetime literals follow the log's offset ────────────

    fn ts_schema() -> LogSchema {
        LogSchema {
            name: "ts".into(),
            format: "csv".into(),
            encoding: None,
            delimiter: Some(','),
            columns: vec![
                SchemaField {
                    name: "timestamp".into(),
                    field_type: FieldType::DateTime,
                },
                SchemaField {
                    name: "message".into(),
                    field_type: FieldType::String,
                },
            ],
            metadata: BTreeMap::new(),
        }
    }

    /// `+09:00` log, `between "2026-04-01" and "2026-04-02"`: the window is
    /// midnight-to-midnight IN THE LOG'S timezone. Under the old UTC-fixed
    /// reading it was shifted nine hours, so the 2026-04-01T00:30+09:00 line
    /// fell outside and the 2026-04-02T08:00+09:00 line fell inside.
    #[test]
    fn a_bare_datetime_literal_follows_the_log_offset() {
        let r = run_dsl(
            "2026-03-31T23:30:00+09:00,before\n\
             2026-04-01T00:30:00+09:00,inside-start\n\
             2026-04-01T23:00:00+09:00,inside-end\n\
             2026-04-02T08:00:00+09:00,after\n"
                .as_bytes(),
            Box::new(DelimitedDecoder::new(
                FileEncoding::Utf8,
                ',',
                Some(ts_schema()),
            )),
            "where timestamp between \"2026-04-01\" and \"2026-04-02\"",
        );
        let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
        assert_eq!(lines, vec![2, 3]);
    }

    #[test]
    fn an_offset_bearing_literal_stays_absolute() {
        let r = run_dsl(
            "2026-04-01T00:30:00+09:00,jst-morning\n\
             2026-04-01T00:30:00+00:00,utc-morning\n"
                .as_bytes(),
            Box::new(DelimitedDecoder::new(
                FileEncoding::Utf8,
                ',',
                Some(ts_schema()),
            )),
            // 2026-03-31T16:00Z — after the JST line (15:30Z), before the UTC one.
            "where timestamp >= \"2026-03-31T16:00:00Z\"",
        );
        let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
        assert_eq!(lines, vec![2]);
    }

    #[test]
    fn a_naive_log_timestamp_still_compares_against_a_bare_literal() {
        let r = run_dsl(
            "2026-04-01 00:30:00,inside\n2026-04-02 00:30:00,after\n".as_bytes(),
            Box::new(DelimitedDecoder::new(
                FileEncoding::Utf8,
                ',',
                Some(ts_schema()),
            )),
            "where timestamp between \"2026-04-01\" and \"2026-04-02\"",
        );
        let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
        assert_eq!(lines, vec![1]);
    }

    #[test]
    fn empty_dsl_returns_error() {
        let (_f, idx, reader) = setup(b"x\n");
        let (token, _) = cancel_pair();
        let res = execute_dsl(
            "",
            &idx,
            &reader,
            &RawDecoder::new(FileEncoding::Utf8),
            &token,
            &mut |_| {},
        );
        assert!(res.is_err());
    }
}
