//! Select mode in My Library: which titles are selected, and one status,
//! category, watched or remove change for all of them. Every change is one
//! save (which records each changed title for sync, like a single edit) and
//! one undo offer. The selection outlives category, filter and search
//! changes, so it is kept by title identity, never by grid position.
use super::library::{StatusChoice, set_entry_category, title_episode_ids};
use super::media_identity::TitleKey;
use super::undo::{LibraryMarks, LibraryMarksChange, UndoAction};
use super::*;
use slint::ModelRc;

thread_local! {
    // Main-thread, session-only state, like the Library's filter picks.
    static SELECTION: std::cell::RefCell<Selection> = std::cell::RefCell::default();
}

/// Categories in the sheet: on every selected title, on some, or on none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CategoryMark {
    None,
    Some,
    All,
}

#[derive(Clone)]
struct CategoryDraft {
    name: String,
    status: bool,
    before: CategoryMark,
    now: CategoryMark,
}

#[derive(Default)]
struct Selection {
    active: bool,
    keys: HashSet<TitleKey>,
    /// Where a Shift+click range starts: the last title picked on its own.
    anchor: Option<TitleKey>,
    /// Titles drawn on the swipe pages before and after the grid.
    pages: [Vec<TitleKey>; 2],
    categories: Vec<CategoryDraft>,
    /// Episode lists are being read for "Watched"; one change at a time.
    busy: bool,
    profile: Option<profiles::Context>,
}

impl Selection {
    fn start(&mut self) {
        if !self.active {
            self.active = true;
            self.profile = Some(profiles::capture());
        }
    }

    /// Leave select mode; the swipe pages stay as they are drawn.
    fn stop(&mut self) {
        let pages = std::mem::take(&mut self.pages);
        *self = Self {
            pages,
            ..Self::default()
        };
    }

    fn toggle(&mut self, key: TitleKey) {
        self.start();
        if !self.keys.remove(&key) {
            self.keys.insert(key.clone());
        }
        self.anchor = Some(key);
    }

    /// Add everything between the last picked title and `key`, as shown.
    fn extend_to(&mut self, shown: &[TitleKey], key: TitleKey) {
        self.start();
        let position = |key: &TitleKey| shown.iter().position(|shown| shown == key);
        let range = self
            .anchor
            .as_ref()
            .and_then(position)
            .zip(position(&key))
            .map(|(from, to)| from.min(to)..=from.max(to));
        match range {
            Some(range) => self.keys.extend(shown[range].iter().cloned()),
            None => {
                self.keys.insert(key.clone());
                self.anchor = Some(key);
            }
        }
    }

    fn flags(&self, shown: &[TitleKey]) -> Vec<bool> {
        shown.iter().map(|key| self.keys.contains(key)).collect()
    }

    /// Selected titles the current category or filter does not show.
    fn hidden(&self, shown: &[TitleKey]) -> usize {
        let shown = shown.iter().collect::<HashSet<_>>();
        self.keys.iter().filter(|key| !shown.contains(key)).count()
    }

    fn toggle_category(&mut self, name: &str) {
        let Some(index) = self.categories.iter().position(|row| row.name == name) else {
            return;
        };
        let on = self.categories[index].now != CategoryMark::All;
        if on && self.categories[index].status {
            // A title sits in one status at most.
            for row in self.categories.iter_mut().filter(|row| row.status) {
                row.now = CategoryMark::None;
            }
        }
        self.categories[index].now = if on {
            CategoryMark::All
        } else {
            CategoryMark::None
        };
    }
}

/// Edit the given titles and note what each one looked like before.
fn change_marks(
    entries: &mut [LibraryEntry],
    titles: &HashSet<TitleKey>,
    edit: impl Fn(&mut LibraryEntry),
) -> Vec<LibraryMarksChange> {
    entries
        .iter_mut()
        .filter(|entry| titles.contains(&(entry.type_.clone(), entry.id.clone())))
        .filter_map(|entry| {
            let before = LibraryMarks::of(entry);
            edit(entry);
            let after = LibraryMarks::of(entry);
            (before != after).then(|| LibraryMarksChange {
                type_: entry.type_.clone(),
                id: entry.id.clone(),
                before,
                after,
            })
        })
        .collect()
}

