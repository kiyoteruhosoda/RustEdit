//! Documents: new, open, preview, reload on change, save, close, and what is persisted.

use super::*;

impl ShellApp {
    // ---- documents ------------------------------------------------------

    pub(super) fn new_document(&mut self) {
        if let Some(doc) = self.blank_document() {
            self.win.docs.push(doc);
            self.set_active(Some(self.win.docs.len() - 1));
        }
    }

    /// A new Untitled document, numbered after every one open in any window.
    pub(super) fn blank_document(&mut self) -> Option<Box<dyn DocumentView>> {
        // Tabs brought back from last time may already use the next number.
        let title = loop {
            self.untitled_counter += 1;
            let title = format!("Untitled {}", self.untitled_counter);
            let taken = (0..self.windows.len())
                .any(|i| self.window(i).docs.iter().any(|d| d.given_title() == title));
            if !taken {
                break title;
            }
        };
        (0..self.providers.len())
            .filter(|&i| self.provider_on(i))
            .find_map(|i| self.providers[i].new_empty(&title))
    }

    /// Whether a document kind may open new files: its plugin is on.
    /// What the open dialog lists: all files first, then each enabled kind's own types.
    /// The folder the open dialog starts in: the active tab's file's folder,
    /// or, for a new document a plugin keeps in a file (a workspace's), that
    /// file's folder. `None` leaves it to the system.
    pub fn open_dialog_dir(&mut self) -> Option<PathBuf> {
        let doc = self.win.docs.get_mut(self.win.active?)?;
        if let Some(path) = doc.path() {
            return path.parent().map(Path::to_path_buf);
        }
        let kept = self
            .plugins
            .iter_mut()
            .filter(|p| p.enabled)
            .find_map(|p| p.plugin.save_path(doc.as_mut()))?;
        kept.parent().map(Path::to_path_buf)
    }

    pub fn open_filters(&self) -> Vec<FileType> {
        let mut filters = vec![all_files()];
        for (i, provider) in self.providers.iter().enumerate() {
            if !self.provider_on(i) {
                continue;
            }
            for t in provider.file_types() {
                if !filters.contains(&t) {
                    filters.push(t);
                }
            }
        }
        filters
    }

    pub(super) fn provider_on(&self, provider: usize) -> bool {
        self.provider_owner
            .get(provider)
            .is_some_and(|&owner| self.plugins[owner].enabled)
    }

    /// Reopen as another kind. Refuses rather than dropping unsaved changes.
    pub(super) fn open_path_as(&mut self, path: PathBuf, kind: &'static str, ctx: &egui::Context) {
        let Some(provider) = self.providers.iter().position(|p| p.kind() == kind) else {
            return;
        };
        if !self.provider_on(provider) {
            let name = self.plugins[self.provider_owner[provider]]
                .plugin
                .info()
                .name;
            self.actions.error(format!(
                "{name} is switched off. Turn it on in Settings ▸ Plugins to open files this way."
            ));
            return;
        }
        if let Some(existing) = self.win.docs.iter().position(|d| d.path() == Some(&path)) {
            if self.win.docs[existing].is_dirty() {
                self.actions
                    .error("Save the file before opening it another way.");
                return;
            }
            self.win.docs.remove(existing);
            self.win.active = None;
        }
        self.start_open(path, provider, Place::Tab, ctx);
    }

