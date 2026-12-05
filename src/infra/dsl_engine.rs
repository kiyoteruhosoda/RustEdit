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

mod condition;
mod rows;

use condition::*;
use rows::*;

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

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests;
