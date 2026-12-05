use crate::domain::filter_pipeline::AppliedFilter;
use crate::domain::schema::LogSchema;
use crate::error::LogViewError;
use crate::infra::{decoder::RowDecoder, reader::FileReader, search_engine::CancelToken};
use crate::types::{FileEncoding, LineIndex, QueryRow, SearchPattern, SearchQuery};

use super::dsl_completion::{DslCompletion, propose_dsl_completions};

use super::{
    DslQueryApplicationService, DslQueryService, ExecuteDslCommand, ExecuteDslResult, JumpCommand,
    QueryErrorKind, ReopenWithEncodingCommand, ResultViewModel, validate_jump_command,
};

pub const DSL_EXECUTE_COMMAND_ID: &str = "dsl.execute";
pub const LOG_JUMP_COMMAND_ID: &str = "log.jump";
pub const FILE_REOPEN_ENCODING_COMMAND_ID: &str = "file.reopen_encoding";
pub const SEARCH_EXECUTE_COMMAND_ID: &str = "search.execute";
pub const FILTER_APPLY_COMMAND_ID: &str = "filter.apply";
pub const FILTER_CLEAR_COMMAND_ID: &str = "filter.clear";
pub const FILTER_UNDO_COMMAND_ID: &str = "filter.undo";
pub const SEARCH_NEXT_COMMAND_ID: &str = "search.next";
pub const SEARCH_PREV_COMMAND_ID: &str = "search.prev";
pub const HIGHLIGHT_UPDATE_COMMAND_ID: &str = "highlight.update";
pub const SEARCH_CONTEXT_REBUILD_COMMAND_ID: &str = "search.context.rebuild";
pub const DSL_COMPLETE_COMMAND_ID: &str = "dsl.complete";

/// All UI-originating requests routed through the command bus.
///
/// New variants must extend this enum so the dispatcher's exhaustive
/// match catches missing branches at compile time.
#[derive(Clone, Debug)]
pub enum CommandRequest {
    ExecuteDsl(ExecuteDslCommand),
    ExecuteSearch(SearchQueryCommand),
    ApplyFilter(ApplyFilterCommand),
    ClearFilter(ClearFilterCommand),
    UndoFilter(UndoFilterCommand),
    UpdateHighlight(UpdateHighlightCommand),
    Jump(JumpCommand),
    ReopenWithEncoding(ReopenWithEncodingCommand),
    RebuildSearchContext(RebuildSearchContextCommand),
    CompleteDsl(CompleteDslCommand),
}

/// Synchronous read-only request: given the current DSL text and the
/// caret position, return contextual completion candidates. Carries the
/// active schema so column-name completions are accurate.
#[derive(Clone, Debug)]
pub struct CompleteDslCommand {
    pub query: String,
    pub cursor: usize,
    pub schema: Option<LogSchema>,
}

/// Fresh search request: validated `query` plus the initial `AppliedFilter`
/// to commit as the pipeline baseline once results arrive, and a
/// human-readable description used for logs / context labels.
#[derive(Clone, Debug)]
pub struct SearchQueryCommand {
    pub query: SearchQuery,
    pub initial_filter: AppliedFilter,
    pub description: String,
}

/// In-memory filter-within-results request. The pipeline is extended by
/// `applied`; `pattern` + `case_sensitive` provide the simple-form data
/// used by the legacy validator.
#[derive(Clone, Debug)]
pub struct ApplyFilterCommand {
    pub applied: AppliedFilter,
    pub pattern: SearchPattern,
    pub case_sensitive: bool,
    pub description: String,
}

#[derive(Clone, Debug, Default)]
pub struct ClearFilterCommand;

#[derive(Clone, Debug, Default)]
pub struct UndoFilterCommand;

#[derive(Clone, Debug, Default)]
pub struct RebuildSearchContextCommand;

#[derive(Clone, Debug)]
pub struct UpdateHighlightCommand {
    pub active_filter_idx: Option<usize>,
}

