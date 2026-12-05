//! The content identity that the "unsaved" mark is built on.

// Test code is outside the coding rules (the rules check requires this exact list).
#![allow(
    clippy::too_many_lines,
    clippy::excessive_nesting,
    clippy::too_many_arguments,
    clippy::fn_params_excessive_bools,
    clippy::struct_excessive_bools,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stdout,
    clippy::print_stderr
)]

use edicore_text::{CharIndex, Document};

fn type_at(doc: &mut Document, at: usize, text: &str, ms: u64) {
    doc.edit_at(CharIndex(at)..CharIndex(at), text, ms);
}

#[test]
fn undoing_back_to_a_saved_point_matches_it_again() {
    let mut doc = Document::from_text("abc");
    assert_eq!(doc.undo_state(), 0);
    type_at(&mut doc, 3, "d", 1_000);
    let saved = doc.undo_state();
    doc.break_undo_group();

    type_at(&mut doc, 4, "e", 1_100);
    assert_ne!(doc.undo_state(), saved);
    doc.undo();
    assert_eq!(doc.to_string(), "abcd");
    assert_eq!(doc.undo_state(), saved);
    doc.redo();
    assert_ne!(doc.undo_state(), saved);
    doc.undo();
    doc.undo();
    assert_eq!(doc.undo_state(), 0, "all the way back is the original");
}

#[test]
fn typing_into_a_group_changes_its_identity() {
    let mut doc = Document::from_text("");
    type_at(&mut doc, 0, "a", 1_000);
    let after_a = doc.undo_state();
    // Within the grouping interval: same group, different content.
    type_at(&mut doc, 1, "b", 1_100);
    assert_ne!(doc.undo_state(), after_a);
}

#[test]
fn a_new_edit_after_undo_is_not_the_old_state() {
    let mut doc = Document::from_text("");
    type_at(&mut doc, 0, "x", 1_000);
    let with_x = doc.undo_state();
    doc.undo();
    type_at(&mut doc, 0, "y", 5_000);
    assert_ne!(doc.undo_state(), with_x);
}
