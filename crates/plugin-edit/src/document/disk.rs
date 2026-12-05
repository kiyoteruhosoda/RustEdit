//! Crash recovery snapshots and what to do when the file changed on disk.

use super::*;

impl TextDocument {
    /// A copy of the unsaved state, if there is anything unsaved.
    pub fn recovery_snapshot(&self) -> Option<RecoverySnapshot> {
        self.is_dirty().then(|| RecoverySnapshot {
            id: self.recovery_id.clone(),
            title: self.title.clone(),
            path: self.path.clone(),
            encoding: self.encoding.label().to_string(),
            text: self.view.document().to_string(),
            kept: false,
        })
    }

    pub fn recovery_id(&self) -> &str {
        &self.recovery_id
    }

    /// The document as it was when its copy was taken: unsaved, and saving
    /// goes back to the file it came from.
    pub fn recovered(snapshot: RecoverySnapshot, shared: Shared) -> Self {
        let mut doc = Self::from_text(&snapshot.title, &snapshot.text, shared);
        doc.recovery_id = snapshot.id;
        doc.encoding = TextEncoding::ALL
            .into_iter()
            .find(|e| e.label() == snapshot.encoding)
            .unwrap_or(TextEncoding::Utf8);
        if let Some(path) = snapshot.path {
            // The file is whatever is on disk now; that is not "changed on
            // disk" news, the recovered text is the change.
            doc.disk_mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
            doc.path = Some(path);
        }
        doc
    }

    /// The file's modification time, when it has changed on disk since it
    /// was opened, saved or last taken in.
    pub fn disk_change(&self) -> Option<SystemTime> {
        let path = self.path.as_ref()?;
        let on_disk = std::fs::metadata(path).and_then(|m| m.modified()).ok()?;
        (Some(on_disk) != self.disk_mtime).then_some(on_disk)
    }

    /// The change on disk the user is being asked about, if any.
    pub fn disk_question(&self) -> Option<SystemTime> {
        self.disk_question
    }

    /// Note that the user is being asked about the change made at `mtime`.
    pub fn ask_about_disk_change(&mut self, mtime: SystemTime) {
        self.disk_question = Some(mtime);
    }

    /// The answer "keep my changes": the change on disk asked about counts
    /// as seen, so saving (by hand or automatically) writes over it. A later
    /// change on disk is a new question.
    pub fn keep_over_disk(&mut self) {
        if let Some(mtime) = self.disk_question.take() {
            self.disk_mtime = Some(mtime);
        }
        // The text now differs from the file however far it is undone.
        self.force_dirty = true;
    }

    /// Take in the file as it is on disk now, replacing the text as one undo
    /// step, so Ctrl+Z still brings the old text back. The caret and the
    /// scroll stay where they were, as far as the new text allows.
    pub fn take_disk_version(&mut self) -> Result<(), String> {
        let Some(path) = self.path.clone() else {
            return Err("The document has no file to reload from.".to_string());
        };
        let loaded = load_file(&path)?;
        let text = loaded.document.to_string();
        if text != self.view.document().to_string() {
            let caret = self.view.caret().pos;
            let top = self.view.viewport().scroll_row;
            self.view.break_undo_group();
            self.replace_all_text(&text);
            self.view.break_undo_group();
            let _ = self.view.select_range(caret, caret);
            let _ = self.view.scroll_to_row(top);
            self.forget_widest();
        }
        self.view.set_line_endings(loaded.document.line_endings());
        self.encoding = loaded.encoding;
        self.saved_state = self.view.document().undo_state();
        self.force_dirty = false;
        self.disk_mtime = loaded.mtime;
        self.disk_question = None;
        self.open_warning = loaded.lossy.then(lossy_warning);
        Ok(())
    }
}
