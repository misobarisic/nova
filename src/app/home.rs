//! Home page: featured catalogs, Continue Watching, Watch history, and Upcoming.
use super::*;

mod catalog_rows;
mod episode_rows;
mod progress_rows;
mod showcase;
mod upcoming;

pub(super) use catalog_rows::parse_home_showcase_catalog;
use catalog_rows::*;
pub(super) use episode_rows::clear_home_continue_hidden;
use episode_rows::*;
pub(crate) use episode_rows::{
    NEW_EPISODES_HIDDEN_KEY, continue_resume_id, read_continue_hidden, write_continue_hidden,
};
#[cfg(test)]
pub(super) use progress_rows::prepare_progress_home;
pub(super) use progress_rows::{PreparedProgressHome, prepare_progress_home_with_policy};
pub(super) use showcase::HomeShowcaseCache;
use showcase::*;
use upcoming::*;
pub(super) use upcoming::{
    cal_cells, civil_from_days, days_from_civil, month_first, next_upcoming_episode,
    weekday_monday0,
};

const HOME_SHOWCASE_PER_CATALOG: usize = 5;
const HOME_RAW_CANDIDATES_PER_CATALOG: usize = 120;
const HOME_SHOWCASE_CACHE_KEY: &str = "home:showcase:v1";
const HOME_CATALOG_ROWS_PER_CATALOG: usize = 20;
const HOME_CATALOG_ROWS_CACHE_KEY: &str = "home:catalog-rows:v1";
const HOME_SHOWCASE_RETRY_DELAY: Duration = Duration::from_secs(30);
pub(super) type HomeShowcaseBatch = (HomeCatalogSource, Option<Vec<MetaPreview>>);

fn home_grouping_key(source: &HomeCatalogSource) -> nova_config::CatalogGroupingKey {
    nova_config::CatalogGroupingKey {
        addon_url: source.addon_url.clone(),
        type_: source.type_.clone(),
        catalog_id: source.catalog_id.clone(),
        surface: nova_config::CatalogSurface::Home,
    }
}

pub(super) fn catalog_grouping_context_sources(
    state: &Shared,
    key: &nova_config::CatalogGroupingKey,
    fingerprint: &str,
) -> Vec<HomeCatalogSource> {
    let mut seen = HashSet::new();
    [
        &state.catalog_grouping.home_featured_raw,
        &state.catalog_grouping.home_rows_raw,
    ]
    .into_iter()
    .flatten()
    .flat_map(|cache| &cache.catalogs)
    .filter(|catalog| {
        home_grouping_key(&catalog.source) == *key
            && catalog_grouping::raw_fingerprint(&catalog.previews) == fingerprint
            && seen.insert(catalog.source.clone())
    })
    .map(|catalog| catalog.source.clone())
    .collect()
}

pub(super) fn catalog_grouping_sources_selected(
    state: &Shared,
    key: &nova_config::CatalogGroupingKey,
    sources: &[HomeCatalogSource],
) -> bool {
    let selected = home_showcase_sources(state)
        .into_iter()
        .chain(home_catalog_row_sources(state));
    selected.into_iter().any(|source| {
        home_grouping_key(&source) == *key && (sources.is_empty() || sources.contains(&source))
    })
}

#[derive(Clone)]
struct HomeLibraryIdentity {
    index: usize,
    type_: String,
    id: String,
}

// Share transport and response collection, while each Home surface retains
// its own generation checks, cache limits and publication policy.
impl Bridge {
    /// TV Home: add the featured slide (`kind` 0) or a catalog card (`kind` 1,
    /// flat index into the catalog rows) to the library without opening
    /// Detail.
    pub(super) fn home_add_to_library(&self, kind: i32, index: i32) {
        let preview = {
            let state = self.shared.lock().unwrap();
            if kind == 0 {
                state.home_showcase_displayed.clone()
            } else {
                usize::try_from(index)
                    .ok()
                    .and_then(|index| state.home_catalog_row_items.get(index).cloned())
            }
        };
        if let Some(preview) = preview {
            self.add_preview_to_library(&preview);
            self.refresh_home_watch_action();
        }
    }

    pub(super) fn refresh_home_watch_action(&self) {
        let preview = self.shared.lock().unwrap().home_showcase_displayed.clone();
        // The TV hero's "+" turns into ✓ once the slide's title is saved.
        let in_library = preview
            .as_ref()
            .is_some_and(|preview| self.library_contains(&preview.type_, &preview.id));
        if let Some(app) = self.app() {
            app.global::<crate::HomeBridge>()
                .set_featured_in_library(in_library);
        }
        let label = if let Some(preview) = preview {
            let videos = if preview.type_ == "movie" {
                None
            } else {
                read_episodes_cache_for(&preview.type_, &preview.id)
            };
            let state = self.shared.lock().unwrap();
            watch_action_label(&preview.id, videos.as_deref(), &state.progress)
        } else {
            text::tr("Start").into()
        };
        if let Some(app) = self.app() {
            app.set_home_featured_watch_label(label.into());
        }
    }