    pub(super) fn start_open(
        &mut self,
        path: PathBuf,
        provider: usize,
        place: Place,
        ctx: &egui::Context,
    ) {
        let job = self.providers[provider].load(&path);
        let (tx, rx) = channel();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(job());
            repaint.request_repaint();
        });
        self.win.pending.push(PendingOpen {
            path,
            provider,
            place,
            rx,
        });
    }

    /// Open `path`, or show it where it is open already. A preview goes
    /// into the preview tab; anything else keeps the file's tab for good.
    pub(super) fn open_path(&mut self, path: PathBuf, place: Place, ctx: &egui::Context) {
        if place != Place::Preview {
            if self.win.preview.as_ref() == Some(&path) {
                self.win.preview = None;
            }
            for pending in self.win.pending.iter_mut().filter(|p| p.path == path) {
                if pending.place == Place::Preview {
                    pending.place = Place::Tab;
                }
            }
        }
        // Open already, in this window or another: show it where it is.
        let open = (0..self.windows.len()).find_map(|i| {
            let docs = &self.window(i).docs;
            docs.iter()
                .position(|d| d.path() == Some(&path))
                .map(|tab| (i, tab))
        });
        // For a window of its own: its tab moves out, unless it is alone in
        // its window already.
        if place == Place::NewWindow
            && let Some((i, tab)) = open
            && self.window(i).docs.len() > 1
        {
            self.tab_moves.push(TabMove::Split {
                from: self.window(i).id,
                tab,
                pos: None,
                size: None,
            });
            return;
        }
        if let Some((i, existing)) = open {
            if i == self.cur {
                self.set_active(Some(existing));
            } else {
                let window = &mut self.windows[i];
                window.active = Some(existing);
                window.focus_document = true;
                window.bring_to_front = true;
            }
            return;
        }
        let loading =
            (0..self.windows.len()).any(|i| self.window(i).pending.iter().any(|p| p.path == path));
        if loading {
            return;
        }
        let best = self
            .providers
            .iter()
            .enumerate()
            .filter(|(i, _)| self.provider_on(*i))
            .map(|(i, p)| (i, p.bid(&path)))
            .filter(|(_, bid)| *bid > 0)
            .max_by_key(|(_, bid)| *bid);
        let Some((provider, _)) = best else {
            self.actions
                .error(format!("No plugin can open {}", path.display()));
            return;
        };
        self.start_open(path, provider, place, ctx);
    }

    /// The tab showing the preview, while it has no changes.
    pub(super) fn preview_tab(&self) -> Option<usize> {
        let path = self.win.preview.as_ref()?;
        self.win
            .docs
            .iter()
            .position(|d| d.path() == Some(path) && !d.is_dirty())
    }

    /// The preview tab ends once edited, closed or moved to another window.
    pub(super) fn settle_preview(&mut self) {
        let Some(path) = self.win.preview.clone() else {
            return;
        };
        let shown = self.win.docs.iter().find(|d| d.path() == Some(&path));
        let loading = self
            .win
            .pending
            .iter()
            .any(|p| p.place == Place::Preview && p.path == path);
        if shown.is_some_and(|d| d.is_dirty()) || (shown.is_none() && !loading) {
            self.win.preview = None;
        }
    }

    pub(super) fn poll_pending(&mut self) {
        let mut i = 0;
        while i < self.win.pending.len() {
            match self.win.pending[i].rx.try_recv() {
                Ok(result) => {
                    let done = self.win.pending.remove(i);
                    match result {
                        Ok(loaded) => {
                            self.settings.remember_recent(&done.path);
                            let doc = self.providers[done.provider].finish(loaded);
                            match done.place {
                                Place::Preview => self.put_in_preview(doc, done.path),
                                Place::Tab => self.replace_blank_or_push(doc),
                                // Between frames: a window cannot open in the
                                // middle of another's.
                                Place::NewWindow => self.new_windows.push(doc),
                            }
                        }
                        Err(e) => self
                            .actions
                            .error(format!("Could not open {}: {e}", done.path.display())),
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => i += 1,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    let done = self.win.pending.remove(i);
                    self.actions
                        .error(format!("Could not open {}", done.path.display()));
                }
            }
        }
    }

    /// Make every window's tabs follow a file or folder renamed or deleted
    /// on disk. A renamed file's tab takes the new name; one whose kind
    /// cannot follow opens again from there. A deleted file's tab closes,
    /// unless it has unsaved changes, which stay to be saved somewhere.
    pub(super) fn apply_file_change(&mut self, change: FileChange, ctx: &egui::Context) {
        let front = self.cur;
        for i in 0..self.windows.len() {
            self.switch_to(i);
            let mut tab = self.win.docs.len();
            while tab > 0 {
                tab -= 1;
                let Some(old) = self.win.docs[tab].path().map(Path::to_path_buf) else {
                    continue;
                };
                match &change {
                    FileChange::Deleted(path) if old.starts_with(path) => {
                        if !self.win.docs[tab].is_dirty() {
                            self.remove_tab(tab);
                        }
                    }
                    FileChange::Renamed { from, to } if old.starts_with(from) => {
                        let Ok(rest) = old.strip_prefix(from) else {
                            continue;
                        };
                        let new = if rest.as_os_str().is_empty() {
                            to.clone()
                        } else {
                            to.join(rest)
                        };
                        if self.win.preview.as_ref() == Some(&old) {
                            self.win.preview = Some(new.clone());
                        }
                        if !self.win.docs[tab].follow_move(&new) && !self.win.docs[tab].is_dirty() {
                            let _ = self.take_tab(tab);
                            self.open_path(new, Place::Tab, ctx);
                        }
                    }
                    _ => {}
                }
            }
        }
        self.switch_to(front.min(self.windows.len() - 1));
    }

    /// Into the preview tab, taking the place of the file it showed.
    pub(super) fn put_in_preview(&mut self, doc: Box<dyn DocumentView>, path: PathBuf) {
        match self.preview_tab() {
            Some(at) => {
                self.win.docs[at] = doc;
                self.set_active(Some(at));
            }
            None => self.replace_blank_or_push(doc),
        }
        self.win.preview = Some(path);
    }

    /// The blank tab a new window starts with gives way to the first real file.
    pub(super) fn replace_blank_or_push(&mut self, doc: Box<dyn DocumentView>) {
        if self.win.is_blank() {
            self.win.docs[0] = doc;
            self.set_active(Some(0));
        } else {
            self.win.docs.push(doc);
            self.set_active(Some(self.win.docs.len() - 1));
        }
    }

    pub(super) fn save_tab(&mut self, index: usize, save_as: bool) -> bool {
        let Some(doc) = self.win.docs.get_mut(index) else {
            return false;
        };
        if !doc.can_save() {
            return false;
        }
        // A file a plugin already keeps the new document in (a workspace's
        // copy): saving onto it is no overwrite, so no dialog asks.
        let kept = if doc.path().is_none() {
            self.plugins
                .iter_mut()
                .filter(|p| p.enabled)
                .find_map(|p| p.plugin.save_path(doc.as_mut()))
        } else {
            None
        };
        let target = if !save_as && kept.is_some() {
            kept
        } else if save_as || doc.path().is_none() {
            let mut dialog = with_filters(rfd::FileDialog::new(), &save_filters(&doc.file_types()));
            // Start where the file is, or where a plugin keeps the new one.
            if let Some(dir) = doc.path().or(kept.as_deref()).and_then(Path::parent) {
                dialog = dialog.set_directory(dir);
            }
            if let Some(name) = doc.suggested_file_name() {
                dialog = dialog.set_file_name(name);
            }
            match dialog.save_file() {
                Some(path) => Some(path),
                None => return false,
            }
        } else {
            None
        };
        match doc.save(target.as_deref()) {
            Ok(()) => {
                if let Some(path) = doc.path().map(Path::to_path_buf) {
                    self.settings.remember_recent(&path);
                }
                self.actions.emit(Event::Saved);
                true
            }
            Err(e) => {
                self.actions.error(format!("Could not save: {e}"));
                false
            }
        }
    }

    pub(super) fn remove_tab(&mut self, index: usize) {
        if index >= self.win.docs.len() {
            return;
        }
        self.win.docs.remove(index);
        let next = match self.win.active {
            _ if self.win.docs.is_empty() => None,
            Some(a) if a > index => Some(a - 1),
            Some(a) => Some(a.min(self.win.docs.len() - 1)),
            None => None,
        };
        self.set_active(next);
        if self.win.docs.is_empty() && !self.quitting && !self.exiting && !self.win.closing {
            // Falls through to the first screen if no kind has a blank page.
            self.new_document();
        }
    }

    pub(super) fn request_close_tab(&mut self, index: usize) {
        if self.win.docs.get(index).is_some_and(|d| d.is_dirty()) {
            self.win.close_prompt = Some(ClosePrompt {
                tab: index,
                after: AfterClose::Tab,
            });
        } else {
            self.remove_tab(index);
        }
    }

    /// The first unsaved tab, in any window, that no plugin keeps across
    /// the app ending.
    pub(super) fn first_tab_to_ask_anywhere(&mut self) -> bool {
        self.title_to_ask_anywhere().is_some()
    }

    /// The title of [`Self::first_tab_to_ask_anywhere`]'s tab.
    pub(super) fn title_to_ask_anywhere(&mut self) -> Option<String> {
        let cur = self.cur;
        for (i, window) in self.windows.iter_mut().enumerate() {
            let docs = if i == cur {
                &mut self.win.docs
            } else {
                &mut window.docs
            };
            if let Some(tab) = first_to_ask(&mut self.plugins, docs) {
                return Some(docs[tab].title());
            }
        }
        None
    }

    /// Every window's files, first window first.
    pub(super) fn open_tab_paths(&self) -> Vec<PathBuf> {
        (0..self.windows.len())
            .flat_map(|i| self.window(i).docs.iter())
            .filter_map(|d| d.path().map(Path::to_path_buf))
            .collect()
    }

    pub(super) fn persist(&mut self) {
        if self.exiting {
            // Every window's tabs at once: a plugin that tidies up what it
            // kept must see all of them, not one window's.
            self.with_all_docs(|plugins, docs, _| {
                for loaded in plugins.iter_mut().filter(|p| p.enabled) {
                    loaded.plugin.on_shutdown(docs);
                }
            });
            // A launch from now on waits for this one to end and starts on
            // its own, rather than handing its files to a closing app.
            self.requests = None;
        }
        self.settings.open_tabs = match &self.tabs_at_close {
            Some(tabs) => tabs.clone(),
            None => self.open_tab_paths(),
        };
        for loaded in &self.plugins {
            let info = loaded.plugin.info();
            if let Some(state) = loaded.plugin.save_state() {
                self.settings
                    .plugin_state
                    .insert(info.id.to_string(), state);
            }
            if !info.required {
                if loaded.enabled == info.default_enabled {
                    self.settings.plugin_enabled.remove(info.id);
                } else {
                    self.settings
                        .plugin_enabled
                        .insert(info.id.to_string(), loaded.enabled);
                }
            }
        }
        if let Err(e) = self.settings.save(&self.settings_path) {
            self.actions.error(format!("Could not save settings: {e}"));
        }
    }
}
