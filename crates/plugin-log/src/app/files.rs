//! Opening and closing files and changing the encoding of the active one.

use super::*;

impl AppState {
    pub(super) fn alloc_tab_id(&mut self) -> u64 {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        id
    }

    pub(super) fn cache_db_path() -> std::path::PathBuf {
        let base = std::env::var("APPDATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| {
                std::env::var("HOME")
                    .ok()
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|| std::path::PathBuf::from("."))
                    .join(".local")
                    .join("share")
            });
        base.join("RustLogView").join("logview.db")
    }
    pub fn request_open_file(
        &mut self,
        path: std::path::PathBuf,
        encoding: rust_log_view::types::FileEncoding,
    ) {
        if self
            .open_files
            .iter()
            .any(|f| f.domain.log_file.path == path)
        {
            if let Some(idx) = self
                .open_files
                .iter()
                .position(|f| f.domain.log_file.path == path)
            {
                self.dispatch(Action::SwitchTab { index: idx });
            }
            return;
        }
        if self.pending_opens.iter().any(|p| p.path == path) {
            return;
        }
        let file_size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        self.debug_log.info(format!(
            "Opening: {} ({:.1} MB)",
            path.display(),
            file_size as f64 / 1_048_576.0
        ));
        let (tx, rx) = crossbeam_channel::bounded::<IndexMsg>(64);
        self.pending_opens.push(PendingOpen {
            path: path.clone(),
            progress: 0.0,
            rx,
            mode: PendingOpenMode::NewTab,
        });
        let cache_path = Self::cache_db_path();
        let waker = self.repaint.clone();
        std::thread::spawn(move || {
            let cache =
                match rust_log_view::infra::cache::sqlite_cache::SqliteCache::new(cache_path) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tx.send(IndexMsg::Error(e.to_string()));
                        waker.wake();
                        return;
                    }
                };
            let tx2 = tx.clone();
            let result = rust_log_view::infra::log_file::LogFile::open(
                &path,
                Some(encoding),
                &cache,
                |bytes| {
                    let _ = tx2.send(IndexMsg::Progress {
                        bytes,
                        total: file_size,
                    });
                },
            );
            match result {
                Ok(log) => {
                    let _ = tx.send(IndexMsg::Done(Box::new(log)));
                }
                Err(e) => {
                    let _ = tx.send(IndexMsg::Error(e.to_string()));
                }
            }
            waker.wake();
        });
    }
    pub fn close_file(&mut self, idx: usize) {
        if idx >= self.open_files.len() {
            return;
        }
        // Cancel any in-flight work for this tab
        let file = &self.open_files[idx];
        file.cancel_search();
        file.cancel_query();
        self.open_files.remove(idx);

        match self.active_file {
            Some(active) if active == idx => {
                self.active_file = if self.open_files.is_empty() {
                    None
                } else {
                    Some(idx.min(self.open_files.len() - 1))
                };
                self.workspace.tabs.active_tab = self.active_file;
            }
            Some(active) if active > idx => {
                self.active_file = Some(active - 1);
                self.workspace.tabs.active_tab = self.active_file;
            }
            _ => {}
        }
    }

    pub fn change_active_encoding(&mut self, encoding: rust_log_view::types::FileEncoding) {
        let Some(idx) = self.active_file else {
            return;
        };
        let (target_tab_id, path, view, selected_line, scroll_to_line, schema, decoder_policy) = {
            let Some(current) = self.open_files.get(idx) else {
                return;
            };
            (
                current.tab_id,
                current.domain.log_file.path.clone(),
                current.ui.view,
                current.ui.selected_line,
                current.ui.scroll_to_line,
                current.schema.clone(),
                current.decoder_policy,
            )
        };
        // Re-entrancy guard (N-4): rapid encoding changes on the same tab
        // would race their completions; `open_file` has the equivalent
        // guard via its path check.
        if self.pending_opens.iter().any(|p| {
            matches!(&p.mode, PendingOpenMode::ReplaceTab { target_tab_id: t, .. } if *t == target_tab_id)
        }) {
            // Must be user-visible (U-1): a silently dropped selection looks
            // like the encoding menu did nothing.
            self.notify_error(format!(
                "Encoding change ignored — re-indexing of {} is still running; \
                 pick the encoding again once it finishes",
                path.display()
            ));
            return;
        }
        let file_size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);

        let (tx, rx) = crossbeam_channel::bounded::<IndexMsg>(64);
        self.pending_opens.push(PendingOpen {
            path: path.clone(),
            progress: 0.0,
            rx,
            mode: PendingOpenMode::ReplaceTab {
                target_tab_id,
                snapshot: ActiveFileSnapshot {
                    view,
                    selected_line,
                    scroll_to_line,
                    schema,
                    decoder_policy,
                },
            },
        });

        let cache_path = Self::cache_db_path();
        let waker = self.repaint.clone();
        std::thread::spawn(move || {
            let cache =
                match rust_log_view::infra::cache::sqlite_cache::SqliteCache::new(cache_path) {
                    Ok(cache) => cache,
                    Err(e) => {
                        let _ = tx.send(IndexMsg::Error(e.to_string()));
                        waker.wake();
                        return;
                    }
                };

            let tx2 = tx.clone();
            let result = rust_log_view::infra::log_file::LogFile::open(
                &path,
                Some(encoding),
                &cache,
                |bytes| {
                    let _ = tx2.send(IndexMsg::Progress {
                        bytes,
                        total: file_size,
                    });
                },
            );

            match result {
                Ok(log) => {
                    let _ = tx.send(IndexMsg::Done(Box::new(log)));
                }
                Err(e) => {
                    let _ = tx.send(IndexMsg::Error(e.to_string()));
                }
            }
            waker.wake();
        });
    }
}
