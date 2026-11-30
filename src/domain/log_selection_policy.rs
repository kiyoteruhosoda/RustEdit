use crate::domain::filter_pipeline::FilterStage;
use crate::types::MatchOptions;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogSelectionMode {
    Contains,
    Regex,
    LineRange,
    Dsl,
}

pub trait LogSelectionPolicy: Send + Sync {
    fn mode(&self) -> LogSelectionMode;
    fn allows_incremental_filtering(&self) -> bool;
    fn build_stage(&self, input: &LogSelectionInput) -> FilterStage;
}

#[derive(Clone, Debug, Default)]
pub struct LogSelectionInput {
    pub query_text: String,
    pub dsl_text: String,
    pub case_sensitive: bool,
    pub line_range_start: String,
    pub line_range_end: String,
    /// Whole-word / exclude modifiers from the search panel (R-8).
    pub options: MatchOptions,
}

pub struct ContainsSelectionPolicy;
pub struct RegexSelectionPolicy;
pub struct LineRangeSelectionPolicy;
pub struct DslSelectionPolicy;

impl LogSelectionPolicy for ContainsSelectionPolicy {
    fn mode(&self) -> LogSelectionMode {
        LogSelectionMode::Contains
    }
    fn allows_incremental_filtering(&self) -> bool {
        true
    }
    fn build_stage(&self, input: &LogSelectionInput) -> FilterStage {
        FilterStage::Contains {
            pattern: input.query_text.clone(),
            case_sensitive: input.case_sensitive,
            options: input.options,
        }
    }
}

impl LogSelectionPolicy for RegexSelectionPolicy {
    fn mode(&self) -> LogSelectionMode {
        LogSelectionMode::Regex
    }
    fn allows_incremental_filtering(&self) -> bool {
        true
    }
    fn build_stage(&self, input: &LogSelectionInput) -> FilterStage {
        FilterStage::Regex {
            pattern: input.query_text.clone(),
            case_sensitive: input.case_sensitive,
            options: input.options,
        }
    }
}

impl LogSelectionPolicy for LineRangeSelectionPolicy {
    fn mode(&self) -> LogSelectionMode {
        LogSelectionMode::LineRange
    }
    fn allows_incremental_filtering(&self) -> bool {
        false
    }
    fn build_stage(&self, input: &LogSelectionInput) -> FilterStage {
        let start = input.line_range_start.parse::<u64>().ok().unwrap_or(0);
        let end = input.line_range_end.parse::<u64>().ok().unwrap_or(start);
        FilterStage::LineRange {
            start: start.min(end),
            end: start.max(end),
        }
    }
}

impl LogSelectionPolicy for DslSelectionPolicy {
    fn mode(&self) -> LogSelectionMode {
        LogSelectionMode::Dsl
    }
    fn allows_incremental_filtering(&self) -> bool {
        false
    }
    fn build_stage(&self, input: &LogSelectionInput) -> FilterStage {
        FilterStage::Dsl {
            pipeline: input.dsl_text.clone(),
        }
    }
}

pub fn policy_for(mode: LogSelectionMode) -> Box<dyn LogSelectionPolicy> {
    match mode {
        LogSelectionMode::Contains => Box::new(ContainsSelectionPolicy),
        LogSelectionMode::Regex => Box::new(RegexSelectionPolicy),
        LogSelectionMode::LineRange => Box::new(LineRangeSelectionPolicy),
        LogSelectionMode::Dsl => Box::new(DslSelectionPolicy),
    }
}
