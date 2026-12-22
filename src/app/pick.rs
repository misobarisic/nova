//! Pick for me: one random library title that fits a type, a longest running
//! time and a genre. Offline and local: the facts come from the saved library
//! and cached metadata, are read once per sheet on a worker, and a title is
//! not shown again until every fitting one has been.
use super::media_identity::TitleKey;
use super::*;
use nova_config::{SmartCollection, SmartMediaType, SmartWatchState};
use slint::ModelRc;

thread_local! {
    // Main-thread state of the open sheet; its title list goes on close.
    static SESSION: std::cell::RefCell<Session> = std::cell::RefCell::default();
}

/// The longest running times offered, in minutes; the first is any length.
const LENGTHS: [Option<u32>; 3] = [None, Some(90), Some(120)];

/// What a pick needs to know of a library title.
#[derive(Clone, Debug, PartialEq)]
struct Candidate {
    key: TitleKey,
    name: String,
    genres: Vec<String>,
    poster_url: String,
    /// A movie's length, or a series' usual episode length.
    minutes: Option<u32>,
    finished: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Filters {
    media_type: SmartMediaType,
    /// Titles exactly this long still fit.
    longest: Option<u32>,
    genre: String,
    unfinished: bool,
}

impl Filters {
    /// The same matching as smart collections.
    fn rule(&self) -> SmartCollection {
        SmartCollection {
            media_type: self.media_type,
            watch_state: if self.unfinished {
                SmartWatchState::Unwatched
            } else {
                SmartWatchState::Any
            },
            genre: self.genre.clone(),
            // A smart collection's limit is exclusive.
            max_runtime_minutes: self.longest.map(|minutes| minutes + 1),
            ..SmartCollection::default()
        }
    }
}

#[derive(Default)]
struct Session {
    titles: Vec<Candidate>,
    filters: Filters,
    shown: HashSet<TitleKey>,
    current: Option<TitleKey>,
    /// Only the latest opening may deliver its titles.
    serial: u64,
}

impl Session {
    fn fitting(&self) -> Vec<&Candidate> {
        let rule = self.filters.rule();
        self.titles
            .iter()
            .filter(|title| {
                rule.matches(&title.key.0, title.finished, &title.genres, title.minutes)
            })
            .collect()
    }

    /// Titles left out only because their length is not known.
    fn unknown_length(&self) -> usize {
        if self.filters.longest.is_none() {
            return 0;
        }
        let rule = SmartCollection {
            max_runtime_minutes: None,
            ..self.filters.rule()
        };
        self.titles
            .iter()
            .filter(|title| {
                title.minutes.is_none()
                    && rule.matches(&title.key.0, title.finished, &title.genres, None)
            })
            .count()
    }

    /// New filters start over.
    fn filter(&mut self, filters: Filters, random: u64) {
        self.filters = filters;
        self.shown.clear();
        self.current = None;
        self.next(random);
    }

    /// Go to a title not shown yet; once all were, start again with any
    /// other than the one on screen.
    fn next(&mut self, random: u64) {
        let fitting = self
            .fitting()
            .into_iter()
            .map(|title| title.key.clone())
            .collect::<Vec<_>>();
        let mut open = fitting
            .iter()
            .filter(|key| !self.shown.contains(key))
            .collect::<Vec<_>>();
        if open.is_empty() {
            self.shown.clear();
            open = fitting
                .iter()
                .filter(|key| fitting.len() == 1 || self.current.as_ref() != Some(key))
                .collect();
        }
        self.current =
            (!open.is_empty()).then(|| open[(random % open.len() as u64) as usize].clone());
        self.shown.extend(self.current.clone());
    }

