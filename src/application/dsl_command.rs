use crate::domain::query::{QueryDiagnostic, QueryUiError};
use crate::{
    error::LogViewError,
    infra::{
        decoder::RowDecoder,
        physical_plan::{DslPlanExecutor, ExecutionContext},
        reader::FileReader,
        search_engine::CancelToken,
    },
    types::{LineIndex, QueryResult, QueryRow},
};

pub fn query_diagnostics_to_ui_error(diagnostics: &[QueryDiagnostic]) -> QueryUiError {
    let message = diagnostics
        .iter()
        .map(|d| format!("{}: {}", d.code, d.message))
        .collect::<Vec<_>>()
        .join("; ");
    QueryUiError::evaluation(message)
}

#[derive(Clone, Debug)]
pub struct ExecuteDslCommand {
    pub tab_id: usize,
    pub query: String,
    pub options: DslExecutionOptions,
}

#[derive(Clone, Debug, Default)]
pub struct DslExecutionOptions {
    pub stream_rows: bool,
}

#[derive(Clone, Debug)]
pub enum QueryErrorKind {
    Validation,
    Cancelled,
    Io,
    Decode,
    Unknown,
}

#[derive(Clone, Debug)]
pub struct ResultViewModel {
    pub row_count: usize,
    pub elapsed_ms: u128,
    pub progress: Option<f32>,
    pub warning: Option<String>,
    pub partial_success: bool,
    pub cancel_reason: Option<String>,
    pub error_kind: Option<QueryErrorKind>,
}

#[derive(Clone, Debug)]
pub struct DslExecutionAuditLog {
    pub dsl: String,
    pub elapsed_ms: u128,
    pub row_count: usize,
    pub cancelled: bool,
}

pub struct ExecuteDslResult {
    pub query_result: QueryResult,
    pub view_model: ResultViewModel,
    pub audit_log: DslExecutionAuditLog,
}

pub trait DslQueryService: Send + Sync {
    #[expect(clippy::too_many_arguments, reason = "legacy")]
    fn execute(
        &self,
        command: &ExecuteDslCommand,
        index: &LineIndex,
        reader: &FileReader,
        decoder: &dyn RowDecoder,
        cancel: &CancelToken,
        on_row: &mut dyn FnMut(&QueryRow),
    ) -> Result<ExecuteDslResult, LogViewError>;
}

#[derive(Default)]
pub struct DslQueryApplicationService;

impl DslQueryService for DslQueryApplicationService {
    fn execute(
        &self,
        command: &ExecuteDslCommand,
        index: &LineIndex,
        reader: &FileReader,
        decoder: &dyn RowDecoder,
        cancel: &CancelToken,
        on_row: &mut dyn FnMut(&QueryRow),
    ) -> Result<ExecuteDslResult, LogViewError> {
        let started = std::time::Instant::now();
        let pipeline = crate::domain::query::parse(&command.query)?;
        let executor = DslPlanExecutor;
        let result = executor.execute_pipeline(
            &pipeline,
            index,
            reader,
            decoder,
            cancel,
            &ExecutionContext {
                tab_id: Some(command.tab_id),
            },
            |_event| {},
            on_row,
        )?;
        let elapsed = started.elapsed().as_millis();
        let vm = ResultViewModel {
            row_count: result.rows.len(),
            elapsed_ms: elapsed,
            progress: Some(1.0),
            warning: None,
            partial_success: result.cancelled,
            cancel_reason: result
                .cancelled
                .then(|| "Query execution cancelled by user".to_string()),
            error_kind: if result.cancelled {
                Some(QueryErrorKind::Cancelled)
            } else {
                None
            },
        };
        let audit_log = DslExecutionAuditLog {
            dsl: command.query.clone(),
            elapsed_ms: elapsed,
            row_count: result.rows.len(),
            cancelled: result.cancelled,
        };
        Ok(ExecuteDslResult {
            query_result: result,
            view_model: vm,
            audit_log,
        })
    }
}