/// Put `flags` in `model`, touching only the rows that changed.
fn sync_flags(model: ModelRc<bool>, flags: Vec<bool>, replace: impl FnOnce(ModelRc<bool>)) {
    if model.row_count() != flags.len() {
        replace(Rc::new(VecModel::from(flags)).into());
        return;
    }
    for (index, flag) in flags.into_iter().enumerate() {
        if model.row_data(index) != Some(flag) {
            model.set_row_data(index, flag);
        }
    }
}

impl Bridge {
    /// The titles drawn on the pages either side of the grid while swiping.
    pub(super) fn remember_library_pages(&self, prev: Vec<TitleKey>, next: Vec<TitleKey>) {
        SELECTION.with_borrow_mut(|selection| selection.pages = [prev, next]);
        self.publish_library_selection();
    }

    /// Main thread, after every change of the shown cards or the selection:
    /// drop titles that left the library and repaint marks and counts.
    pub(super) fn publish_library_selection(&self) {
        let Some(app) = self.app() else { return };
        let ui = app.global::<crate::LibraryBridge>();
        let active = SELECTION.with_borrow_mut(|selection| {
            // A selection belongs to the profile it was made in.
            if selection
                .profile
                .as_ref()
                .is_some_and(|profile| !profiles::is_current(profile))
            {
                selection.stop();
            }
            selection.active
        });
        if !active {
            if ui.get_selecting() {
                ui.set_selecting(false);
                ui.set_selected_count(0);
                ui.set_selected_hidden(0);
                ui.set_can_select_all(false);
                ui.set_selected_flags(ModelRc::default());
                ui.set_selected_prev(ModelRc::default());
                ui.set_selected_next(ModelRc::default());
            }
            return;
        }
        let shown = {
            let state = self.shared.lock().unwrap();
            let saved = state
                .entries
                .iter()
                .map(|entry| (entry.type_.as_str(), entry.id.as_str()))
                .collect::<HashSet<_>>();
            SELECTION.with_borrow_mut(|selection| {
                selection
                    .keys
                    .retain(|(type_, id)| saved.contains(&(type_.as_str(), id.as_str())));
            });
            state.library_displayed.clone()
        };
        SELECTION.with_borrow(|selection| {
            let flags = selection.flags(&shown);
            ui.set_selected_count(selection.keys.len() as i32);
            ui.set_selected_hidden(selection.hidden(&shown) as i32);
            ui.set_can_select_all(flags.contains(&false));
            sync_flags(ui.get_selected_flags(), flags, |model| {
                ui.set_selected_flags(model)
            });
            let [prev, next] = &selection.pages;
            sync_flags(ui.get_selected_prev(), selection.flags(prev), |model| {
                ui.set_selected_prev(model)
            });
            sync_flags(ui.get_selected_next(), selection.flags(next), |model| {
                ui.set_selected_next(model)
            });
            ui.set_selecting(true);
        });
    }

    fn change_library_selection(&self, change: impl FnOnce(&mut Selection)) {
        SELECTION.with_borrow_mut(change);
        self.publish_library_selection();
    }

    fn displayed_library_key(&self, index: i32) -> Option<TitleKey> {
        let entry = self.current_library_entry(usize::try_from(index).ok()?)?;
        Some((entry.type_, entry.id))
    }

    /// Tap, Space or Ctrl+click: starts select mode when it is off.
    fn toggle_library_selection(&self, index: i32) {
        if let Some(key) = self.displayed_library_key(index) {
            self.change_library_selection(|selection| selection.toggle(key));
        }
    }

    /// Shift+click: everything from the last picked title to this one.
    fn extend_library_selection(&self, index: i32) {
        if let Some(key) = self.displayed_library_key(index) {
            let shown = self.shared.lock().unwrap().library_displayed.clone();
            self.change_library_selection(|selection| selection.extend_to(&shown, key));
        }
    }

    fn select_all_shown(&self) {
        let shown = self.shared.lock().unwrap().library_displayed.clone();
        self.change_library_selection(|selection| {
            selection.start();
            selection.keys.extend(shown);
        });
    }

    fn stop_library_selection(&self) {
        self.change_library_selection(Selection::stop);
    }

    /// The selected entries this profile may see, in library order.
    fn selected_library_entries(&self) -> Vec<LibraryEntry> {
        let keys = SELECTION.with_borrow(|selection| {
            if selection.busy {
                HashSet::new()
            } else {
                selection.keys.clone()
            }
        });
        if keys.is_empty() {
            return Vec::new();
        }
        let Ok(policy) =
            profile_policy::TitlePolicySnapshot::capture(&profiles::ProfileStore::capture())
        else {
            return Vec::new();
        };
        self.shared
            .lock()
            .unwrap()
            .entries
            .iter()
            .filter(|entry| {
                keys.contains(&(entry.type_.clone(), entry.id.clone()))
                    && policy.allows(&entry.type_, &entry.id)
            })
            .cloned()
            .collect()
    }

