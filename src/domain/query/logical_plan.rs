use crate::domain::query::ast::{Condition, Pipeline, SortDirection, Stage};

/// Execution order rules (N-24):
/// 1) Apply FilterPipeline(Contains/Regex/LineRange) first
/// 2) Evaluate the DSL pipeline stages **in the order written**
///
/// Stages are never reordered or merged. `where A | limit 10 | where B`
/// means "filter by A -> first 10 lines -> filter those 10 lines by B", and
/// is executed as something different from `where A && B | limit 10`.
pub const QUERY_EXECUTION_ORDER: [&str; 2] = ["filter_pipeline", "dsl_stages_in_written_order"];

#[derive(Debug, Clone, PartialEq)]
pub struct SortSpec {
    pub field: String,
    pub direction: SortDirection,
}

/// One stage of the pipeline, normalized for execution. Mirrors
/// [`Stage`] one-for-one — the point of the logical plan is to keep the
/// user's order, not to fold stages together.
#[derive(Debug, Clone, PartialEq)]
pub enum LogicalStage {
    Where(Condition),
    Context { before: u64, after: u64 },
    Select(Vec<String>),
    Limit(u64),
    Sort(SortSpec),
    Export(String),
}

impl LogicalStage {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Where(_) => "where",
            Self::Context { .. } => "context",
            Self::Select(_) => "select",
            Self::Limit(_) => "limit",
            Self::Sort(_) => "sort",
            Self::Export(_) => "export",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LogicalPlan {
    /// Stages in the order the user wrote them.
    pub stages: Vec<LogicalStage>,
}

impl LogicalPlan {
    pub fn from_pipeline(pipeline: &Pipeline) -> Self {
        let stages = pipeline
            .stages
            .iter()
            .map(|stage| match stage {
                Stage::Where(c) => LogicalStage::Where(c.clone()),
                Stage::Context { before, after } => LogicalStage::Context {
                    before: *before,
                    after: *after,
                },
                Stage::Select(cols) => LogicalStage::Select(cols.clone()),
                Stage::Limit(n) => LogicalStage::Limit(*n),
                Stage::Sort { field, direction } => LogicalStage::Sort(SortSpec {
                    field: field.clone(),
                    direction: *direction,
                }),
                Stage::Export { path } => LogicalStage::Export(path.clone()),
            })
            .collect();
        Self { stages }
    }

    /// The projection in effect once every stage has run: the LAST `select`,
    /// or `None` when the query never projects explicitly.
    pub fn final_projection(&self) -> Option<&[String]> {
        self.stages
            .iter()
            .rev()
            .find_map(|s| match s {
                LogicalStage::Select(cols) => Some(cols),
                _ => None,
            })
            .map(|c| c.as_slice())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::query::parse;

    #[test]
    fn stage_order_is_preserved_verbatim() {
        let pipeline = parse("where lineNo > 1 | limit 10 | where lineNo < 100").unwrap();
        let plan = LogicalPlan::from_pipeline(&pipeline);
        let names: Vec<&str> = plan.stages.iter().map(|s| s.name()).collect();
        assert_eq!(names, vec!["where", "limit", "where"]);
    }

    #[test]
    fn final_projection_is_the_last_select() {
        let pipeline = parse("where lineNo > 0 | select lineNo | select lineNo, raw").unwrap();
        let plan = LogicalPlan::from_pipeline(&pipeline);
        assert_eq!(
            plan.final_projection().map(|c| c.to_vec()),
            Some(vec!["lineNo".to_string(), "raw".to_string()])
        );
    }
}
