//! Synchronous DSL auto-completion.
//!
//! Given the current query string and the caret position, this module
//! proposes contextual completion candidates. The caller (typically
//! `CommandBus::dispatch(CompleteDsl(...))`) treats the result as
//! read-only data; nothing here mutates state.
//!
//! The matcher is intentionally tiny: it inspects the *prefix* up to
//! the cursor, finds the last unfinished token, and decides what the
//! user is most likely about to type. It does not parse the full
//! query — partial / invalid input is the common case during typing.

use crate::domain::query::ast::SpecialField;
use crate::domain::schema::LogSchema;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompletionKind {
    Stage,
    Field,
    Method,
    Keyword,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DslCompletion {
    pub text: String,
    pub kind: CompletionKind,
    pub detail: Option<String>,
}

impl DslCompletion {
    pub fn new(text: impl Into<String>, kind: CompletionKind) -> Self {
        Self {
            text: text.into(),
            kind,
            detail: None,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

const STAGE_KEYWORDS: &[&str] = &["where", "context", "select", "sort", "limit", "export"];
const COMPARISON_KEYWORDS: &[&str] = &["between", "like", "asc", "desc"];
const STRING_METHODS: &[&str] = &[
    "contains",
    "startsWith",
    "endsWith",
    "regex",
    "isEmpty",
    "isNotEmpty",
    "hasNonPrintable",
    "isNull",
    "isNotNull",
];

/// Propose completions for `query[..cursor]`.
///
/// Cursors past the end of the string are clamped. The output is
/// stable: stage-start contexts return stages, field-position contexts
/// return special fields + schema columns, and dot-method contexts
/// return the string-call method list. Empty query → all stages.
pub fn propose_dsl_completions(
    query: &str,
    cursor: usize,
    schema: Option<&LogSchema>,
) -> Vec<DslCompletion> {
    let cursor = cursor.min(query.len());
    let prefix = &query[..cursor];

    if prefix.trim().is_empty() {
        return STAGE_KEYWORDS
            .iter()
            .map(|s| DslCompletion::new(*s, CompletionKind::Stage))
            .collect();
    }

    // Dot completion: `field.<word_in_progress>` → method names.
    if let Some(dot_idx) = prefix.rfind('.') {
        let after_dot = &prefix[dot_idx + 1..];
        if after_dot
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_')
            // The character before the dot must look like an identifier
            // tail; otherwise this is probably a decimal literal.
            && prefix[..dot_idx]
                .chars()
                .last()
                .map(|c| c.is_alphanumeric() || c == '_')
                .unwrap_or(false)
        {
            return rank_prefix(after_dot, STRING_METHODS, CompletionKind::Method);
        }
    }

    // Pipe-start completion: `... | <word>` → stages.
    if let Some(stage_word) = prefix_after_pipe(prefix) {
        return rank_prefix(stage_word, STAGE_KEYWORDS, CompletionKind::Stage);
    }

    // After `where ` → field name completion.
    if let Some(field_word) = prefix_after_where(prefix) {
        let mut out: Vec<DslCompletion> = Vec::new();
        for f in special_field_names() {
            if f.to_lowercase().starts_with(&field_word.to_lowercase()) {
                out.push(DslCompletion::new(f, CompletionKind::Field).with_detail("special"));
            }
        }
        if let Some(s) = schema {
            for col in &s.columns {
                if col
                    .name
                    .to_lowercase()
                    .starts_with(&field_word.to_lowercase())
                {
                    out.push(
                        DslCompletion::new(&col.name, CompletionKind::Field)
                            .with_detail(col.field_type.label()),
                    );
                }
            }
        }
        if !out.is_empty() {
            return out;
        }
    }

    // Comparison-keyword completion: after a field with whitespace,
    // suggest `between` / `like` alongside operators (operators are
    // single-char and not great as completions, so we keep keywords).
    if let Some(word) = trailing_word(prefix) {
        let mut hits = rank_prefix(word, COMPARISON_KEYWORDS, CompletionKind::Keyword);
        hits.extend(rank_prefix(word, STAGE_KEYWORDS, CompletionKind::Stage));
        if !hits.is_empty() {
            return hits;
        }
    }

    Vec::new()
}

fn special_field_names() -> Vec<&'static str> {
    // Sourced from `SpecialField::all()` so a new pseudo-field shows up in
    // completion without a second list to remember.
    SpecialField::all()
        .iter()
        .map(|s| s.canonical_name())
        .collect()
}

fn rank_prefix(word: &str, candidates: &[&str], kind: CompletionKind) -> Vec<DslCompletion> {
    let lower = word.to_lowercase();
    candidates
        .iter()
        .filter(|c| c.to_lowercase().starts_with(&lower))
        .map(|c| DslCompletion::new(*c, kind.clone()))
        .collect()
}

fn trailing_word(prefix: &str) -> Option<&str> {
    let bytes = prefix.as_bytes();
    let end = bytes.len();
    let mut start = end;
    while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        start -= 1;
    }
    if start == end {
        return None;
    }
    // If the previous non-word char is a `.`, we already handled this
    // case as a method completion.
    if start > 0 && bytes[start - 1] == b'.' {
        return None;
    }
    let word = &prefix[start..end];
    if word.is_empty() { None } else { Some(word) }
}

/// Like `trailing_word` but only returns the partial token when the
/// nearest preceding non-whitespace character is a pipe, indicating
/// the user is starting a new stage. Returns `Some("")` when the pipe
/// is followed by whitespace only.
fn prefix_after_pipe(prefix: &str) -> Option<&str> {
    let trimmed = prefix.trim_end_matches(|c: char| c.is_alphanumeric() || c == '_');
    let trimmed_end = trimmed.trim_end();
    let last = trimmed_end.chars().last()?;
    if last != '|' {
        return None;
    }
    // Skip any `||` (logical OR) — a pipe stage separator can never
    // appear immediately after another pipe in valid input.
    if trimmed_end.ends_with("||") {
        return None;
    }
    let stage_word = &prefix[trimmed.len()..];
    Some(stage_word)
}

/// Returns the partial field name when the user has typed `where`
/// followed by whitespace (and optionally part of a field name).
fn prefix_after_where(prefix: &str) -> Option<&str> {
    let lower = prefix.to_lowercase();
    let where_idx = lower.rfind("where")?;
    let after = &prefix[where_idx + 5..];
    // Require whitespace immediately after `where`.
    if !after.starts_with(|c: char| c.is_whitespace()) {
        return None;
    }
    // Disallow further pipes / operators between `where` and the cursor.
    if after.contains('|') || after.contains("==") || after.contains("&&") {
        return None;
    }
    let trimmed = after.trim_start();
    // The word being typed is the trailing identifier characters.
    let bytes = trimmed.as_bytes();
    let mut start = bytes.len();
    while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        start -= 1;
    }
    if start != bytes.len() && trimmed[..start].chars().any(|c| !c.is_whitespace()) {
        // Field already has whitespace before the trailing word — we are
        // past the field-name position.
        return None;
    }
    Some(&trimmed[start..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::schema::{FieldType, LogSchema, SchemaField};

    fn schema_with(columns: &[(&str, FieldType)]) -> LogSchema {
        LogSchema {
            name: "t".into(),
            format: "delimited".into(),
            encoding: None,
            delimiter: Some(','),
            columns: columns
                .iter()
                .map(|(n, t)| SchemaField {
                    name: (*n).into(),
                    field_type: t.clone(),
                })
                .collect(),
            metadata: Default::default(),
        }
    }

    #[test]
    fn empty_query_returns_all_stages() {
        let hits = propose_dsl_completions("", 0, None);
        let titles: Vec<_> = hits.iter().map(|h| h.text.as_str()).collect();
        assert!(titles.contains(&"where"));
        assert!(titles.contains(&"select"));
        assert!(titles.contains(&"limit"));
        assert!(titles.contains(&"context"));
    }

    #[test]
    fn dot_method_completion_matches_prefix() {
        let q = "where raw.con";
        let hits = propose_dsl_completions(q, q.len(), None);
        assert!(hits.iter().any(|h| h.text == "contains"));
        assert!(hits.iter().all(|h| h.kind == CompletionKind::Method));
    }

    #[test]
    fn after_where_field_completion_includes_special_fields_and_schema() {
        let schema = schema_with(&[("level", FieldType::String)]);
        let q = "where l";
        let hits = propose_dsl_completions(q, q.len(), Some(&schema));
        assert!(
            hits.iter().any(|h| h.text == "lineNo"),
            "got: {:?}",
            hits.iter().map(|h| &h.text).collect::<Vec<_>>()
        );
        assert!(hits.iter().any(|h| h.text == "level"));
    }

    #[test]
    fn after_pipe_completion_offers_stages() {
        let q = "where lineNo > 0 | s";
        let hits = propose_dsl_completions(q, q.len(), None);
        assert!(hits.iter().any(|h| h.text == "select"));
        assert!(hits.iter().any(|h| h.text == "sort"));
    }

    #[test]
    fn new_stages_and_fields_are_offered() {
        let q = "where lineNo > 0 | e";
        let hits = propose_dsl_completions(q, q.len(), None);
        assert!(hits.iter().any(|h| h.text == "export"));

        let q = "where rawByte";
        let hits = propose_dsl_completions(q, q.len(), None);
        assert!(hits.iter().any(|h| h.text == "rawByteLength"));
    }

    #[test]
    fn comparison_keyword_completion_offers_between_and_like() {
        let q = "where lineNo bet";
        let hits = propose_dsl_completions(q, q.len(), None);
        assert!(hits.iter().any(|h| h.text == "between"));

        let q = "where raw lik";
        let hits = propose_dsl_completions(q, q.len(), None);
        assert!(hits.iter().any(|h| h.text == "like"));
    }
}
