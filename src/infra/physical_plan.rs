use crate::{
    application::DslPipelineRunner,
    error::LogViewError,
    infra::{decoder::RowDecoder, reader::FileReader, search_engine::CancelToken},
    types::{LineIndex, QueryResult, QueryRow},
};

#[derive(Debug, Clone)]
pub struct ExecutionContext {
    pub tab_id: Option<usize>,
}

#[derive(Debug, Clone)]
pub enum ExecutionEvent {
    Progress { scanned: u64 },
    RowEmitted { line_number: u64 },
    Cancelled,
    Error { message: String },
}

pub trait PlanNode: Send + Sync {
    fn name(&self) -> &'static str;
}

pub struct FilterNode;
pub struct ContextNode;
pub struct SelectNode;
pub struct LimitNode;
pub struct HighlightNode;
pub struct SortNode;
pub struct ExportNode;

macro_rules! impl_node_name {
    ($t:ty, $n:literal) => {
        impl PlanNode for $t {
            fn name(&self) -> &'static str {
                $n
            }
        }
    };
}

impl_node_name!(FilterNode, "filter");
impl_node_name!(ContextNode, "context");
impl_node_name!(SelectNode, "select");
impl_node_name!(LimitNode, "limit");
impl_node_name!(HighlightNode, "highlight");
impl_node_name!(SortNode, "sort");
impl_node_name!(ExportNode, "export");

/// Runs pipelines against one open file: its index, its reader and the decoder chosen for it.
pub struct FileDslRunner<'a> {
    index: &'a LineIndex,
    reader: &'a FileReader,
    decoder: &'a dyn RowDecoder,
}

impl<'a> FileDslRunner<'a> {
    pub fn new(index: &'a LineIndex, reader: &'a FileReader, decoder: &'a dyn RowDecoder) -> Self {
        Self {
            index,
            reader,
            decoder,
        }
    }
}

impl DslPipelineRunner for FileDslRunner<'_> {
    fn run(
        &self,
        pipeline: &crate::domain::query::Pipeline,
        tab_id: usize,
        cancel: &CancelToken,
        on_row: &mut dyn FnMut(&QueryRow),
    ) -> Result<QueryResult, LogViewError> {
        DslPlanExecutor.execute_pipeline(
            pipeline,
            self.index,
            self.reader,
            self.decoder,
            cancel,
            &ExecutionContext {
                tab_id: Some(tab_id),
            },
            |_event| {},
            on_row,
        )
    }
}

#[derive(Default)]
pub struct DslPlanExecutor;

impl DslPlanExecutor {
    #[expect(clippy::too_many_arguments, reason = "legacy")]
    pub fn execute_pipeline(
        &self,
        pipeline: &crate::domain::query::Pipeline,
        index: &LineIndex,
        reader: &FileReader,
        decoder: &dyn RowDecoder,
        cancel: &CancelToken,
        exec_ctx: &ExecutionContext,
        mut on_event: impl FnMut(ExecutionEvent),
        on_row: &mut dyn FnMut(&QueryRow),
    ) -> Result<QueryResult, LogViewError> {
        let _ = exec_ctx.tab_id;
        let result = crate::infra::dsl_engine::execute_pipeline_compiled(
            pipeline, index, reader, decoder, cancel, on_row,
        );
        match &result {
            Ok(r) => {
                on_event(ExecutionEvent::Progress { scanned: r.scanned });
                if r.cancelled {
                    on_event(ExecutionEvent::Cancelled);
                }
            }
            Err(e) => on_event(ExecutionEvent::Error {
                message: e.to_string(),
            }),
        }
        result
    }
}
