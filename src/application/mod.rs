pub mod command_bus;
pub mod dsl_command;
pub mod dsl_completion;
pub mod filter_commands;
pub mod jump_command;
pub mod reopen_with_encoding_command;

pub use command_bus::{
    ApplyFilterCommand, ApplyInMemoryFilterEffect, ClearFilterCommand, CommandBus, CommandBusError,
    CommandDispatchResult, CommandEffect, CommandPayload, CommandRequest, CompleteDslCommand,
    DSL_COMPLETE_COMMAND_ID, DSL_EXECUTE_COMMAND_ID, FILE_REOPEN_ENCODING_COMMAND_ID,
    FILTER_APPLY_COMMAND_ID, FILTER_CLEAR_COMMAND_ID, FILTER_UNDO_COMMAND_ID,
    HIGHLIGHT_UPDATE_COMMAND_ID, LOG_JUMP_COMMAND_ID, RebuildSearchContextCommand,
    SEARCH_CONTEXT_REBUILD_COMMAND_ID, SEARCH_EXECUTE_COMMAND_ID, SEARCH_NEXT_COMMAND_ID,
    SEARCH_PREV_COMMAND_ID, SearchQueryCommand, StartDslEffect, StartSearchEffect,
    UndoFilterCommand, UpdateHighlightCommand,
};

pub use dsl_completion::{CompletionKind, DslCompletion, propose_dsl_completions};

pub use dsl_command::{
    DslExecutionAuditLog, DslExecutionOptions, DslPipelineRunner, DslQueryApplicationService,
    DslQueryService, ExecuteDslCommand, ExecuteDslResult, QueryErrorKind, ResultViewModel,
    query_diagnostics_to_ui_error,
};
pub use jump_command::{JumpCommand, JumpTarget, JumpValidationError, validate_jump_command};
pub use reopen_with_encoding_command::ReopenWithEncodingCommand;

pub use filter_commands::{
    ApplyFilterCommand as ApplyFilterUseCase, ClearFilterCommand as ClearFilterUseCase,
    UndoFilterCommand as UndoFilterUseCase,
};