    pub(super) fn home_catalog_card_picked(&self, index: usize) {
        let (preview, addon_count) = {
            let state = self.shared.lock().unwrap();
            (
                state.home_catalog_row_items.get(index).cloned(),
                state.home_catalog_row_items.len(),
            )
        };
        if let Some(preview) = preview {
            self.open_preview(preview, 0, false, None, false);
        } else if index >= addon_count {
            self.watch_history_picked(index - addon_count);
        }
    }

    /// Push the current Continue Watching, New episodes and Upcoming rows to Home,
    /// plus the Upcoming calendar models (healed first, so a rebuild that
    /// moved air dates never leaves the calendar on a dead month/day).
    pub(super) fn apply_home_to_ui(&self) {
        self.refresh_home_watch_action();
        if let Some(app) = self.app() {
            app.set_home_continue(Rc::new(VecModel::from(self.current_continue_rows())).into());
            app.set_home_upcoming(Rc::new(VecModel::from(self.current_upcoming_rows())).into());
            app.set_home_new_episodes(
                Rc::new(VecModel::from(self.current_new_episode_rows())).into(),
            );
            let settings = self.shared.lock().unwrap().cache_settings.clone();
            if (app.get_home_view() == 1
                && !settings.home_row_enabled(&HomeRowSource::ContinueWatching))
                || (app.get_home_view() == 2
                    && !settings.home_row_enabled(&HomeRowSource::Upcoming))
                || (app.get_home_view() == -3
                    && !settings.home_row_enabled(&HomeRowSource::NewEpisodes))
            {
                app.set_home_view(0);
            }
        }
        self.apply_upcoming_cal_to_ui();
        self.refresh_home_history_models();
        self.ensure_home_catalog_rows_loaded();
        self.ensure_recommendations_loaded();
    }

    /// Republish local history immediately; addon results remain cached and
    /// their refresh cadence is independent of playback and sync application.
    pub(super) fn refresh_home_history_models(&self) {
        let groups = self.shared.lock().unwrap().home_catalog_row_groups.clone();
        self.install_home_catalog_rows(groups);
    }

    /// TV Home's Hold OK "Mark as watched" on a catalog card, which need
    /// not be saved. A series whose episode list was never fetched cannot
    /// be marked blind: open it instead, so Detail loads the episodes and
    /// its own watched actions apply.
    pub(super) fn home_mark_title_watched(&self, type_: &str, id: &str) {
        if type_.is_empty() || id.is_empty() {
            return;
        }
        // A watched mark on a cached episode list offers undo (download
        // cleanup then waits for the offer, as on Library).
        match self.mark_title_watched_change(type_, id, true) {
            None => return,
            Some(Some(marked)) => {
                let title = self.home_title_name(type_, id);
                self.offer_undo(
                    text::undo_title_watched(&title, true),
                    super::undo::UndoAction::TitlesWatched {
                        watched: true,
                        titles: vec![(id.to_owned(), marked)],
                    },
                );
                return;
            }
            Some(None) => {}
        }
        let preview = self
            .shared
            .lock()
            .unwrap()
            .home_catalog_row_items
            .iter()
            .find(|preview| preview.type_ == type_ && preview.id == id)
            .cloned();
        if let Some(preview) = preview {
            self.open_preview(preview, 0, false, None, false);
        }
    }

    /// A display name for a Home card's title: its catalog preview, else the
    /// saved library entry.
    fn home_title_name(&self, type_: &str, id: &str) -> String {
        let state = self.shared.lock().unwrap();
        state
            .home_catalog_row_items
            .iter()
            .find(|preview| preview.type_ == type_ && preview.id == id)
            .map(|preview| preview.title())
            .or_else(|| {
                state
                    .entries
                    .iter()
                    .find(|e| e.type_ == type_ && e.id == id)
                    .map(|e| e.name.clone())
            })
            .unwrap_or_default()
    }

    pub(super) fn refresh_prepared_home_history_models(&self) {
        let groups = self.shared.lock().unwrap().home_catalog_row_groups.clone();
        self.install_prepared_home_catalog_rows(groups);
    }