    fn picked(&self) -> Option<&Candidate> {
        let current = self.current.as_ref()?;
        self.titles.iter().find(|title| title.key == *current)
    }
}

/// Every genre in the library once, by name.
fn genres(titles: &[Candidate]) -> Vec<String> {
    let mut genres = titles
        .iter()
        .flat_map(|title| &title.genres)
        .map(|genre| genre.trim().to_owned())
        .filter(|genre| !genre.is_empty())
        .collect::<Vec<_>>();
    genres.sort_by_key(|genre| genre.to_lowercase());
    genres.dedup_by_key(|genre| genre.to_lowercase());
    genres
}

/// Read what a pick needs for each title this profile may open. Duplicates of
/// one title count once, as in the grid.
fn candidates(
    data: &Shared,
    groups: &super::library::LibraryDisplayGroups,
    allowed: impl Fn(&str, &str) -> bool,
    load: impl Fn(&str, &str) -> (Vec<Video>, Option<MetaHeader>),
) -> Vec<Candidate> {
    let today = today_days();
    data.entries
        .iter()
        .filter(|entry| {
            allowed(&entry.type_, &entry.id) && groups.is_representative(&entry.type_, &entry.id)
        })
        .map(|entry| {
            let (episodes, header) = load(&entry.type_, &entry.id);
            let (genres, minutes) = super::smart_collections::title_facts(entry, header.as_ref());
            Candidate {
                key: (entry.type_.clone(), entry.id.clone()),
                name: entry.name.clone(),
                genres: genres.to_vec(),
                poster_url: entry.poster_url.clone(),
                minutes,
                finished: entry.watch_status == WatchStatus::Completed
                    || library_title_completed(
                        &entry.type_,
                        &entry.id,
                        &episodes,
                        &data.progress,
                        today,
                    ),
            }
        })
        .collect()
}

fn random() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::hash::RandomState::new().build_hasher().finish()
}

impl Bridge {
    fn open_pick_sheet(&self) {
        let Some(app) = self.app() else { return };
        let ui = app.global::<crate::LibraryBridge>();
        let serial = SESSION.with_borrow_mut(|session| {
            *session = Session {
                serial: session.serial + 1,
                ..Session::default()
            };
            session.serial
        });
        ui.set_pick_type(0);
        ui.set_pick_length(0);
        ui.set_pick_genre(0);
        ui.set_pick_unfinished(true);
        ui.set_pick_genres(ModelRc::default());
        ui.set_pick_loading(true);
        ui.set_pick_found(false);
        ui.set_pick_count(0);
        ui.set_pick_unknown(0);
        ui.set_pick_open(true);
        // Built before the worker starts: grouping belongs to this thread.
        let groups = self.library_display_groups();
        let bridge = self.clone();
        let context = profiles::capture();
        profiles::thread::spawn(move || {
            // Any library change only ages the list; Open checks again.
            let current = || profiles::is_current(&context);
            let policy =
                profile_policy::TitlePolicySnapshot::capture(&profiles::ProfileStore::capture());
            let titles = match (
                super::progress_projection::snapshot(&bridge, current),
                policy,
            ) {
                (Some(data), Ok(policy)) => candidates(
                    &data,
                    &groups,
                    |type_, id| policy.allows(type_, id),
                    |type_, id| {
                        (
                            read_episodes_cache_for(type_, id).unwrap_or_default(),
                            read_meta_header_for(type_, id),
                        )
                    },
                ),
                _ => Vec::new(),
            };
            let _ = profiles::invoke_from_event_loop(move || {
                let latest = SESSION.with_borrow_mut(|session| {
                    let latest = session.serial == serial;
                    if latest {
                        session.titles = titles;
                    }
                    latest
                });
                if latest {
                    bridge.pick_titles_ready();
                }
            });
        });
    }

    fn pick_titles_ready(&self) {
        let Some(app) = self.app() else { return };
        let ui = app.global::<crate::LibraryBridge>();
        let genres = SESSION.with_borrow(|session| genres(&session.titles));
        ui.set_pick_genres(
            Rc::new(VecModel::from(
                std::iter::once(text::tr("Any genre").into())
                    .chain(genres.into_iter().map(SharedString::from))
                    .collect::<Vec<SharedString>>(),
            ))
            .into(),
        );
        ui.set_pick_loading(false);
        self.pick_filters_changed();
    }

    fn pick_filters_changed(&self) {
        let Some(app) = self.app() else { return };
        let ui = app.global::<crate::LibraryBridge>();
        if ui.get_pick_loading() {
            return;
        }
        let row = |index: i32| usize::try_from(index).unwrap_or_default();
        let filters = Filters {
            media_type: SmartMediaType::from_index(ui.get_pick_type()),
            longest: LENGTHS.get(row(ui.get_pick_length())).copied().flatten(),
            // Row 0 is any genre.
            genre: match row(ui.get_pick_genre()) {
                0 => String::new(),
                index => ui
                    .get_pick_genres()
                    .row_data(index)
                    .unwrap_or_default()
                    .into(),
            },
            unfinished: ui.get_pick_unfinished(),
        };
        SESSION.with_borrow_mut(|session| session.filter(filters, random()));
        self.publish_pick();
    }

