//! # edicore-syntax — asynchronous syntax highlighting (spec §9.3 / §2.3)
//!
//! Designed with top priority on the UI never blocking on a parse, even right after an edit (P5).
//!
//! ```text
//! UI thread                          worker thread
//!   edit
//!    ├─ position fix-up via Tree::edit (O(log n), immediate)
//!    └─ HighlightWorker::request  ──▶ request slot (overwritten by the latest one)
//!       (returns immediately)           │
//!                                       ├─ SyntaxParser::parse
//!                                       └─ HighlightMapSource::replace
//!                                          (only swaps the Arc)
//! ```
//!
//! **Unparsed lines are drawn as plain text** (spec §9.3), so rendering does not stop even
//! when parsing falls behind.
//!
//! ## Highlighting approach (decision of spec §13 #1)
//!
//! Both are supported, with [`SyntaxParser`] as the boundary.
//!
//! - [`LogTokenizer`][struct@LogTokenizer]: for logs. Lines are independent; no syntax tree
//! - `TreeSitterParser` (feature `tree-sitter`): for source code.
//!   Incremental parsing via `Tree::edit`
//!
//! See `docs/edicore_spec_decisions_ja.md` for how this was decided.

// Test code is outside the coding rules (the rules check requires this exact list).
#![cfg_attr(
    test,
    allow(
        clippy::too_many_lines,
        clippy::excessive_nesting,
        clippy::too_many_arguments,
        clippy::fn_params_excessive_bools,
        clippy::struct_excessive_bools,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::print_stdout,
        clippy::print_stderr
    )
)]

mod parser;
mod token;
mod worker;

pub use parser::{LogTokenizer, SyntaxParser};
pub use token::{Token, TokenKind, TokenTheme};
pub use worker::HighlightWorker;

#[cfg(feature = "tree-sitter")]
pub use parser::TreeSitterParser;