    /// Refresh language-dependent Home row text without replacing poster
    /// images or disturbing the carousel models when their shape is unchanged.
    pub(super) fn refresh_home_language_text(&self) {
        self.refresh_home_watch_action();
        let Some(app) = self.app() else { return };

        for new in [false, true] {
            let rows = self.current_episode_home_rows(new);
            let model = if new {
                app.get_home_new_episodes()
            } else {
                app.get_home_continue()
            };
            if model.row_count() == rows.len() {
                for (index, fresh) in rows.into_iter().enumerate() {
                    if let Some(mut current) = model.row_data(index)
                        && (current.subtitle != fresh.subtitle
                            || current.remaining != fresh.remaining)
                    {
                        current.subtitle = fresh.subtitle;
                        current.episode_title = fresh.episode_title;
                        current.remaining = fresh.remaining;
                        model.set_row_data(index, current);
                    }
                }
            } else if new {
                app.set_home_new_episodes(Rc::new(VecModel::from(rows)).into());
            } else {
                app.set_home_continue(Rc::new(VecModel::from(rows)).into());
            }
        }

        let upcoming_rows = self.current_upcoming_rows();
        let upcoming_model = app.get_home_upcoming();
        if upcoming_model.row_count() == upcoming_rows.len() {
            for (index, fresh) in upcoming_rows.into_iter().enumerate() {
                if let Some(mut current) = upcoming_model.row_data(index)
                    && (current.subtitle != fresh.subtitle || current.date != fresh.date)
                {
                    current.subtitle = fresh.subtitle;
                    current.date = fresh.date;
                    current.episode_title = fresh.episode_title;
                    upcoming_model.set_row_data(index, current);
                }
            }
        } else {
            app.set_home_upcoming(Rc::new(VecModel::from(upcoming_rows)).into());
        }

        let day = app.get_home_cal_epoch();
        let day_rows = if day >= 0 {
            self.current_upcoming_day_rows(day as i64)
        } else {
            Vec::new()
        };
        let day_model = app.get_home_cal_day();
        if day_model.row_count() == day_rows.len() {
            for (index, fresh) in day_rows.into_iter().enumerate() {
                if let Some(mut current) = day_model.row_data(index)
                    && (current.subtitle != fresh.subtitle || current.date != fresh.date)
                {
                    current.subtitle = fresh.subtitle;
                    current.date = fresh.date;
                    current.episode_title = fresh.episode_title;
                    day_model.set_row_data(index, current);
                }
            }
        } else {
            app.set_home_cal_day(Rc::new(VecModel::from(day_rows)).into());
        }

        let first = {
            let state = self.shared.lock().unwrap();
            if state.upcoming_cal.first == 0 {
                month_first(today_days())
            } else {
                state.upcoming_cal.first
            }
        };
        let (year, month, _) = civil_from_days(first);
        app.set_home_cal_title(SharedString::from(text::cal_month_title(month, year)));
        self.refresh_home_history_models();
    }

    pub(super) fn show_discover_page(&self) {
        if let Some(app) = self.app() {
            app.set_show_about(false);
            app.set_show_home(false);
            app.set_show_library(false);
            app.set_show_settings(false);
        }
        self.poster_intake.focus(poster_intake::Foreground::Catalog);
        self.refresh_poster_intake();
    }

    /// Main thread: show the Home landing page (Continue Watching).
    pub(super) fn show_home_page(&self) {
        if let Some(app) = self.app() {
            app.set_show_about(false);
            app.set_show_home(true);
            app.set_show_library(false);
            app.set_show_settings(false);
            // Tapping Home always lands on the carousels, not a remembered
            // "see all" subpage.
            app.set_home_view(0);
        }
        self.poster_intake.focus(poster_intake::Foreground::Home);
        // Keep the same-profile models on screen while the guarded worker
        // joins history/metadata. Route feedback must not wait on cache scans.
        self.request_progress_projection();
        self.ensure_home_showcase_loaded();
        self.ensure_home_catalog_rows_loaded();
        self.refresh_poster_intake();
        self.refresh_saved_episode_metadata();
    }
}

/// Use an episode thumbnail when enabled and available, otherwise the series poster.
/// The selected URL travels with the model so late image loads cannot replace
/// a card whose episode changed while the same series stayed in its slot.
fn home_card_art_url(poster_url: &str, video: Option<&Video>, episode_artwork: bool) -> String {
    video
        .filter(|_| episode_artwork)
        .and_then(|v| v.thumbnail.as_deref())
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .unwrap_or(poster_url.trim())
        .to_string()
}

/// Whether Home lays out the TV interface, which keeps its poster cards
/// whatever the card shape setting says.
static HOME_TV_LAYOUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn set_home_tv_layout(tv: bool) {
    HOME_TV_LAYOUT.store(tv, std::sync::atomic::Ordering::Relaxed);
}