    fn pick_another(&self) {
        SESSION.with_borrow_mut(|session| session.next(random()));
        self.publish_pick();
    }

    fn publish_pick(&self) {
        let Some(app) = self.app() else { return };
        let ui = app.global::<crate::LibraryBridge>();
        let (picked, count, unknown) = SESSION.with_borrow(|session| {
            (
                session.picked().cloned(),
                session.fitting().len(),
                session.unknown_length(),
            )
        });
        ui.set_pick_count(count as i32);
        ui.set_pick_unknown(unknown as i32);
        ui.set_pick_found(picked.is_some());
        let Some(picked) = picked else { return };
        ui.set_pick_title(picked.name.into());
        ui.set_pick_facts(text::pick_facts(picked.key.0 == "movie", picked.minutes).into());
        ui.set_pick_genre_line(
            picked
                .genres
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
                .into(),
        );
        let url = picked.poster_url;
        ui.set_pick_poster_url(url.as_str().into());
        // The grid may already hold this poster; otherwise it comes through
        // the shared image cache.
        let shown = app
            .get_library()
            .iter()
            .find(|card| card.is_loaded && card.poster_path.as_str() == url && !url.is_empty())
            .map(|card| card.poster)
            .or_else(|| {
                decoded_cache_get(&image_cache_key(
                    &url,
                    ImageUse::Fixed(Some(DISPLAY_POSTER_SIDE)),
                ))
                .map(Image::from_rgba8)
            });
        ui.set_pick_has_poster(shown.is_some());
        ui.set_pick_poster(shown.unwrap_or_default());
        if ui.get_pick_has_poster() || url.is_empty() {
            return;
        }
        let weak = app.as_weak();
        net::fetch_image(url.clone(), Some(DISPLAY_POSTER_SIDE), move |pixels| {
            let Some(pixels) = pixels else { return };
            let _ = profiles::invoke_from_event_loop(move || {
                let Some(app) = weak.upgrade() else { return };
                let ui = app.global::<crate::LibraryBridge>();
                // Another title may be on screen by now.
                if ui.get_pick_poster_url().as_str() == url {
                    ui.set_pick_poster(Image::from_rgba8(pixels));
                    ui.set_pick_has_poster(true);
                }
            });
        });
    }

    fn open_picked_title(&self) {
        let key = SESSION.with_borrow(|session| session.current.clone());
        let entry = key.and_then(|(type_, id)| {
            self.shared
                .lock()
                .unwrap()
                .entries
                .iter()
                .find(|entry| entry.type_ == type_ && entry.id == id)
                .cloned()
        });
        self.close_pick_sheet();
        // Checks the profile's allowed titles once more.
        if let Some(entry) = entry {
            self.open_library_entry(entry);
        }
    }

    fn close_pick_sheet(&self) {
        SESSION.with_borrow_mut(|session| {
            *session = Session {
                serial: session.serial + 1,
                ..Session::default()
            };
        });
        if let Some(app) = self.app() {
            app.global::<crate::LibraryBridge>().set_pick_open(false);
        }
    }
}

/// Connect the Library page's Pick for me sheet.
pub(super) fn setup_pick(app: &AppWindow, bridge: &Bridge) {
    let ui = app.global::<crate::LibraryBridge>();
    let b = bridge.clone();
    ui.on_pick_start(move || b.open_pick_sheet());
    let b = bridge.clone();
    ui.on_pick_changed(move || b.pick_filters_changed());
    let b = bridge.clone();
    ui.on_pick_another(move || b.pick_another());
    let b = bridge.clone();
    ui.on_pick_open_title(move || b.open_picked_title());
    let b = bridge.clone();
    ui.on_pick_close(move || b.close_pick_sheet());
}

#[cfg(test)]
#[path = "pick_tests.rs"]
mod tests;
