//! One pending undo for quick destructive actions: Library remove, Library
//! mark (un)watched, Continue Watching remove, watch queue remove and scene
//! bookmark delete. The action applies at
//! once and the undo bar (`appwindow.slint`, `undo_*`) offers a reversal for
//! a few seconds. Work that cannot be reversed (download cleanup after a
//! watched mark) waits until the offer closes. A new offer closes the old one.
//!
//! A reversal is a new explicit action, never a snapshot restore: restored
//! library entries are saved like an add, and watched marks are undone with
//! the opposite mark (keeping the old resume position), so device sync and
//! tracker history see the user's latest intent.
use super::*;

pub(super) enum UndoAction {
    /// Entries removed from the library, with their former positions.
    LibraryRemove { removed: Vec<(usize, LibraryEntry)> },
    /// Every episode a whole-title mark touched; download cleanup covers
    /// all of them, undo reverses only the changed ones.
    TitleWatched {
        series_id: String,
        watched: bool,
        marked: Vec<super::library::MarkedEpisode>,
    },
    /// Continue Watching hide keys and their values before the dismissal.
    ContinueRemove { prior: Vec<(String, Option<u64>)> },
    /// A watch queue entry and its former position.
    QueueRemove {
        index: usize,
        entry: super::watch_queue::Entry,
    },
    /// A scene bookmark, its title/episode key and former position.
    BookmarkRemove {
        key: String,
        index: usize,
        bookmark: super::bookmarks::Bookmark,
    },
}

pub(super) struct PendingUndo {
    serial: i32,
    action: UndoAction,
}

impl Bridge {
    /// Show the undo bar for `action`; any earlier offer is committed first.
    pub(super) fn offer_undo(&self, message: String, action: UndoAction) {
        self.commit_pending_undo();
        let serial = {
            let mut state = self.shared.lock().unwrap();
            state.undo_serial = state.undo_serial.wrapping_add(1).max(1);
            let serial = state.undo_serial;
            state.pending_undo = Some(PendingUndo { serial, action });
            serial
        };
        if let Some(app) = self.app() {
            app.set_undo_message(message.into());
            app.set_undo_serial(serial);
            app.set_undo_visible(true);
        }
    }

    /// The bar timed out (or was dismissed): commit that offer's deferred work.
    pub(super) fn undo_expired(&self, serial: i32) {
        let current = self
            .shared
            .lock()
            .unwrap()
            .pending_undo
            .as_ref()
            .is_some_and(|pending| pending.serial == serial);
        if current {
            self.commit_pending_undo();
        }
    }

    fn commit_pending_undo(&self) {
        let pending = self.shared.lock().unwrap().pending_undo.take();
        if let Some(PendingUndo {
            action:
                UndoAction::TitleWatched {
                    series_id,
                    watched: true,
                    marked,
                },
            ..
        }) = pending
        {
            let ids = marked.into_iter().map(|e| e.id).collect::<Vec<_>>();
            self.auto_delete_watched_downloads(&series_id, &ids);
        }
    }

    /// Undo pressed: reverse the pending action.
    pub(super) fn undo_pressed(&self, serial: i32) {
        let pending = {
            let mut state = self.shared.lock().unwrap();
            if !state
                .pending_undo
                .as_ref()
                .is_some_and(|pending| pending.serial == serial)
            {
                return;
            }
            state.pending_undo.take()
        };
        if let Some(app) = self.app() {
            app.set_undo_visible(false);
        }
        let Some(pending) = pending else { return };
        match pending.action {
            UndoAction::LibraryRemove { removed } => self.undo_library_remove(removed),
            UndoAction::TitleWatched {
                series_id,
                watched,
                marked,
            } => self.undo_title_watched(&series_id, watched, marked),
            UndoAction::ContinueRemove { prior } => self.undo_continue_remove(prior),
            UndoAction::QueueRemove { index, entry } => self.undo_queue_remove(index, entry),
            UndoAction::BookmarkRemove {
                key,
                index,
                bookmark,
            } => self.undo_bookmark_remove(&key, index, bookmark),
        }
    }

    fn undo_library_remove(&self, removed: Vec<(usize, LibraryEntry)>) {
        let Some(_reservation) = persistence::reserve(1) else {
            return;
        };
        let keys = removed
            .iter()
            .map(|(_, entry)| (entry.type_.clone(), entry.id.clone()))
            .collect::<Vec<_>>();
        {
            let mut state = self.shared.lock().unwrap();
            // Ascending former positions put each entry back where it was,
            // unless it was re-added meanwhile.
            for (index, entry) in removed {
                if state
                    .entries
                    .iter()
                    .any(|e| e.type_ == entry.type_ && e.id == entry.id)
                {
                    continue;
                }
                let at = index.min(state.entries.len());
                state.entries.insert(at, entry);
            }
        }
        super::list_services::retract_library_removals(&keys);
        if let Some(app) = self.app() {
            let open = self
                .shared
                .lock()
                .unwrap()
                .modal_item
                .as_ref()
                .map(|item| (item.type_.clone(), item.id.clone()));
            if open.is_some_and(|key| keys.contains(&key)) {
                app.set_in_library(true);
            }
        }
        self.persist_library();
        self.apply_library_to_ui();
    }

    fn undo_title_watched(
        &self,
        series_id: &str,
        watched: bool,
        marked: Vec<super::library::MarkedEpisode>,
    ) {
        let Some(_reservation) = persistence::reserve(1) else {
            return;
        };
        {
            let mut state = self.shared.lock().unwrap();
            for episode in marked.iter().filter(|e| e.changed) {
                let (episode_id, position) = (&episode.id, &episode.position);
                Self::set_episode_watched_locked(
                    &mut state.progress,
                    series_id,
                    episode_id,
                    !watched,
                );
                // Unwatch resets the position; an episode that was mid-way
                // before the mark gets its resume point back.
                if watched
                    && *position > 0.0
                    && let Some(progress) = state
                        .progress
                        .get_mut(&progress_map_key(series_id, episode_id))
                {
                    progress.position_secs = *position;
                }
            }
        }
        self.persist_and_refresh_progress();
    }

    fn undo_continue_remove(&self, prior: Vec<(String, Option<u64>)>) {
        let map = {
            let mut state = self.shared.lock().unwrap();
            for (key, value) in prior {
                match value {
                    Some(at) => {
                        state.continue_hidden.insert(key, at);
                    }
                    None => {
                        state.continue_hidden.remove(&key);
                    }
                }
            }
            state.continue_hidden.clone()
        };
        super::home::write_continue_hidden(&map);
        self.rebuild_continue_list();
        self.apply_home_to_ui();
    }
}