/// Side-effects emitted by [`CommandBus::dispatch`] for [`AppState`] to
/// apply. The bus stays pure: validation + classification only. Any
/// state mutation, thread spawn, or background scheduling lives on the
/// receiving side.
#[derive(Clone, Debug)]
pub enum CommandEffect {
    None,
    JumpToLine(u64),
    ReopenWithEncoding(FileEncoding),
    StartSearch(Box<StartSearchEffect>),
    StartDsl(Box<StartDslEffect>),
    ApplyInMemoryFilter(Box<ApplyInMemoryFilterEffect>),
    ClearFilterPipeline,
    UndoFilterPipeline,
    RebuildSearchContext,
    UpdateActiveHighlight { active_filter_idx: Option<usize> },
}

#[derive(Clone, Debug)]
pub struct StartSearchEffect {
    pub query: SearchQuery,
    pub initial_filter: AppliedFilter,
    pub description: String,
}

#[derive(Clone, Debug)]
pub struct StartDslEffect {
    pub dsl: String,
}

#[derive(Clone, Debug)]
pub struct ApplyInMemoryFilterEffect {
    pub applied: AppliedFilter,
    pub pattern: SearchPattern,
    pub case_sensitive: bool,
    pub description: String,
}

#[derive(Clone, Debug)]
pub enum CommandBusError {
    Validation(String),
    Cancelled(String),
    Decode(String),
    Io(String),
}

/// The message alone: these end up in front of the user, who has no use for
/// the variant name.
impl std::fmt::Display for CommandBusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Validation(m) | Self::Cancelled(m) | Self::Decode(m) | Self::Io(m) => {
                f.write_str(m)
            }
        }
    }
}

/// Optional read-only payload returned by query-style commands. The
/// existing `effect` slot describes side-effects to apply against
/// `AppState`; this slot carries data the caller wants to read directly
/// (e.g. completion suggestions). Adding a new variant forces an update
/// here, in `CommandBus::dispatch`, and at the consumer site — three
/// exhaustive match points keep the contract honest.
#[derive(Clone, Debug)]
pub enum CommandPayload {
    None,
    DslCompletions(Vec<DslCompletion>),
}

#[derive(Clone, Debug)]
pub struct CommandDispatchResult {
    pub command_id: &'static str,
    pub view_model: ResultViewModel,
    pub effect: CommandEffect,
    pub payload: CommandPayload,
}

pub struct CommandBus;

