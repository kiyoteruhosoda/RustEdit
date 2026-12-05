//! DSL completions and diagnostics.

use super::*;

impl LogSelectionPolicyView {
    /// R-2: contextual completion for the DSL editor.
    ///
    /// `dsl_completion` has existed in the application layer since the DSL
    /// shipped but was never called from the UI. Candidates are requested
    /// through the command bus (per the UI command policy) and inserted by
    /// replacing the partial identifier under the caret.
    pub(super) fn show_dsl_completions(
        &mut self,
        ui: &mut egui::Ui,
        state: &mut AppState,
        cursor_char: Option<usize>,
        editor_focused: bool,
    ) {
        if !editor_focused {
            self.dsl_completions.clear();
            return;
        }
        let Some(cursor_char) = cursor_char else {
            return;
        };
        let cursor_byte = char_to_byte_index(&self.dsl_text, cursor_char);

        // Only re-query when the text or caret actually moved: the proposal
        // pass walks the prefix, and this runs every frame.
        let key = (self.dsl_text.clone(), cursor_byte);
        if self.dsl_completion_key.as_ref() != Some(&key) {
            let schema = state.active().and_then(|f| f.schema.clone());
            self.dsl_completions =
                match state.dispatch_command(CommandRequest::CompleteDsl(CompleteDslCommand {
                    query: self.dsl_text.clone(),
                    cursor: cursor_byte,
                    schema,
                })) {
                    Ok(result) => match result.payload {
                        CommandPayload::DslCompletions(items) => items,
                        CommandPayload::None => Vec::new(),
                    },
                    Err(_) => Vec::new(),
                };
            self.dsl_completion_key = Some(key);
        }

        if self.dsl_completions.is_empty() {
            return;
        }

        let mut chosen: Option<String> = None;
        ui.horizontal_wrapped(|ui| {
            for item in self.dsl_completions.iter().take(MAX_COMPLETION_CHIPS) {
                let label = match &item.detail {
                    Some(d) => format!("{} : {d}", item.text),
                    None => item.text.clone(),
                };
                if ui.small_button(&item.text).on_hover_text(label).clicked() {
                    chosen = Some(item.text.clone());
                }
            }
        });

        if let Some(text) = chosen {
            let inserted_at = insert_completion(&mut self.dsl_text, cursor_byte, &text);
            // Force a refresh on the next frame against the new text.
            self.dsl_completion_key = None;
            self.dsl_completions.clear();
            let _ = inserted_at;
        }
    }

    /// R-2: show the parse diagnostic with its real line / column so the
    /// user can find the offending token.
    pub(super) fn show_dsl_diagnostics(&mut self, ui: &mut egui::Ui, _state: &mut AppState) {
        if self.dsl_text.trim().is_empty() {
            self.dsl_diagnostic = None;
            return;
        }
        if self.dsl_diagnostic.as_ref().map(|(t, _)| t) != Some(&self.dsl_text) {
            self.dsl_diagnostic = Some((self.dsl_text.clone(), diagnose_dsl(&self.dsl_text)));
        }
        let Some((_, Some(d))) = &self.dsl_diagnostic else {
            return;
        };
        ui.colored_label(
            ui.visuals().error_fg_color,
            format!("Line {}, column {}: {}", d.line, d.column, d.message),
        );
        if let Some(excerpt) = &d.excerpt {
            ui.label(egui::RichText::new(excerpt).monospace().small());
        }
    }
}