    fn set_library_selection_status(&self, code: i32) {
        let Some(choice) = StatusChoice::from_code(code) else {
            return;
        };
        let entries = self.selected_library_entries();
        let titles = entries
            .iter()
            .map(|entry| (entry.type_.clone(), entry.id.clone()))
            .collect();
        self.mark_selected_titles(
            &titles,
            |entry| {
                choice.apply(entry);
            },
            || text::titles_status_set(entries.len(), choice.label()),
        );
    }

    /// One save and one undo offer for a status or category edit, then out
    /// of select mode. Stays in it when the save queue cannot take the edit.
    fn mark_selected_titles(
        &self,
        titles: &HashSet<TitleKey>,
        edit: impl Fn(&mut LibraryEntry),
        message: impl FnOnce() -> String,
    ) {
        if titles.is_empty() {
            return;
        }
        let Some(_reservation) = persistence::reserve(1) else {
            return;
        };
        let changes = change_marks(&mut self.shared.lock().unwrap().entries, titles, edit);
        self.stop_library_selection();
        if changes.is_empty() {
            return;
        }
        self.offer_undo(message(), UndoAction::LibraryMarks { changes });
        self.persist_library();
        self.apply_library_to_ui();
        self.sync_modal_category_flags();
        self.request_progress_projection();
    }

    /// Mark every selected title watched. Episode lists are read on a worker;
    /// the marks then land in one go. A series without a cached list cannot
    /// be marked and is reported.
    fn mark_library_selection_watched(&self) {
        let entries = self.selected_library_entries();
        if entries.is_empty() {
            return;
        }
        SELECTION.with_borrow_mut(|selection| selection.busy = true);
        let bridge = self.clone();
        profiles::thread::spawn(move || {
            let mut titles = Vec::new();
            let mut no_list = 0;
            let mut unreleased = 0;
            for entry in entries {
                let episodes = read_episodes_cache_for(&entry.type_, &entry.id).unwrap_or_default();
                let ids = title_episode_ids(&entry.type_, &entry.id, true, &episodes);
                if !ids.is_empty() {
                    titles.push((entry.type_, entry.id, ids));
                } else if episodes.is_empty() {
                    no_list += 1;
                } else {
                    unreleased += 1;
                }
            }
            let _ = profiles::invoke_from_event_loop(move || {
                bridge.apply_titles_watched(titles, no_list, unreleased);
            });
        });
    }

    fn apply_titles_watched(
        &self,
        titles: Vec<(String, String, Vec<String>)>,
        no_list: usize,
        unreleased: usize,
    ) {
        SELECTION.with_borrow_mut(|selection| selection.busy = false);
        let Some(_reservation) = persistence::reserve(1) else {
            return;
        };
        let marked = {
            let mut state = self.shared.lock().unwrap();
            let saved = state
                .entries
                .iter()
                .map(|entry| (entry.type_.clone(), entry.id.clone()))
                .collect::<HashSet<_>>();
            titles
                .into_iter()
                .filter_map(|(type_, id, episodes)| {
                    let key = (type_, id);
                    saved.contains(&key).then(|| {
                        let marked =
                            Self::mark_episodes_locked(&mut state.progress, &key.1, episodes, true);
                        (key.1, marked)
                    })
                })
                .collect::<Vec<_>>()
        };
        self.stop_library_selection();
        if !marked.is_empty() {
            // Download cleanup waits for the offer to close (undo.rs).
            self.offer_undo(
                text::titles_marked_watched(marked.len()),
                UndoAction::TitlesWatched {
                    watched: true,
                    titles: marked,
                },
            );
            self.persist_and_refresh_progress();
        }
        if let Some(app) = self.app() {
            app.set_library_notice(text::titles_not_marked(no_list, unreleased).into());
        }
    }

    fn remove_library_selection(&self) {
        if profile_policy::restricted() && !self.require_profile_management() {
            return;
        }
        let titles = self
            .selected_library_entries()
            .into_iter()
            .map(|entry| (entry.type_, entry.id))
            .collect::<Vec<_>>();
        if !titles.is_empty() && self.remove_library_titles(&titles, text::titles_removed) {
            self.stop_library_selection();
        }
    }