impl CommandBus {
    #[expect(clippy::too_many_lines, reason = "legacy")]
    pub fn dispatch(request: CommandRequest) -> Result<CommandDispatchResult, CommandBusError> {
        match request {
            CommandRequest::ExecuteDsl(command) => {
                let invalid = command.query.trim().is_empty();
                let effect = if invalid {
                    CommandEffect::None
                } else {
                    CommandEffect::StartDsl(Box::new(StartDslEffect {
                        dsl: command.query.clone(),
                    }))
                };
                Ok(CommandDispatchResult {
                    command_id: DSL_EXECUTE_COMMAND_ID,
                    view_model: ResultViewModel {
                        row_count: 0,
                        elapsed_ms: 0,
                        progress: None,
                        warning: None,
                        partial_success: false,
                        cancel_reason: None,
                        error_kind: invalid.then_some(QueryErrorKind::Validation),
                    },
                    effect,
                    payload: CommandPayload::None,
                })
            }
            CommandRequest::ExecuteSearch(command) => {
                let invalid = matches!(
                    command.query.pattern,
                    SearchPattern::Regex(ref s) if s.trim().is_empty()
                );
                let effect = if invalid {
                    CommandEffect::None
                } else {
                    CommandEffect::StartSearch(Box::new(StartSearchEffect {
                        query: command.query.clone(),
                        initial_filter: command.initial_filter.clone(),
                        description: command.description.clone(),
                    }))
                };
                Ok(CommandDispatchResult {
                    command_id: SEARCH_EXECUTE_COMMAND_ID,
                    view_model: ResultViewModel {
                        row_count: 0,
                        elapsed_ms: 0,
                        progress: None,
                        warning: None,
                        partial_success: false,
                        cancel_reason: None,
                        error_kind: invalid.then_some(QueryErrorKind::Validation),
                    },
                    effect,
                    payload: CommandPayload::None,
                })
            }
            CommandRequest::ApplyFilter(command) => Ok(CommandDispatchResult {
                command_id: FILTER_APPLY_COMMAND_ID,
                view_model: ResultViewModel {
                    row_count: 0,
                    elapsed_ms: 0,
                    progress: None,
                    warning: None,
                    partial_success: false,
                    cancel_reason: None,
                    error_kind: None,
                },
                effect: CommandEffect::ApplyInMemoryFilter(Box::new(ApplyInMemoryFilterEffect {
                    applied: command.applied,
                    pattern: command.pattern,
                    case_sensitive: command.case_sensitive,
                    description: command.description,
                })),
                payload: CommandPayload::None,
            }),
            CommandRequest::ClearFilter(_) => Ok(CommandDispatchResult {
                command_id: FILTER_CLEAR_COMMAND_ID,
                view_model: ResultViewModel {
                    row_count: 0,
                    elapsed_ms: 0,
                    progress: None,
                    warning: None,
                    partial_success: false,
                    cancel_reason: None,
                    error_kind: None,
                },
                effect: CommandEffect::ClearFilterPipeline,
                payload: CommandPayload::None,
            }),
            CommandRequest::UndoFilter(_) => Ok(CommandDispatchResult {
                command_id: FILTER_UNDO_COMMAND_ID,
                view_model: ResultViewModel {
                    row_count: 0,
                    elapsed_ms: 0,
                    progress: None,
                    warning: None,
                    partial_success: false,
                    cancel_reason: None,
                    error_kind: None,
                },
                effect: CommandEffect::UndoFilterPipeline,
                payload: CommandPayload::None,
            }),
            CommandRequest::RebuildSearchContext(_) => Ok(CommandDispatchResult {
                command_id: SEARCH_CONTEXT_REBUILD_COMMAND_ID,
                view_model: ResultViewModel {
                    row_count: 0,
                    elapsed_ms: 0,
                    progress: None,
                    warning: None,
                    partial_success: false,
                    cancel_reason: None,
                    error_kind: None,
                },
                effect: CommandEffect::RebuildSearchContext,
                payload: CommandPayload::None,
            }),
            CommandRequest::UpdateHighlight(command) => Ok(CommandDispatchResult {
                command_id: HIGHLIGHT_UPDATE_COMMAND_ID,
                view_model: ResultViewModel {
                    row_count: command.active_filter_idx.unwrap_or_default(),
                    elapsed_ms: 0,
                    progress: None,
                    warning: None,
                    partial_success: false,
                    cancel_reason: None,
                    error_kind: None,
                },
                effect: CommandEffect::UpdateActiveHighlight {
                    active_filter_idx: command.active_filter_idx,
                },
                payload: CommandPayload::None,
            }),
            CommandRequest::Jump(command) => {
                let target = validate_jump_command(&command)
                    .map_err(|e| CommandBusError::Validation(e.message()))?;
                Ok(CommandDispatchResult {
                    command_id: LOG_JUMP_COMMAND_ID,
                    view_model: ResultViewModel {
                        row_count: 1,
                        elapsed_ms: 0,
                        progress: Some(1.0),
                        warning: None,
                        partial_success: false,
                        cancel_reason: None,
                        error_kind: None,
                    },
                    effect: CommandEffect::JumpToLine(target.line_no),
                    payload: CommandPayload::None,
                })
            }
            CommandRequest::ReopenWithEncoding(command) => Ok(CommandDispatchResult {
                command_id: FILE_REOPEN_ENCODING_COMMAND_ID,
                view_model: ResultViewModel {
                    row_count: 1,
                    elapsed_ms: 0,
                    progress: Some(1.0),
                    warning: None,
                    partial_success: false,
                    cancel_reason: None,
                    error_kind: None,
                },
                effect: CommandEffect::ReopenWithEncoding(command.selected_encoding),
                payload: CommandPayload::None,
            }),
            CommandRequest::CompleteDsl(command) => {
                let suggestions = propose_dsl_completions(
                    &command.query,
                    command.cursor,
                    command.schema.as_ref(),
                );
                Ok(CommandDispatchResult {
                    command_id: DSL_COMPLETE_COMMAND_ID,
                    view_model: ResultViewModel {
                        row_count: suggestions.len(),
                        elapsed_ms: 0,
                        progress: None,
                        warning: None,
                        partial_success: false,
                        cancel_reason: None,
                        error_kind: None,
                    },
                    effect: CommandEffect::None,
                    payload: CommandPayload::DslCompletions(suggestions),
                })
            }
        }
    }

