use super::*;

#[test]
fn char_cursor_maps_to_the_right_byte_for_multibyte_text() {
    let text = "where raw.contains(\"日本語\")";
    // Caret right after the opening quote.
    let chars: Vec<char> = text.chars().collect();
    let quote_idx = chars.iter().position(|&c| c == '"').unwrap() + 1;
    let byte = char_to_byte_index(text, quote_idx);
    assert!(text.is_char_boundary(byte));
    assert!(text[..byte].ends_with('"'));
}

#[test]
fn char_cursor_past_the_end_clamps() {
    let text = "abc";
    assert_eq!(char_to_byte_index(text, 99), text.len());
}

#[test]
fn completion_replaces_the_partial_identifier() {
    let mut text = String::from("where lineN");
    let end = text.len();
    let caret = insert_completion(&mut text, end, "lineNo");
    assert_eq!(text, "where lineNo");
    assert_eq!(caret, text.len());
}

#[test]
fn completion_after_a_dot_keeps_the_receiver() {
    let mut text = String::from("where raw.con");
    let end = text.len();
    insert_completion(&mut text, end, "contains");
    assert_eq!(text, "where raw.contains");
}

#[test]
fn completion_at_a_boundary_inserts_without_deleting() {
    let mut text = String::from("where lineNo > 0 | ");
    let end = text.len();
    insert_completion(&mut text, end, "limit");
    assert_eq!(text, "where lineNo > 0 | limit");
}

#[test]
fn completion_mid_text_only_touches_the_word_before_the_caret() {
    let mut text = String::from("where lin | limit 10");
    let caret = "where lin".len();
    insert_completion(&mut text, caret, "lineNo");
    assert_eq!(text, "where lineNo | limit 10");
}

#[test]
fn source_excerpt_points_at_the_column() {
    let text = "where lineNo > 0\n| bogus 3";
    let excerpt = source_excerpt(text, 2, 3).unwrap();
    let lines: Vec<&str> = excerpt.split('\n').collect();
    assert_eq!(lines[0], "| bogus 3");
    assert_eq!(lines[1], "  ^");
}

#[test]
fn source_excerpt_ignores_an_out_of_range_line() {
    assert!(source_excerpt("where x == 1", 9, 1).is_none());
}

// ── R-8: match modifiers, history ───────────────────────────────────

use rust_log_view::infra::settings::MAX_SEARCH_HISTORY;

fn panel_with(pattern: &str, mode: SearchMode) -> LogSelectionPolicyView {
    let mut p = LogSelectionPolicyView::new();
    p.query_text = pattern.to_string();
    p.mode = mode;
    p
}

#[test]
fn ctrl_f_leaves_line_range_mode_but_keeps_dsl() {
    let mut panel = panel_with("x", SearchMode::LineRange);
    panel.request_focus();
    assert!(panel.mode == SearchMode::Contains);
    assert!(panel.focus_pending);

    let mut panel = panel_with("x", SearchMode::Dsl);
    panel.request_focus();
    assert!(panel.mode == SearchMode::Dsl);
}

#[test]
fn match_options_only_apply_to_the_textual_modes() {
    let mut panel = panel_with("x", SearchMode::Contains);
    panel.whole_word = true;
    panel.exclude = true;
    assert_eq!(
        panel.match_options(),
        MatchOptions {
            whole_word: true,
            invert: true
        }
    );
    panel.mode = SearchMode::LineRange;
    assert_eq!(panel.match_options(), MatchOptions::default());
    panel.mode = SearchMode::Dsl;
    assert_eq!(panel.match_options(), MatchOptions::default());
}

#[test]
fn the_applied_filter_carries_the_modifiers() {
    let mut panel = panel_with("err", SearchMode::Contains);
    panel.whole_word = true;
    let applied = build_applied_filter(&panel);
    match applied.stage {
        FilterStage::Contains { options, .. } => assert!(options.whole_word),
        other => panic!("expected a Contains stage, got {other:?}"),
    }
    // The label says so too, or the pipeline list would show two
    // identical-looking stages that behave differently.
    assert!(applied.label.contains("[word]"), "{}", applied.label);
}

#[test]
fn the_search_query_carries_the_modifiers() {
    let mut panel = panel_with("noise", SearchMode::Regex);
    panel.exclude = true;
    let query = build_query(&panel).unwrap();
    assert!(query.options.invert);
}

#[test]
fn history_records_the_search_with_its_modifiers() {
    let mut panel = panel_with("ERROR", SearchMode::Regex);
    panel.whole_word = true;
    panel.remember_search();
    assert_eq!(panel.search_history.len(), 1);
    let entry = &panel.search_history[0];
    assert_eq!(entry.pattern, "ERROR");
    assert!(entry.regex && entry.whole_word);
}

#[test]
fn history_moves_a_repeat_to_the_front_instead_of_duplicating() {
    let mut panel = panel_with("a", SearchMode::Contains);
    panel.remember_search();
    panel.query_text = "b".into();
    panel.remember_search();
    panel.query_text = "a".into();
    panel.remember_search();
    assert_eq!(panel.search_history.len(), 2);
    assert_eq!(panel.search_history[0].pattern, "a");
}

#[test]
fn history_ignores_an_empty_pattern_and_stays_capped() {
    let mut panel = panel_with("   ", SearchMode::Contains);
    panel.remember_search();
    assert!(panel.search_history.is_empty());
    for i in 0..(MAX_SEARCH_HISTORY + 5) {
        panel.query_text = format!("p{i}");
        panel.remember_search();
    }
    assert_eq!(panel.search_history.len(), MAX_SEARCH_HISTORY);
}