    /// Prepare the category sheet: each category's share of the selection.
    fn open_selection_categories(&self) {
        let groups = self.library_display_groups();
        let members = self
            .selected_library_entries()
            .iter()
            .map(|entry| groups.members(&entry.type_, &entry.id))
            .collect::<Vec<_>>();
        let categories = {
            let state = self.shared.lock().unwrap();
            let saved = state
                .entries
                .iter()
                .map(|entry| ((&entry.type_, &entry.id), &entry.categories))
                .collect::<HashMap<_, _>>();
            let statuses = nova_config::active_status_set();
            state
                .cache_settings
                .categories
                .iter()
                .map(|name| {
                    let having = members
                        .iter()
                        .filter(|members| {
                            members.iter().any(|(type_, id)| {
                                saved
                                    .get(&(type_, id))
                                    .is_some_and(|categories| categories.contains(name))
                            })
                        })
                        .count();
                    let mark = match having {
                        0 => CategoryMark::None,
                        all if all == members.len() => CategoryMark::All,
                        _ => CategoryMark::Some,
                    };
                    CategoryDraft {
                        name: name.clone(),
                        status: statuses.contains(name),
                        before: mark,
                        now: mark,
                    }
                })
                .collect()
        };
        SELECTION.with_borrow_mut(|selection| selection.categories = categories);
        self.publish_selection_categories();
    }

    fn publish_selection_categories(&self) {
        let Some(app) = self.app() else { return };
        let ui = app.global::<crate::LibraryBridge>();
        SELECTION.with_borrow(|selection| {
            let marks = |mark: CategoryMark| {
                selection
                    .categories
                    .iter()
                    .map(|row| row.now == mark)
                    .collect::<Vec<_>>()
            };
            sync_flags(
                ui.get_selection_category_flags(),
                marks(CategoryMark::All),
                |model| ui.set_selection_category_flags(model),
            );
            sync_flags(
                ui.get_selection_category_mixed(),
                marks(CategoryMark::Some),
                |model| ui.set_selection_category_mixed(model),
            );
        });
    }

    /// Apply the category sheet to every selected title and its duplicates.
    fn apply_selection_categories(&self) {
        let changed = SELECTION.with_borrow(|selection| {
            selection
                .categories
                .iter()
                .filter(|row| row.now != row.before)
                .map(|row| (row.name.clone(), row.now == CategoryMark::All))
                .collect::<Vec<_>>()
        });
        if changed.is_empty() {
            return;
        }
        let selected = self.selected_library_entries();
        let groups = self.library_display_groups();
        let titles = selected
            .iter()
            .flat_map(|entry| groups.members(&entry.type_, &entry.id))
            .collect();
        self.mark_selected_titles(
            &titles,
            |entry| {
                // Removals first: a new status replaces the old one.
                for on in [false, true] {
                    for (name, _) in changed.iter().filter(|(_, wanted)| *wanted == on) {
                        set_entry_category(entry, name, on);
                    }
                }
            },
            || text::titles_categories_set(selected.len(), &changed),
        );
    }
}

/// Connect the Library page's select mode.
pub(super) fn setup_library_selection(app: &AppWindow, bridge: &Bridge) {
    let ui = app.global::<crate::LibraryBridge>();
    let b = bridge.clone();
    ui.on_select_toggle(move |index| b.toggle_library_selection(index));
    let b = bridge.clone();
    ui.on_select_range(move |index| b.extend_library_selection(index));
    let b = bridge.clone();
    ui.on_select_all(move || b.select_all_shown());
    let b = bridge.clone();
    ui.on_select_stop(move || b.stop_library_selection());
    let b = bridge.clone();
    ui.on_selection_status(move |code| b.set_library_selection_status(code));
    let b = bridge.clone();
    ui.on_selection_watched(move || b.mark_library_selection_watched());
    let b = bridge.clone();
    ui.on_selection_remove(move || b.remove_library_selection());
    let b = bridge.clone();
    ui.on_selection_categories_open(move || b.open_selection_categories());
    let b = bridge.clone();
    ui.on_selection_category_toggled(move |name| {
        SELECTION.with_borrow_mut(|selection| selection.toggle_category(&name));
        b.publish_selection_categories();
    });
    let b = bridge.clone();
    ui.on_selection_categories_apply(move || b.apply_selection_categories());
}

#[cfg(test)]
#[path = "library_select_tests.rs"]
pub(super) mod tests;