    #[expect(clippy::too_many_arguments, reason = "legacy")]
    pub fn execute_dsl_stream(
        command: &ExecuteDslCommand,
        index: &LineIndex,
        reader: &FileReader,
        decoder: &dyn RowDecoder,
        cancel: &CancelToken,
        on_row: &mut dyn FnMut(&QueryRow),
    ) -> Result<ExecuteDslResult, CommandBusError> {
        let service = DslQueryApplicationService;
        service
            .execute(command, index, reader, decoder, cancel, on_row)
            .map_err(|e| Self::map_log_error(&e))
    }

    pub fn map_log_error(error: &LogViewError) -> CommandBusError {
        let msg = error.to_string();
        let lower = msg.to_lowercase();
        if lower.contains("cancel") {
            CommandBusError::Cancelled(msg)
        } else if lower.contains("decode") || lower.contains("utf") {
            CommandBusError::Decode(msg)
        } else if lower.contains("io") || lower.contains("read") || lower.contains("open") {
            CommandBusError::Io(msg)
        } else {
            CommandBusError::Validation(msg)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::filter_pipeline::{AppliedFilter, FilterStage};

    fn sample_filter() -> AppliedFilter {
        AppliedFilter {
            stage: FilterStage::Contains {
                pattern: "x".into(),
                case_sensitive: false,
                options: Default::default(),
            },
            label: "x".into(),
        }
    }

    #[test]
    fn execute_search_emits_start_search_effect() {
        let request = CommandRequest::ExecuteSearch(SearchQueryCommand {
            query: SearchQuery {
                pattern: SearchPattern::Contains("x".into()),
                line_range: None,
                offset_range: None,
                case_sensitive: false,
                options: Default::default(),
            },
            initial_filter: sample_filter(),
            description: "contains: x".into(),
        });
        let result = CommandBus::dispatch(request).unwrap();
        assert_eq!(result.command_id, SEARCH_EXECUTE_COMMAND_ID);
        assert!(matches!(result.effect, CommandEffect::StartSearch(_)));
    }

    #[test]
    fn execute_search_with_empty_regex_yields_validation_error_kind_and_no_effect() {
        let request = CommandRequest::ExecuteSearch(SearchQueryCommand {
            query: SearchQuery {
                pattern: SearchPattern::Regex("   ".into()),
                line_range: None,
                offset_range: None,
                case_sensitive: false,
                options: Default::default(),
            },
            initial_filter: sample_filter(),
            description: "regex: blank".into(),
        });
        let result = CommandBus::dispatch(request).unwrap();
        assert!(result.view_model.error_kind.is_some());
        assert!(matches!(result.effect, CommandEffect::None));
    }

    #[test]
    fn apply_filter_emits_in_memory_filter_effect() {
        let request = CommandRequest::ApplyFilter(ApplyFilterCommand {
            applied: sample_filter(),
            pattern: SearchPattern::Contains("x".into()),
            case_sensitive: false,
            description: "contains: x".into(),
        });
        let result = CommandBus::dispatch(request).unwrap();
        assert!(matches!(
            result.effect,
            CommandEffect::ApplyInMemoryFilter(_)
        ));
    }

    #[test]
    fn lifecycle_commands_emit_dedicated_effects() {
        assert!(matches!(
            CommandBus::dispatch(CommandRequest::ClearFilter(ClearFilterCommand))
                .unwrap()
                .effect,
            CommandEffect::ClearFilterPipeline
        ));
        assert!(matches!(
            CommandBus::dispatch(CommandRequest::UndoFilter(UndoFilterCommand))
                .unwrap()
                .effect,
            CommandEffect::UndoFilterPipeline
        ));
        assert!(matches!(
            CommandBus::dispatch(CommandRequest::RebuildSearchContext(
                RebuildSearchContextCommand
            ))
            .unwrap()
            .effect,
            CommandEffect::RebuildSearchContext
        ));
    }
}