/// Episode-rail art for the chosen card shape: the episode thumbnail when
/// enabled and allowed, then — for landscape cards — the series backdrop,
/// then the poster. Portrait cards keep `home_card_art_url` exactly.
fn home_shaped_art_url(
    poster_url: &str,
    background_url: &str,
    video: Option<&Video>,
    episode_artwork: bool,
    landscape: bool,
) -> String {
    let landscape = landscape && !HOME_TV_LAYOUT.load(std::sync::atomic::Ordering::Relaxed);
    home_wide_art_url(
        poster_url,
        background_url,
        video,
        episode_artwork,
        landscape,
    )
}

fn home_wide_art_url(
    poster_url: &str,
    background_url: &str,
    video: Option<&Video>,
    episode_artwork: bool,
    wide: bool,
) -> String {
    let poster = home_card_art_url(poster_url, video, episode_artwork);
    let background = background_url.trim();
    if wide && poster == poster_url.trim() && !background.is_empty() {
        background.to_string()
    } else {
        poster
    }
}

fn home_card_image(url: &str, fallback: &str) -> (Image, bool) {
    decoded_cache_get(&image_cache_key(
        url,
        ImageUse::Fixed(Some(DISPLAY_POSTER_SIDE)),
    ))
    .or_else(|| {
        decoded_cache_get(&image_cache_key(
            fallback,
            ImageUse::Fixed(Some(DISPLAY_POSTER_SIDE)),
        ))
    })
    .map(|buf| (Image::from_rgba8(buf), true))
    .unwrap_or_else(|| (Image::default(), false))
}

fn home_catalog_scroll_key(source: &HomeRowSource) -> SharedString {
    serde_json::to_string(&(profiles::current_id(), source))
        .expect("Home row scroll identity")
        .into()
}

/// Home's own caches (catalog rows, showcase), written off the UI thread.
/// `write_json` first waits for every queued commit and its local sync (the
/// persistence barrier) and then commits; Home stored up to 120 previews per
/// catalog that way on the UI thread. One writer keeps the order; the newest
/// value per profile and key waits here, and reads see it before storage.
struct HomeCacheWrites {
    pending: std::collections::VecDeque<HomeCacheWrite>,
    next: u64,
    running: bool,
}

type HomeCacheWrite = (u64, profiles::Context, &'static str, HomeShowcaseCache);

static HOME_CACHE_WRITES: std::sync::Mutex<HomeCacheWrites> =
    std::sync::Mutex::new(HomeCacheWrites {
        pending: std::collections::VecDeque::new(),
        next: 0,
        running: false,
    });

fn same_profile(a: &profiles::Context, b: &profiles::Context) -> bool {
    a.id == b.id && a.epoch == b.epoch
}

fn read_home_cache(key: &'static str) -> HomeShowcaseCache {
    let context = profiles::capture();
    let pending = HOME_CACHE_WRITES
        .lock()
        .unwrap()
        .pending
        .iter()
        .rev()
        .find(|(_, owner, pending, _)| *pending == key && same_profile(owner, &context))
        .map(|(.., value)| value.clone());
    pending.unwrap_or_else(|| read_json::<HomeShowcaseCache>(key).unwrap_or_default())
}

fn write_home_cache(key: &'static str, value: HomeShowcaseCache) {
    if cfg!(test) {
        write_json(key, &value);
        return;
    }
    let context = profiles::capture();
    let mut writes = HOME_CACHE_WRITES.lock().unwrap();
    writes.next += 1;
    let sequence = writes.next;
    match writes
        .pending
        .iter_mut()
        .find(|(_, owner, pending, _)| *pending == key && same_profile(owner, &context))
    {
        Some(entry) => {
            entry.0 = sequence;
            entry.3 = value;
        }
        None => writes.pending.push_back((sequence, context, key, value)),
    }
    if std::mem::replace(&mut writes.running, true) {
        return;
    }
    drop(writes);
    if std::thread::Builder::new()
        .name("nova-home-cache".into())
        .spawn(write_home_caches)
        .is_err()
    {
        write_home_caches();
    }
}

fn write_home_caches() {
    loop {
        let front = {
            let mut writes = HOME_CACHE_WRITES.lock().unwrap();
            let front = writes.pending.front().cloned();
            if front.is_none() {
                writes.running = false;
            }
            front
        };
        let Some((sequence, context, key, value)) = front else {
            return;
        };
        profiles::with_context(context, || write_json(key, &value));
        // Readers saw the pending value until now; a replaced one stays
        // queued (with a new sequence) for the next pass.
        let mut writes = HOME_CACHE_WRITES.lock().unwrap();
        if writes
            .pending
            .front()
            .is_some_and(|(seen, ..)| *seen == sequence)
        {
            writes.pending.pop_front();
        }
    }
}

#[cfg(test)]
mod tests;

impl Bridge {}
