//! Query Context (DDD Bounded Context).
//!
//! This module owns the DSL's lexing/syntax/semantic evaluation and the typed comparison rules.
//! It does not take on Presentation/Encoding concerns and is meant to be used via the
//! Application layer.

pub mod adapter;
pub mod ast;
pub mod coercion_policy;
pub mod datetime_parser;
pub mod error;
pub mod lexer;
pub mod logical_plan;
pub mod parser;
pub mod typed_value;

pub use ast::{
    CompOp, Condition, FieldRef, Literal, Pipeline, SortDirection, SpecialField, Stage, StringFn,
};
pub use error::QueryUiError;
pub use parser::parse;

pub use coercion_policy::QueryDiagnostic;
pub use typed_value::{TypedValue, ValueCell, ValueKind};

pub use logical_plan::{LogicalPlan, LogicalStage, SortSpec};
