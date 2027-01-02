//! Detail modal: metadata, seasons/episodes, stream list.
use super::*;
use std::time::Instant;

mod episode_cache;
mod episode_list;
mod stream_list;
mod stream_search;
mod watch_actions;

#[cfg(test)]
pub(super) use episode_cache::trace_episode_reads;
#[cfg(target_os = "android")]
pub(super) use episode_cache::write_episode_meta_cache_guarded;
use episode_cache::*;
#[cfg(test)]
pub(crate) use episode_cache::{
    episodes_cache_path_in, meta_header_key, read_cached_episodes, write_cached_episodes,
    write_meta_header_for,
};
pub(crate) use episode_cache::{
    episodes_key, header_text_cached, merge_meta_header_for, meta_header_from_item,
    meta_matches_request, read_episodes_cache_for, read_meta_header_for,
    write_episode_meta_cache_for, write_episodes_cache_for,
};
pub(super) use episode_list::detail_artwork_identity;
#[cfg(test)]
use stream_list::*;
#[cfg(test)]
pub(crate) use stream_list::{stream_rows_same_shape, update_stream_rows};
use stream_search::*;
pub(crate) use stream_search::{confirmed_episode_stream_ids, public_stream_id};
pub(super) use stream_search::{stream_search_urls_for, stream_search_urls_for_context};
pub(super) use watch_actions::initialize_manual_watch_actions;

/// Work that has to wait for an opening's cached episode list, which is read
/// on a worker (see `prepare_episodes`).
type AfterCachedEpisodes = Box<dyn FnOnce(&Bridge)>;

thread_local! {
    /// The opening whose cached episode read is in flight, and what runs
    /// once its list is shown.
    static CACHED_EPISODES_READ: std::cell::RefCell<Option<(std::sync::Weak<()>, Vec<AfterCachedEpisodes>)>> =
        const { std::cell::RefCell::new(None) };
}

const STREAM_PAGE_SIZE: usize = 25;
const STREAM_REFRESH_COOLDOWN: Duration = Duration::from_secs(2);

/// History anchors use the latest observed episode, including completed ones,
/// rather than the next unwatched episode advertised by Continue Watching.
fn last_watched_episode<'a>(state: &Shared, modal: &'a ModalItem) -> Option<&'a Video> {
    modal
        .videos
        .iter()
        .filter(|video| catalog_detail::allows(state, modal, &video.id))
        .filter_map(|video| {
            let progress = state
                .progress
                .get(&progress_map_key(&modal.id, &video.id))?;
            (video.season.is_some()
                && (progress.position_secs > 0.0 || progress.watched || progress.play_count > 0))
                .then_some((video, progress))
        })
        .max_by_key(|(video, progress)| (progress.updated_at_secs, video.id.as_str()))
        .map(|(video, _)| video)
}

/// The episode the hero Resume/Start plays (the same `watch_now_episode`
/// pick), but only once the show has any progress: on a fresh show the first
/// episode is obvious and an "Up next" badge would be noise. Its card carries
/// the badge, opening selects its season and playback-return reveals it.
fn up_next_episode(state: &Shared, modal: &ModalItem) -> Option<Video> {
    if modal.type_ == "movie" {
        return None;
    }
    let prefix = format!("{}\u{1}", modal.id);
    let started = state.progress.iter().any(|(key, progress)| {
        key.starts_with(&prefix)
            && (progress.watched || progress.position_secs > 0.0 || progress.play_count > 0)
    });
    if !started {
        return None;
    }
    let videos = catalog_detail::view_videos(state, modal);
    let target = watch_now_episode(&modal.id, &videos, &state.progress)?;
    // Catalog-scoped views renumber seasons on a navigation copy; resolve
    // back to the modal's own video so season lookups stay native.
    modal
        .videos
        .iter()
        .find(|video| video.id == target.id)
        .cloned()
}

/// The backend guards every activation, including keyboard repeats and a
/// close/reopen of the selector. UI feedback is only a reflection of this gate.
#[derive(Default)]
pub(super) struct StreamRefreshGate {
    next: Option<Instant>,
    timer_epoch: Option<u64>,
    timer_generation: u64,
}

impl StreamRefreshGate {
    fn ready(&self, now: Instant) -> bool {
        self.next.is_none_or(|next| now >= next)
    }

    fn claim(&mut self, now: Instant, busy: bool) -> bool {
        if busy || !self.ready(now) {
            return false;
        }
        self.next = Some(now + STREAM_REFRESH_COOLDOWN);
        self.timer_epoch = None;
        true
    }

    fn publication(&mut self, now: Instant, epoch: u64) -> (bool, Option<(Duration, u64)>) {
        let ready = self.ready(now);
        let timer = if !ready && self.timer_epoch != Some(epoch) {
            self.timer_epoch = Some(epoch);
            self.timer_generation = self.timer_generation.wrapping_add(1);
            self.next
                .map(|next| (next.saturating_duration_since(now), self.timer_generation))
        } else {
            None
        };
        (ready, timer)
    }

    fn wake(&mut self, generation: u64) -> bool {
        if self.timer_generation != generation {
            return false;
        }
        self.timer_epoch = None;
        true
    }
}

#[derive(Clone)]
struct StreamResponseContext {
    request_id: String,
    media_type: String,
    generation: u64,
    addon: String,
    owner_url: String,
    owner_generation: u64,
    settings_generation: u64,
    tracks_settings: bool,
    cache_hit: bool,
}

/// Number of pages a season of `total` filtered episodes needs (always ≥ 1).
pub(crate) fn page_count(total: usize) -> usize {
    total.div_ceil(EPISODE_PAGE_SIZE).max(1)
}

/// A preview cannot exceed the player's selected maximum even when its list
/// thumbnail was decoded at a larger resolution.
fn player_episode_preview(
    pixels: &SharedPixelBuffer<Rgba8Pixel>,
    settings: &CacheSettings,
) -> SharedPixelBuffer<Rgba8Pixel> {
    match ImageRecipe::resolve(ImageUse::PlayerEpisodeBackdrop, settings).max_side {
        Some(side) => downscale_for_display(pixels, side),
        None => pixels.clone(),
    }
}

// A cached list image is only a provisional player loading backdrop. A
// delayed resize must never replace a newer recipe fetch or another selection.
struct EpisodePreviewRequest {
    open_token: Arc<()>,
    episode_id: String,
    stream_generation: u64,
    image_revision: u64,
}
impl EpisodePreviewRequest {
    fn accepts(&self, state: &Shared, revision: u64, has_backdrop: bool) -> bool {
        !has_backdrop
            && revision == self.image_revision
            && state.stream_generation == self.stream_generation
            && state.modal_item.as_ref().is_some_and(|modal| {
                !spoiler::hidden(state, &modal.type_, &modal.id, &self.episode_id)
                    && Arc::ptr_eq(&modal.open_token, &self.open_token)
                    && modal.request_id == self.episode_id
            })
    }
}

impl Bridge {
    pub(super) fn item_selected(&self, index: usize) {
        let searching = self.app().is_some_and(|app| app.get_discover_search_open());
        let (preview, generation) = {
            let state = self.shared.lock().unwrap();
            let preview = if searching {
                state.search_previews.get(index).cloned()
            } else {
                state.previews.get(index).cloned()
            };
            (
                preview,
                if searching {
                    state.search_generation
                } else {
                    state.catalog_gen
                },
            )
        };
        let preview = match preview {
            Some(p) => p,
            None => return,
        };

        if searching && self.open_search_result(&preview, generation, index) {
            return;
        }
        self.open_preview(preview, generation, searching, Some(index), false);
    }

    /// Open any catalog preview in the shared detail flow. Home's featured
    /// showcase supplies its own preview without borrowing or mutating the
    /// Discover grid's current catalog model.
    pub(super) fn open_preview(
        &self,
        preview: MetaPreview,
        generation: u64,
        searching: bool,
        discover_index: Option<usize>,
        watch_now: bool,
    ) {
        if !searching && self.open_catalog_group(&preview, generation, discover_index, watch_now) {
            return;
        }
        let preview = self.catalog_grouping_source_preview(preview);
        self.shared.lock().unwrap().related_detail_history.clear();
        self.open_preview_inner(
            preview,
            generation,
            searching,
            discover_index,
            watch_now,
            true,
        );
    }

    pub(super) fn open_preview_inner(
        &self,
        preview: MetaPreview,
        generation: u64,
        searching: bool,
        discover_index: Option<usize>,
        watch_now: bool,
        record_source: bool,
    ) {
        if !profile_policy::allows_browse_title(
            &profiles::ProfileStore::capture(),
            &preview.type_,
            &preview.id,
        ) {
            return;
        }
        self.scan_stale_folders();
        if watch_now
            && preview.type_ == "movie"
            && !self.party_preflight_media(nova_party::PartyMedia {
                identity: nova_playback_api::MediaIdentity {
                    media_type: preview.type_.clone(),
                    title_id: preview.id.clone(),
                    episode_id: preview.id.clone(),
                    title: preview.title(),
                    ..Default::default()
                },
                season: None,
                episode: None,
                duration: 0.0,
            })
        {
            return;
        }
        let catalog_opening = self.begin_catalog_detail_open();
        self.cancel_season_download();
        let _ = (generation, searching);
        let app = match self.app() {
            Some(a) => a,
            None => return,
        };

        let content = (*app).global::<nova_ui_shared::DetailContent>();
        content.set_restoring_navigation(!record_source);
        if record_source {
            content.set_synopsis_expanded(false);
            content.set_hero_expanded(false);
            content.set_trailers_expanded(false);
        }

        // A Back restoration reconstructs presentation fields, not a fresh
        // provider identity observation. Retain its existing tracker evidence.
        if record_source {
            tracking::remember_source(&preview);
        }
        if app.get_tracking_open() {
            self.tracking_close();
        }
        {
            let mut state = self.shared.lock().unwrap();
            state.history_selection = None;
            state.modal_item = Some(ModalItem {
                details: detail_extras::DetailExtras::from_item(&MetaItem {
                    preview: preview.clone(),
                    ..Default::default()
                }),
                open_token: Arc::new(()),
                pending_watch_now: (watch_now && preview.type_ != "movie")
                    .then_some(WatchNowOrigin::Featured),
                episodes_loading: false,
                id: preview.id.clone(),
                type_: if preview.type_.is_empty() {
                    state
                        .type_defs
                        .get(state.chosen_type)
                        .map(|t| t.type_.clone())
                        .unwrap_or_default()
                } else {
                    preview.type_.clone()
                },
                request_id: preview.id.clone(),
                videos: Vec::new(),
                season_backdrops: HashMap::new(),
                seasons: Vec::new(),
                season_index: 0,
                episode_page: 0,
                name: preview.title(),
                year: preview.year_str().unwrap_or_default(),
                poster_url: preview.poster.clone().unwrap_or_default(),
                background_url: preview.background.clone().unwrap_or_default(),
                logo_url: preview.logo.clone().unwrap_or_default(),
                description: preview.description.clone().unwrap_or_default(),
                genres: preview.genres.clone(),
            });
            state.streams.clear();
        }

        self.bind_catalog_detail_open(catalog_opening);

        // The last resolved detail text takes precedence over a thinner
        // catalog preview, so reentry does not replay the same corrections.
        // Missing cached fields still fall back to the preview.
        self.restore_modal_header_from_cache(&preview.id);
        self.publish_detail_extras();
        let (paint_description, paint_genres, paint_year, is_movie) = {
            let state = self.shared.lock().unwrap();
            match state.modal_item.as_ref() {
                Some(m) => (
                    m.description.clone(),
                    m.genres.clone(),
                    m.year.clone(),
                    m.type_ == "movie",
                ),
                None => return,
            }
        };

        app.set_selected_title(SharedString::from(preview.title()));
        app.set_detail_is_movie(is_movie);
        self.refresh_smart_offline_detail();
        app.set_stream_selector_open(false);
        app.set_detail_episode_reveal_request(0);
        app.set_selected_year(SharedString::from(&paint_year));
        app.set_selected_index(discover_index.map(|i| i as i32).unwrap_or(-1));
        if let Some(index) = discover_index {
            // Grid return target: backing out re-focuses the opened card (the
            // lifted kb props survive the grid page's recreation).
            app.set_discover_kb_zone(3);
            app.set_discover_kb_idx(index as i32);
        }
        self.clear_streams();
        // Reset any leftover episode-picker state from a previous item.
        app.set_modal_episodes(false);
        app.set_detail_deep_stream(false);
        self.apply_stream_episode_context(&app, None);
        app.set_season_names(Rc::new(VecModel::<SharedString>::from(vec![])).into());
        app.set_season_combo_idx(-1);
        app.set_season_cards(Rc::new(VecModel::<SeasonCard>::from(vec![])).into());
        app.set_episode_rows(Rc::new(VecModel::<EpisodeRow>::from(vec![])).into());
        // Paint the resolved header before mounting; fresh metadata can
        // still fill gaps or publish real upstream changes in the background.
        app.set_selected_description(SharedString::from(&paint_description));
        app.set_selected_genre_list(
            Rc::new(VecModel::from(
                paint_genres
                    .iter()
                    .map(SharedString::from)
                    .collect::<Vec<_>>(),
            ))
            .into(),
        );
        // Backdrop is painted below via the sync cache fast path (cached
        // reentry paints instantly; misses blank + async-load).
        app.set_episode_filter(SharedString::default());

        // Detail always resolves its own recipe: a grid-sized completion must
        // not become the selected image when Detail requests another size.
        app.set_selected_poster(Image::default());
        app.set_player_poster(Image::default());

        app.set_in_library(self.library_contains(&preview.type_, &preview.id));
        self.refresh_detail_library_watched();
        if self.library_contains(&preview.type_, &preview.id) {
            self.sync_modal_category_flags();
        }

        let (item_id, modal_type, poster_url, backdrop_url, header) = {
            let state = self.shared.lock().unwrap();
            let m = state.modal_item.as_ref().unwrap();
            (
                m.id.clone(),
                m.type_.clone(),
                m.poster_url.clone(),
                m.background_url.clone(),
                (m.genres.clone(), m.description.clone(), m.year.clone()),
            )
        };
        if app.get_selected_poster().size().width == 0 && !poster_url.is_empty() {
            // Search/featured entries and Android do not share the desktop
            // browse worker's fast path. Reuse/decode their cached poster too.
            self.load_detail_poster(poster_url, item_id.clone());
        }
        // Sync fast path (mirrors episode thumbnails): paint the cached
        // backdrop immediately on reentry instead of flashing through the
        // placeholder + an async round-trip. Misses fall back to the async
        // load below (which populates the cache for next time).
        if let Some(pixels) = backdrop_pixels_cached(&backdrop_url) {
            Bridge::publish_detail_backdrop(&app, Some(pixels));
        } else {
            Bridge::publish_detail_backdrop(&app, None);
            if !backdrop_url.is_empty() {
                self.load_detail_backdrop(backdrop_url.clone(), item_id.clone());
            }
        }
        self.load_current_detail_logo();
        // Backfill the persisted library URL so library reopens (and
        // restarts) can start the image load without a meta fetch.
        self.persist_backdrop_for(&modal_type, &item_id, &backdrop_url);
        // Backfill persisted header text for the same reason.
        self.persist_header_for(
            &modal_type,
            &item_id,
            &header.0,
            &header.1,
            &header.2,
            false,
        );
        // Configure the incoming shell before it can render. Metadata must
        // not swap Overview for Episodes after the entrance has begun.
        self.restore_detail_snapshot(&item_id);

        if modal_type == "movie" {
            self.cancel_watch_now();
            // Movies keep the direct behaviour: fetch streams right away.
            self.start_stream_search(item_id.clone());
            self.refresh_movie_meta(item_id);
            self.refresh_watch_action();
            if watch_now {
                app.set_stream_selector_open(true);
                app.set_detail_deep_stream(true);
                self.party_bind_picker();
            }
        } else {
            // Series-like: list seasons/episodes first and only fetch
            // streams once an episode is picked.
            self.prepare_episodes(item_id, modal_type);
        }
        // Cached episodes and the primary action must also be ready before
        // constructing the incoming shell (including featured shortcuts).
        self.load_detail_similar();
        self.load_detail_age_rating();
        app.set_modal_visible(true);
    }

    /// Movies also recheck metadata behind cached content; stream discovery
    /// remains independent so refreshing artwork never delays playback.
    pub(super) fn refresh_movie_meta(&self, id: String) {
        let (open_token, urls) = {
            let state = self.shared.lock().unwrap();
            let Some(item) = state
                .modal_item
                .as_ref()
                .filter(|item| item.id == id && item.type_ == "movie")
            else {
                return;
            };
            let urls = state
                .installed
                .iter()
                .filter(|addon| {
                    addon.enabled && addon.available && addon.manifest.accepts("meta", "movie", &id)
                })
                .filter_map(|addon| Addon::new(&addon.url).ok())
                .map(|addon| addon.meta_url("movie", &id))
                .collect::<VecDeque<_>>();
            (item.open_token.clone(), urls)
        };
        fn next(bridge: Bridge, id: String, open_token: Arc<()>, mut urls: VecDeque<String>) {
            let Some(url) = urls.pop_front() else { return };
            net::fetch_bytes(url, move |result| {
                let found = result
                    .ok()
                    .and_then(|bytes| Addon::parse_meta(&bytes).ok().flatten())
                    .filter(|item| meta_matches_request(item, "movie", &id));
                let Some(item) = found else {
                    // Rejection is synchronous; unwind before trying another
                    // user-installed source to avoid an inventory-sized stack.
                    let _ = profiles::invoke_from_event_loop(move || {
                        next(bridge, id, open_token, urls);
                    });
                    return;
                };
                bridge.cache_background_meta("movie", &id, &item);
                let _ = crate::app::profiles::invoke_from_event_loop(move || {
                    let still_open = bridge
                        .shared
                        .lock()
                        .unwrap()
                        .modal_item
                        .as_ref()
                        .is_some_and(|modal| {
                            modal.id == id
                                && modal.type_ == "movie"
                                && Arc::ptr_eq(&modal.open_token, &open_token)
                        });
                    if still_open && bridge.app().is_some_and(|app| app.get_modal_visible()) {
                        bridge.upgrade_detail_meta(&id, &item, true, true);
                    } else if let Some(poster) = item
                        .preview
                        .poster
                        .as_ref()
                        .filter(|url| !url.trim().is_empty())
                    {
                        bridge.load_discover_poster("movie".into(), id.clone(), poster.clone());
                    }
                });
            });
        }
        next(self.clone(), id, open_token, urls);
    }

    /// Series-like item: try to list its episodes (seasons) from the first
    /// installed addon with a `meta` resource for this type. Falls back to
    /// the plain stream search when nobody can list episodes.
    pub(super) fn prepare_episodes(&self, id: String, modal_type: String) {
        let open_token = {
            let mut state = self.shared.lock().unwrap();
            let Some(modal) = state.modal_item.as_mut().filter(|m| m.id == id) else {
                return;
            };
            modal.episodes_loading = true;
            modal.open_token.clone()
        };
        self.refresh_watch_action();
        // Fast path: if this item's episode list was fetched before, show the
        // cached version while the background refresh below runs. Reading it
        // (storage, zstd, JSON; megabytes for long shows) held the OK press
        // that opened Detail; it is read on a worker and shown from there.
        if cfg!(test) {
            let cached = read_episodes_cache_for(&modal_type, &id);
            self.prepare_episodes_with(id, modal_type, open_token, cached, false);
            return;
        }
        CACHED_EPISODES_READ.with(|read| {
            *read.borrow_mut() = Some((Arc::downgrade(&open_token), Vec::new()));
        });
        let bridge = self.clone();
        thread::spawn(move || {
            let cached = read_episodes_cache_for(&modal_type, &id);
            let _ = profiles::invoke_from_event_loop(move || {
                let current = bridge
                    .shared
                    .lock()
                    .unwrap()
                    .modal_item
                    .as_ref()
                    .is_some_and(|m| m.id == id && Arc::ptr_eq(&m.open_token, &open_token));
                if current {
                    bridge.prepare_episodes_with(id, modal_type, open_token, cached, true);
                }
            });
        });
    }

    /// Main thread: run `f` once the open Detail item's cached episode list
    /// is in `modal_item` (now, unless its worker read is still in flight).
    /// Callers that open Detail and then act on the list, like Continue
    /// Watching jumping to the resume episode's streams, go through this.
    pub(super) fn after_cached_episodes(&self, f: impl FnOnce(&Bridge) + 'static) {
        let token = self
            .shared
            .lock()
            .unwrap()
            .modal_item
            .as_ref()
            .map(|m| m.open_token.clone());
        let f = CACHED_EPISODES_READ.with(|read| {
            let mut read = read.borrow_mut();
            match (read.as_mut(), token) {
                (Some((pending, waiting)), Some(token))
                    if pending.upgrade().is_some_and(|p| Arc::ptr_eq(&p, &token)) =>
                {
                    waiting.push(Box::new(f));
                    None
                }
                _ => Some(f),
            }
        });
        if let Some(f) = f {
            f(self);
        }
    }

    fn prepare_episodes_with(
        &self,
        id: String,
        modal_type: String,
        open_token: Arc<()>,
        cached: Option<Vec<Video>>,
        late: bool,
    ) {
        let waiting = CACHED_EPISODES_READ.with(|read| {
            let mut read = read.borrow_mut();
            let ours = read.as_ref().is_some_and(|(pending, _)| {
                pending
                    .upgrade()
                    .is_some_and(|p| Arc::ptr_eq(&p, &open_token))
            });
            if ours {
                read.take().map(|(_, waiting)| waiting).unwrap_or_default()
            } else {
                Vec::new()
            }
        });
        let had_cache =
            if let Some(cached) = cached.filter(|videos| !ordered_seasons(videos).is_empty()) {
                let (still_open, watch_now) = {
                    let state = self.shared.lock().unwrap();
                    state
                        .modal_item
                        .as_ref()
                        .filter(|m| m.id == id)
                        .map(|m| (true, m.pending_watch_now.is_some()))
                        .unwrap_or((false, false))
                };
                // A deep link (history, queue, bookmark, party, search) may
                // have opened this episode's streams while the list was read
                // on the worker; the late list must not pull it back to the
                // episode picker, so it is merged in place instead.
                // Opening Detail hides the episode list until this shows it,
                // so only an episode's streams being open counts.
                let deep = late
                    && !watch_now
                    && self.app().is_some_and(|app| {
                        !app.get_episode_context().is_empty() || app.get_stream_selector_open()
                    });
                if still_open && deep {
                    self.update_episode_videos(id.clone(), cached);
                } else if still_open {
                    self.show_episode_picker(id.clone(), cached);
                }
                true
            } else {
                false
            };
        for f in waiting {
            f(self);
        }

        let candidates: Vec<Installed> = {
            let state = self.shared.lock().unwrap();
            let owner = state
                .modal_item
                .as_ref()
                .and_then(|m| state.catalog_detail.owner(m));
            state
                .installed
                .iter()
                .filter(|a| {
                    a.enabled
                        && a.available
                        && a.manifest.accepts("meta", &modal_type, &id)
                        && owner.is_none_or(|(source, generation)| {
                            a.url == source.addon_url && Some(a.generation) == generation
                        })
                })
                .cloned()
                .collect()
        };

        // Keep the streams area showing a neutral hint until we know whether
        // the addon can list episodes; the picker replaces it if it can.
        // (Skipped when a cached picker is already visible.)
        if !had_cache {
            let hint = if candidates.is_empty() {
                StreamHint::Fixed("No installed addon provides details for this type.")
            } else {
                StreamHint::LoadingEpisodes(candidates.len())
            };
            self.set_stream_hint(Some(hint));
        }

        // Background refresh: fetch fresh episode metadata and remember it on
        // disk so the next visit renders instantly. `refresh` tells the apply
        // step whether a cached picker is already visible (then the fresh data
        // must not yank the user out of a deeper view) or this is the very
        // first population (then the picker must be shown unconditionally).
        let refresh = had_cache;
        let scoped = self.shared.lock().unwrap().catalog_detail.active();
        let bridge = self.clone();
        // Meta endpoint URLs built on the main thread; addons are tried in
        // order via fetch-continuations until one lists episodes.
        let meta_urls = candidates
            .iter()
            .filter_map(|installed| {
                let addon = Addon::new(&installed.url).ok()?;
                Some((
                    nova_providers::catalog_grouping::SourceIdentity {
                        addon_url: installed.url.clone(),
                        media_type: modal_type.clone(),
                        id: id.clone(),
                    },
                    installed.generation,
                    addon.meta_url(&modal_type, &id),
                ))
            })
            .collect::<VecDeque<_>>();
        #[allow(clippy::too_many_arguments)]
        fn run(
            bridge: Bridge,
            modal_type: String,
            id: String,
            refresh: bool,
            open_token: Arc<()>,
            mut urls: VecDeque<(
                nova_providers::catalog_grouping::SourceIdentity,
                u64,
                String,
            )>,
            profile: profiles::Context,
            revision: u64,
            scoped: bool,
        ) {
            let Some((source, owner_generation, url)) = urls.pop_front() else {
                let _ = profiles::invoke_from_event_loop(move || {
                    bridge.apply_episode_meta_owned(id, None, refresh, open_token, None)
                });
                return;
            };
            profiles::with_context(profile.clone(), || {
                net::fetch_bytes(url, move |result| {
                    profiles::with_context(profile.clone(), || {
                        let found = result
                            .ok()
                            .and_then(|bytes| Addon::parse_meta(&bytes).ok().flatten())
                            .filter(|item| {
                                meta_matches_request(item, &modal_type, &id)
                                    && (item.videos.iter().any(|v| v.season.is_some())
                                        || (!item.videos.is_empty() && scoped))
                            });
                        let Some(mut item) = found else {
                            let _ = profiles::invoke_from_event_loop(move || {
                                run(
                                    bridge, modal_type, id, refresh, open_token, urls, profile,
                                    revision, scoped,
                                );
                            });
                            return;
                        };
                        if !profiles::is_current(&profile) {
                            return;
                        }
                        let owner_current =
                            bridge.shared.lock().unwrap().installed.iter().any(|a| {
                                a.url == source.addon_url
                                    && a.enabled
                                    && a.available
                                    && a.generation == owner_generation
                            });
                        if revision != nova_providers::metadata_revision() || !owner_current {
                            let receipt = catalog_detail::Receipt {
                                source,
                                owner_generation,
                                revision,
                                evidence: None,
                            };
                            let _ = profiles::invoke_from_event_loop(move || {
                                bridge.apply_episode_meta_owned(
                                    id,
                                    None,
                                    refresh,
                                    open_token,
                                    Some(receipt),
                                )
                            });
                            return;
                        }
                        let evidence = profiles::with_context(profile.clone(), || {
                            let cached = nova_providers::catalog_grouping::cached_evidence(
                                &source, revision,
                            )
                            .flatten();
                            // A same-ID inventory alone cannot revalidate old
                            // canonical triples. The provider verdict separates
                            // a legitimate external broker proof from removed,
                            // partial or contradictory owner mapping fields.
                            let proof =
                                nova_providers::catalog_grouping::evidence_for_refreshed_detail(
                                    &source,
                                    &item,
                                    &source.addon_url,
                                    cached,
                                );
                            // Evidence persistence stays on this worker. A changed or
                            // newly unmapped inventory clears obsolete catalog proof.
                            if revision == nova_providers::metadata_revision() {
                                nova_providers::catalog_grouping::remember_evidence(
                                    &source,
                                    revision,
                                    proof.clone(),
                                );
                            }
                            // A virtual view is bound to this exact owner's complete
                            // native inventory, not a merged/sliced canonical cache.
                            // Keep even episodes without native season numbers.
                            item.videos = if scoped {
                                // Same transaction lock as the reconciled path,
                                // so a concurrent refresh cannot interleave.
                                let _guard =
                                    EPISODE_RECONCILE.lock().unwrap_or_else(|e| e.into_inner());
                                write_episodes_cache_for(&modal_type, &id, &item.videos)
                            } else {
                                write_episode_meta_cache_for(&modal_type, &id, &item)
                            };
                            proof
                        });
                        let receipt = catalog_detail::Receipt {
                            source,
                            owner_generation,
                            revision,
                            evidence,
                        };
                        let _ = profiles::invoke_from_event_loop(move || {
                            bridge.apply_episode_meta_owned(
                                id,
                                Some(item),
                                refresh,
                                open_token,
                                Some(receipt),
                            )
                        });
                    })
                })
            });
        }
        run(
            bridge,
            modal_type,
            id,
            refresh,
            open_token,
            meta_urls,
            profiles::capture(),
            nova_providers::metadata_revision(),
            scoped,
        );
    }

    /// Restore the last resolved detail text over catalog/library snapshots.
    /// Cached artwork fills missing URLs; empty cache fields never erase
    /// usable preview data. Callers paint the result before mounting.
    pub(super) fn restore_modal_header_from_cache(&self, id: &str) -> bool {
        let (type_, token) = {
            let state = self.shared.lock().unwrap();
            let m = match state.modal_item.as_ref() {
                Some(m) if m.id == id => m,
                _ => return false,
            };
            (m.type_.clone(), m.open_token.clone())
        };
        let cached = read_meta_header_for(&type_, id);
        let Some(cached) = cached else {
            return false;
        };
        let mut state = self.shared.lock().unwrap();
        let m = match state.modal_item.as_mut() {
            Some(m) if m.id == id && m.type_ == type_ && Arc::ptr_eq(&m.open_token, &token) => m,
            _ => return false,
        };
        let mut touched = false;
        touched |= m.details.merge(&cached.details);
        if m.poster_url.is_empty() && !cached.poster_url.is_empty() {
            m.poster_url = cached.poster_url.clone();
            touched = true;
        }
        for (season, url) in cached.season_backdrops {
            if let std::collections::hash_map::Entry::Vacant(entry) =
                m.season_backdrops.entry(season)
            {
                entry.insert(url);
                touched = true;
            }
        }
        if m.background_url.is_empty() && !cached.background_url.is_empty() {
            m.background_url = cached.background_url.clone();
            touched = true;
        }
        if m.logo_url.is_empty() && !cached.logo_url.is_empty() {
            m.logo_url = cached.logo_url.clone();
            touched = true;
        }
        if !cached.description.is_empty() && m.description != cached.description {
            m.description = cached.description.clone();
            touched = true;
        }
        if !cached.genres.is_empty() && m.genres != cached.genres {
            m.genres.clone_from(&cached.genres);
            touched = true;
        }
        if !cached.year.is_empty() && m.year != cached.year {
            m.year.clone_from(&cached.year);
            touched = true;
        }
        touched
    }

    /// Upgrade the detail header (backdrop/poster/description/genres) from a
    /// full meta response. By default only fills gaps: catalog-preview values
    /// win when the meta response omits a field. With `overwrite` (used for
    /// unfinished shows on entry, whose text may have changed since it was
    /// cached), fresh non-empty text fields replace the shown values.
    /// `refresh_images` runs the poster/backdrop refresh check on any
    /// successful meta fetch regardless of finished status: fresh art
    /// replaces the shown images (reloaded even when their URLs are
    /// unchanged, so same-URL updates are picked up too).
    pub(super) fn upgrade_detail_meta(
        &self,
        id: &str,
        item: &MetaItem,
        overwrite: bool,
        refresh_images: bool,
    ) {
        let (
            backdrop_to_load,
            poster_to_load,
            header,
            header_cache,
            modal_type,
            reveal_related,
            language,
        ) = {
            let mut state = self.shared.lock().unwrap();
            let language = state.cache_settings.language.code().to_owned();
            let m = match state.modal_item.as_mut() {
                Some(m) if m.id == id => m,
                _ => return,
            };
            let mut backdrop_to_load: Option<String> = None;
            let mut poster_to_load: Option<String> = None;
            let had_related = !m.details.related.is_empty();
            m.details
                .merge(&detail_extras::DetailExtras::from_item(item));
            let reveal_related = !had_related && !m.details.related.is_empty();
            // Art upgrades also apply to finished shows and deeper episode
            // views: season cards must not stay on their cached fallback.
            m.season_backdrops.extend(item.season_backdrops());
            if let Some(bg) = &item.preview.background
                && !bg.is_empty()
                && (m.background_url.is_empty() || overwrite)
            {
                m.background_url = bg.clone();
                backdrop_to_load = Some(bg.clone());
            }
            if let Some(logo) = item
                .preview
                .logo
                .as_deref()
                .filter(|url| !url.trim().is_empty())
            {
                // Logo upgrades remain independent of finished-show text policy.
                m.logo_url = logo.to_string();
            }
            if let Some(desc) = &item.preview.description
                && !desc.is_empty()
                && (m.description.is_empty() || overwrite)
            {
                m.description = desc.clone();
            }
            if (m.genres.is_empty() || overwrite) && !item.preview.genres.is_empty() {
                m.genres = item.preview.genres.clone();
            }
            if (m.year.is_empty() || overwrite)
                && let Some(year) = item.preview.year_str()
            {
                m.year = year;
            }
            // Poster upgrades only ever overwrite: the entry flow paints the
            // catalog/library poster instantly, and only a fresh meta
            // response justifies replacing it. The art refresh itself is
            // not finished-gated (see `refresh_images`): posters change
            // upstream for ended shows too.
            if refresh_images {
                if let Some(poster) = &item.preview.poster
                    && !poster.is_empty()
                {
                    m.poster_url = poster.clone();
                }
                // Reload even when the URL is unchanged: the bytes behind it
                // may have changed since they were cached (the refresh check
                // below re-downloads and swaps only on real pixel changes).
                if !m.poster_url.is_empty() {
                    poster_to_load = Some(m.poster_url.clone());
                }
                if backdrop_to_load.is_none() && !m.background_url.is_empty() {
                    backdrop_to_load = Some(m.background_url.clone());
                }
            }
            let header = (m.genres.clone(), m.description.clone(), m.year.clone());
            let header_cache = MetaHeader {
                details: m.details.clone(),
                // Only a decoded poster is saved; the writer keeps that one.
                poster_url: String::new(),
                background_url: m.background_url.clone(),
                logo_url: m.logo_url.clone(),
                description: m.description.clone(),
                genres: m.genres.clone(),
                year: m.year.clone(),
                season_backdrops: m.season_backdrops.clone(),
            };
            let modal_type = m.type_.clone();
            (
                backdrop_to_load,
                poster_to_load,
                header,
                header_cache,
                modal_type,
                reveal_related,
                language,
            )
        };
        // Backfill persisted text so later library reopens paint instantly.
        // Overwrites save the refreshed text for unfinished shows.
        self.persist_header_for(&modal_type, id, &header.0, &header.1, &header.2, overwrite);
        // Feed the header cache too, so prefetches can skip this item and
        // other opens (e.g. Discover reentry with a thin catalog preview)
        // fill gaps synchronously. Overwrites replace the cached header
        // outright; the default path only fills empty slots. This runs while
        // Detail animates in, so storage is left to the header writer.
        let (type_, id_) = (modal_type.clone(), id.to_owned());
        save_detail_header(type_, id_, header_cache, language, overwrite);
        self.apply_season_cards();
        self.publish_detail_extras();
        if reveal_related {
            self.reveal_detail_similar();
        }
        self.dispatch_season_thumbs();
        if let Some(app) = self.app() {
            let state = self.shared.lock().unwrap();
            if let Some(m) = state.modal_item.as_ref()
                && m.id == id
            {
                app.set_selected_description(SharedString::from(m.description.clone()));
                // A routine identical refresh must not recreate the pills.
                let shown = app.get_selected_genre_list();
                if shown.row_count() != m.genres.len()
                    || shown.iter().zip(&m.genres).any(|(a, b)| a.as_str() != b)
                {
                    app.set_selected_genre_list(
                        Rc::new(VecModel::from(
                            m.genres.iter().map(SharedString::from).collect::<Vec<_>>(),
                        ))
                        .into(),
                    );
                }
                if !m.year.is_empty() {
                    app.set_selected_year(SharedString::from(m.year.clone()));
                }
            }
        }
        self.load_current_detail_logo();
        if let Some(url) = poster_to_load {
            // The image pipeline persists the replacement only after decoding.
            // A failed fresh URL must not replace a usable saved poster.
            // Refresh check, not an evict-then-load: the shown poster stays
            // painted while fresh bytes download, repainting only on a real
            // pixel change — no placeholder flash for identical art.
            self.refresh_detail_poster(url, id.to_string());
        }
        if let Some(url) = backdrop_to_load {
            // Persist for library reopens, then paint instantly when the
            // pixels are already cached (common on reentry).
            self.persist_backdrop_for(&modal_type, id, &url);
            if refresh_images {
                // Refresh check (same no-flash contract as the poster).
                self.refresh_detail_backdrop(url, id.to_string());
                return;
            }
            if let Some(app) = self.app()
                && let Some(pixels) = backdrop_pixels_cached(&url)
            {
                let still_current = {
                    let state = self.shared.lock().unwrap();
                    state
                        .modal_item
                        .as_ref()
                        .map(|m| m.id == id)
                        .unwrap_or(false)
                };
                if still_current {
                    Bridge::publish_detail_backdrop(&app, Some(pixels));
                    return;
                }
            }
            self.load_detail_backdrop(url, id.to_string());
        }
    }

    /// Main thread: apply fresh episode metadata. The list is swapped in
    /// while the user is still on the unselected top-level episode list; a
    /// deeper view (a season chosen or streams shown) keeps its position and
    /// receives the fresh videos in place, including for ended shows.
    /// When no addon can provide episodes, fall back to plain streams unless
    /// a cached list is already being shown.
    #[cfg(test)]
    pub(super) fn apply_episode_meta(
        &self,
        id: String,
        found: Option<MetaItem>,
        refresh: bool,
        open_token: Arc<()>,
    ) {
        self.apply_episode_meta_owned(id, found, refresh, open_token, None);
    }

    pub(super) fn apply_episode_meta_owned(
        &self,
        id: String,
        found: Option<MetaItem>,
        refresh: bool,
        open_token: Arc<()>,
        receipt: Option<catalog_detail::Receipt>,
    ) {
        let (still_open, modal_type) = {
            let mut state = self.shared.lock().unwrap();
            match state.modal_item.as_mut() {
                Some(m) if m.id == id && Arc::ptr_eq(&m.open_token, &open_token) => {
                    m.episodes_loading = false;
                    (true, m.type_.clone())
                }
                _ => (false, String::new()),
            }
        };
        if !still_open {
            return;
        }
        if !self.catalog_detail_receipt_current(receipt.as_ref()) {
            self.publish_catalog_detail_scope();
            self.apply_season_cards();
            self.refresh_episode_rows();
            return;
        }
        if receipt.is_some() {
            // The worker already persisted fresh evidence. Reproject cards
            // without making an invalid detail selection valid again.
            self.refresh_catalog_grouping_evidence();
        }
        if !self.accept_catalog_detail_meta(receipt.as_ref(), found.as_ref()) {
            if let Some(item) = found.as_ref() {
                self.tracking_metadata(id.clone(), modal_type.clone(), &item.videos);
                self.upgrade_detail_meta(&id, item, true, true);
            }
            {
                let mut state = self.shared.lock().unwrap();
                if let Some(modal) = state.modal_item.as_mut() {
                    modal.episodes_loading = false;
                    modal.pending_watch_now = None;
                    if let Some(item) = found {
                        modal.videos = item.videos;
                        modal.seasons = ordered_seasons(&modal.videos);
                    }
                }
            }
            self.publish_catalog_detail_scope();
            self.apply_season_cards();
            self.refresh_episode_rows();
            return;
        }
        self.publish_catalog_detail_scope();
        if let Some(item) = found.as_ref() {
            self.tracking_metadata(id.clone(), modal_type.clone(), &item.videos);
        }
        // Unfinished shows overwrite header text rather than only filling
        // gaps. Ended status does not freeze episode coverage: both kinds
        // receive the same fresh inventory that the worker saved for Library.
        // Art is also rechecked regardless of status (see `refresh_images`).
        let unfinished = found
            .as_ref()
            .is_some_and(|item| !Self::series_finished(item.status.as_deref()));
        let refresh_images = found.is_some();
        let status = found.as_ref().and_then(|item| item.status.clone());
        // Header upgrade applies regardless of the picker refresh guards.
        if let Some(item) = found.as_ref() {
            self.upgrade_detail_meta(&id, item, unfinished, refresh_images);
            // Fresh stream aliases must reach an already-selected cached
            // episode too, even when the picker itself stays in place.
            let retry = {
                let mut state = self.shared.lock().unwrap();
                state.modal_item.as_mut().and_then(|modal| {
                    let request_id = modal.request_id.clone();
                    let before = episode_stream_ids(modal, &request_id);
                    merge_episode_stream_ids(&mut modal.videos, &item.videos);
                    (before != episode_stream_ids(modal, &request_id)).then_some(request_id)
                })
            };
            if let Some(request_id) = retry
                && self.app().is_some_and(|app| {
                    app.get_modal_visible()
                        && !app.get_player_open()
                        && !app.get_episode_context().is_empty()
                })
            {
                self.start_stream_search(request_id);
            }
        }
        match found {
            Some(item) => {
                let scoped = self.shared.lock().unwrap().catalog_detail.active();
                let videos: Vec<Video> = item
                    .videos
                    .into_iter()
                    .filter(|v| scoped || v.season.is_some())
                    .collect();
                if !refresh && self.history_stream_selected() {
                    self.update_episode_videos(id, videos);
                    self.request_progress_projection();
                    return;
                }
                if !refresh {
                    // First population (nothing was cached): the picker was
                    // never shown yet, so always show it now.
                    eprintln!(
                        "nova: detail refresh {modal_type}/{id}: status={status:?}, first population, {} videos",
                        videos.len()
                    );
                    self.show_episode_picker(id, videos);
                    if unfinished {
                        self.queue_episode_thumbnail_verify();
                    }
                    // Fresh episode list: library badges/checks and Home may
                    // depend on it (e.g. newly-appeared unaired episodes).
                    self.request_progress_projection();
                    return;
                }
                let Some(app) = self.app() else {
                    return;
                };
                // Refreshing behind an already-visible cached picker: only
                // swap in the fresh data while the user is still on the
                // top-level list of this item (nothing selected, no streams).
                let on_top_level = app.get_modal_episodes()
                    && app.get_episode_context().is_empty()
                    && app.get_streams().row_count() == 0;
                let (untouched, awaiting_watch_now) = {
                    let state = self.shared.lock().unwrap();
                    state
                        .modal_item
                        .as_ref()
                        .filter(|m| m.id == id)
                        .map(|m| (m.season_index == 0, m.pending_watch_now.is_some()))
                        .unwrap_or((false, false))
                };
                // A pending explicit request also needs fresh metadata after
                // an empty/stale cache, even if no picker could be displayed.
                if (on_top_level && untouched) || awaiting_watch_now {
                    eprintln!(
                        "nova: detail refresh {modal_type}/{id}: status={status:?}, picker swap, {} videos",
                        videos.len()
                    );
                    self.show_episode_picker(id, videos);
                } else {
                    // Even ended shows can gain corrected episode coverage.
                    // Keep this view on the same inventory as Library without
                    // moving the user's selected season, tab or stream view.
                    eprintln!(
                        "nova: detail refresh {modal_type}/{id}: status={status:?}, in-place update, {} videos",
                        videos.len()
                    );
                    self.update_episode_videos(id, videos);
                }
                if unfinished {
                    // Refresh checks for the already-cached thumbnails (the
                    // queues above only fetch the missing ones): cached art
                    // stays painted while fresh bytes download, and rows
                    // repaint only on real pixel changes — no placeholder
                    // flash for identical posters.
                    self.queue_episode_thumbnail_verify();
                }
                // Same library/Home refresh as first population: the fresh
                // list may carry new (possibly unaired) episodes.
                self.request_progress_projection();
            }
            None => {
                // No addon can list episodes right now: keep showing a cached
                // list when we have one, otherwise fall back to the plain
                // streams behaviour.
                eprintln!("nova: detail refresh {modal_type}/{id}: no meta addon answered");
                let had_cache = read_episodes_cache_for(&modal_type, &id)
                    .is_some_and(|videos| !ordered_seasons(&videos).is_empty());
                if !had_cache && !self.history_stream_selected() {
                    self.start_stream_search(id);
                    self.refresh_watch_action();
                }
            }
        }
        self.resolve_watch_now();
    }

    /// Main thread: swap fresh episode metadata into the open modal without
    /// moving the user. The selected season is kept (clamped when the fresh
    /// list no longer contains it), season names are repainted, and rows are
    /// rebuilt in place — unlike `show_episode_picker`, the tab and stream
    /// list stay open. An already-picked episode receives its fresh caption
    /// and thumbnail too, including corrected canonical season numbering.
    /// Current-season thumbnails are re-queued by `refresh_episode_rows`.
    pub(super) fn update_episode_videos(&self, id: String, videos: Vec<Video>) {
        self.observe_catalog_detail_inventory(&id, &videos);
        let seasons = ordered_seasons(&videos);
        if seasons.is_empty() && !self.shared.lock().unwrap().catalog_detail.active() {
            return; // never blank an open picker on a bad refresh
        }
        let (season_names, season_idx, selected, thumbnail_changed) = {
            let mut state = self.shared.lock().unwrap();
            let m = match state.modal_item.as_mut() {
                Some(m) if m.id == id => m,
                _ => return,
            };
            let old_thumbnail = m
                .videos
                .iter()
                .find(|video| video.id == m.request_id)
                .and_then(|video| video.thumbnail.clone());
            let selected_season = m.seasons.get(m.season_index).copied();
            m.videos = videos;
            m.seasons = seasons;
            m.season_index = selected_season
                .and_then(|season| m.seasons.iter().position(|&s| s == season))
                .unwrap_or_else(|| m.season_index.min(m.seasons.len().saturating_sub(1)));
            let idx = m.season_index;
            let names = m
                .seasons
                .iter()
                .map(|&s| SharedString::from(season_label(s)))
                .collect::<Vec<_>>();
            let selected = m
                .videos
                .iter()
                .find(|video| video.id == m.request_id)
                .cloned();
            let thumbnail_changed = selected.as_ref().and_then(|video| video.thumbnail.as_ref())
                != old_thumbnail.as_ref();
            (names, idx, selected, thumbnail_changed)
        };
        if let Some(app) = self.app() {
            app.set_season_names(Rc::new(VecModel::from(season_names)).into());
            app.set_season_combo_idx(season_idx as i32);
            if !app.get_episode_context().is_empty()
                && let Some(video) = selected
            {
                self.apply_stream_episode_context(&app, Some(&video));
                if thumbnail_changed
                    && !app.get_player_open()
                    && let Some(url) = video.thumbnail.filter(|url| !url.is_empty())
                {
                    self.load_player_episode_backdrop(id, video.id, url);
                }
            }
        }
        self.apply_season_cards();
        self.dispatch_season_thumbs();
        self.refresh_episode_rows();
    }

    /// Row index of `episode_id` in the filter-narrowed episode rows of
    /// `season`. None when filtered out / unknown (falls back to defaults).
    pub(super) fn filtered_row_index(
        videos: &[Video],
        season: u32,
        filter: &str,
        episode_id: &str,
    ) -> Option<usize> {
        season_episodes(videos, season)
            .iter()
            .filter(|v| episode_matches_filter(v, filter))
            .position(|v| v.id == episode_id)
    }

    /// Remember content choices for the next visit, not navigation focus.
    /// No-op when no modal is open.
    pub(super) fn save_detail_snapshot(&self) {
        let Some(app) = self.app() else {
            return;
        };
        let snap = {
            let state = self.shared.lock().unwrap();
            let m = match state.modal_item.as_ref() {
                Some(m) => m,
                None => return,
            };
            let season_val = (!state.catalog_detail.active())
                .then(|| m.seasons.get(m.season_index).copied())
                .flatten();
            let filter = app.get_episode_filter().to_string();
            // A later visit restores the content choices underneath, not
            // the temporary stream selector or its navigation position.
            (
                m.id.clone(),
                DetailSnapshot {
                    // Tracking drafts belong to the active worker context;
                    // reopening restores the previous content tab instead.
                    tab: if app.get_detail_tab() == 4 {
                        app.get_tracking_return_tab()
                    } else {
                        app.get_detail_tab()
                    },
                    season: season_val,
                    filter,
                },
            )
        };
        self.shared
            .lock()
            .unwrap()
            .detail_snapshots
            .insert(snap.0, snap.1);
    }

    /// Choose the initial tab/filter before mounting; season resolves when
    /// metadata arrives. Keyboard navigation starts at Back on every visit.
    pub(super) fn restore_detail_snapshot(&self, id: &str) {
        let Some(app) = self.app() else {
            return;
        };
        let snap = self
            .shared
            .lock()
            .unwrap()
            .detail_snapshots
            .get(id)
            .cloned();
        let tab = if app.get_detail_is_movie() {
            0
        } else {
            snap.as_ref().map_or(3, |s| if s.tab == 0 { 0 } else { 3 })
        };
        app.set_detail_tab(tab);
        app.set_episode_filter(snap.map_or_else(SharedString::default, |s| s.filter.into()));
        app.set_detail_kb_zone(0);
        app.set_detail_kb_top(0);
        app.set_detail_kb_tab(tab);
        app.set_detail_kb_ci(2);
        app.set_detail_kb_ep(0);
        app.set_detail_kb_s(0);
    }

    /// Main thread: an episode was picked — show its streams. `index` is
    /// into the currently displayed (filter-narrowed) episode rows.
    pub(super) fn episode_picked(&self, index: usize) {
        self.cancel_season_download();
        self.cancel_watch_now();
        let (series_id, request_id, video) = {
            let state = self.shared.lock().unwrap();
            let m = match state.modal_item.as_ref() {
                Some(m) => m,
                _ => return,
            };
            let visible_seasons = catalog_detail::seasons(&state, m);
            let Some(&season) = visible_seasons.get(m.season_index) else {
                return;
            };
            // Same filter current_episode_page applies, so a filtered card
            // opens its own episode (row order matches the list).
            let filter = self
                .app()
                .map(|a| a.get_episode_filter().to_string())
                .unwrap_or_default();
            let season_eps = catalog_detail::episodes(&state, m, season);
            let episodes: Vec<&&Video> = season_eps
                .iter()
                .filter(|v| spoiler::matches_filter(&state, m, v, &filter))
                .collect();
            let video = match episodes.get(index) {
                Some(v) => v,
                None => return,
            };
            (m.id.clone(), video.id.clone(), (***video).clone())
        };
        self.select_episode_streams(series_id, request_id, video, index);
    }

    /// Select by stable ID, independent of the current filter/season/page.
    pub(super) fn episode_streams_by_id(&self, series_id: &str, episode_id: &str) {
        let valid = self
            .shared
            .lock()
            .unwrap()
            .modal_item
            .as_ref()
            .is_some_and(|m| {
                m.id == series_id && m.videos.iter().any(|video| video.id == episode_id)
            });
        if !valid || !self.party_preflight_modal(episode_id) {
            return;
        }
        self.cancel_watch_now();
        let selection = {
            let mut state = self.shared.lock().unwrap();
            let Some(m) = state.modal_item.as_ref().filter(|m| m.id == series_id) else {
                return;
            };
            if !catalog_detail::allows(&state, m, episode_id) {
                return;
            }
            let Some(video) = m.videos.iter().find(|v| v.id == episode_id).cloned() else {
                return;
            };
            let visible = catalog_detail::seasons(&state, m);
            let season_index = if state.catalog_detail.active() {
                0
            } else {
                let Some(index) = visible.iter().position(|s| Some(*s) == video.season) else {
                    return;
                };
                index
            };
            let Some(&season) = visible.get(season_index) else {
                return;
            };
            let Some(index) = catalog_detail::episodes(&state, m, season)
                .iter()
                .position(|v| v.id == episode_id)
            else {
                return;
            };
            let m = state.modal_item.as_mut().unwrap();
            m.season_index = season_index;
            m.episode_page = index / EPISODE_PAGE_SIZE;
            (video, season_index, index)
        };
        if let Some(app) = self.app() {
            app.set_episode_filter(SharedString::default());
            app.set_season_combo_idx(selection.1 as i32);
        }
        self.refresh_episode_rows();
        self.apply_season_cards();
        self.select_episode_streams(
            series_id.to_owned(),
            episode_id.to_owned(),
            selection.0,
            selection.2,
        );
    }

    pub(super) fn select_episode_streams(
        &self,
        series_id: String,
        request_id: String,
        video: Video,
        index: usize,
    ) {
        if !self.party_preflight_modal(&request_id) {
            return;
        }
        if self.party_active() && self.app().is_some_and(|app| app.get_player_open()) {
            // Finalize the previous episode before installing the next one's
            // progress target or opening its stream selector.
            let _ = self.execute_playback_action(nova_playback_api::PlaybackAction::Stop);
        }
        self.hand_off_outgoing_playback();
        // Arm playback tracking for this episode, resolving a resume point
        // from history (fresh when watched / no saved position).
        {
            let mut state = self.shared.lock().unwrap();
            let resume_pos = state
                .progress
                .get(&progress_map_key(&series_id, &request_id))
                .filter(|p| playback::playback_can_resume(p))
                .map(|p| p.position_secs);
            state.playback = Some(PlaybackTarget {
                series_id,
                episode_id: request_id.clone(),
                resume_pos,
                ..Default::default()
            });
        }
        let mut preview_work = None;
        if let Some(app) = self.app() {
            // A previous playback reveal must not survive a new manual pick:
            // cancelling this selector returns to the retained list offset.
            app.set_detail_episode_reveal_request(0);
            app.set_modal_episodes(false);
            app.set_stream_selector_open(true);
            // A manual pick means the episode list was visited, so any
            // deep-link back shortcut ends here (`continue_picked` sets it
            // again afterwards for its own auto-opened streams).
            app.set_detail_deep_stream(false);
            self.apply_stream_episode_context(&app, Some(&video));
            self.clear_streams();
            self.set_stream_hint(Some(StreamHint::Fixed("Loading streams…")));
            // Streams render inside the Episodes tab for series.
            app.set_detail_tab(3);
            // The picked episode can live on another page (Home's resume row):
            // move the pager there first, so the row model below matches the
            // index. kb state and row lookups are page-local.
            let local_index = self.episode_page_for_index(index);
            // Keyboard position sync (uniform for mouse + keyboard picks;
            // Slint click handlers only clear kb_active).
            app.set_detail_kb_ci(2);
            app.set_detail_kb_ep(local_index as i32);
            app.set_detail_kb_s(0);
            // Prefer a ready episode thumbnail without first resizing the
            // poster it replaces. Large cached images are resized on a worker,
            // so opening the selector never waits for a Triangle resample.
            // Settings → Home "Episode artwork while loading" off keeps the poster.
            let episode_art = active_cache_settings().player_episode_artwork;
            let pixels = app
                .get_episode_rows()
                .row_data(local_index)
                .filter(|row| episode_art && row.has_thumb)
                .and_then(|row| row.thumb.to_rgba8())
                .or_else(|| app.get_selected_poster().to_rgba8());
            app.set_player_poster(Image::default());
            if let Some(pixels) = pixels {
                let settings = active_cache_settings();
                let maximum =
                    ImageRecipe::resolve(ImageUse::PlayerEpisodeBackdrop, &settings).max_side;
                if maximum
                    .is_some_and(|side| side > 0 && pixels.width().max(pixels.height()) > side)
                {
                    preview_work = Some((pixels, settings, image_settings_revision()));
                } else {
                    app.set_player_poster(Image::from_rgba8(pixels));
                }
            }
        }
        // Use the cached thumbnail when ready, then upgrade through the player's recipe.
        if let Some(url) = video.thumbnail.clone() {
            let series_id = self
                .shared
                .lock()
                .unwrap()
                .modal_item
                .as_ref()
                .map(|item| item.id.clone());
            if let Some(series_id) = series_id {
                self.load_player_episode_backdrop(series_id, video.id, url);
            }
        }
        self.start_stream_search(request_id);
        self.party_bind_picker();
        if let Some((pixels, settings, revision)) = preview_work {
            self.resize_player_episode_preview(pixels, settings, revision);
        }
    }

    fn resize_player_episode_preview(
        &self,
        pixels: SharedPixelBuffer<Rgba8Pixel>,
        settings: CacheSettings,
        image_revision: u64,
    ) {
        let request = {
            let state = self.shared.lock().unwrap();
            let Some(modal) = state.modal_item.as_ref() else {
                return;
            };
            EpisodePreviewRequest {
                open_token: modal.open_token.clone(),
                episode_id: modal.request_id.clone(),
                stream_generation: state.stream_generation,
                image_revision,
            }
        };
        let bridge = self.clone();
        // Both the resize and completion carry the originating profile.
        thread::Builder::new()
            .name("episode-preview".into())
            .spawn(move || {
                let pixels = player_episode_preview(&pixels, &settings);
                let _ = profiles::invoke_from_event_loop(move || {
                    let Some(app) = bridge.app() else { return };
                    let state = bridge.shared.lock().unwrap();
                    let current = request.accepts(
                        &state,
                        image_settings_revision(),
                        app.get_player_poster().size().width > 0,
                    );
                    drop(state);
                    if current {
                        app.set_player_poster(Image::from_rgba8(pixels));
                    }
                });
            })
            .expect("spawn episode preview resize");
    }

    fn load_player_episode_backdrop(&self, series_id: String, episode_id: String, url: String) {
        // The loading screen keeps the series poster when episode artwork is
        // off (Settings → Home, "Episode artwork while loading").
        if !nova_config::active_cache_settings().player_episode_artwork {
            return;
        }
        {
            let state = self.shared.lock().unwrap();
            if state
                .modal_item
                .as_ref()
                .is_some_and(|m| spoiler::hidden(&state, &m.type_, &series_id, &episode_id))
            {
                return;
            }
        }
        let token = self
            .shared
            .lock()
            .unwrap()
            .modal_item
            .as_ref()
            .filter(|item| item.id == series_id)
            .map(|item| item.open_token.clone());
        let Some(token) = token else { return };
        let bridge = self.clone();
        let revision = image_settings_revision();
        let requested_url = url.clone();
        net::fetch_image(url, ImageUse::PlayerEpisodeBackdrop, move |pixels| {
            let Some(pixels) = pixels else { return };
            let _ = crate::app::profiles::invoke_from_event_loop(move || {
                let state = bridge.shared.lock().unwrap();
                let current = state.modal_item.as_ref().is_some_and(|item| {
                    !spoiler::hidden(&state, &item.type_, &series_id, &episode_id)
                        && Arc::ptr_eq(&item.open_token, &token)
                        && item.id == series_id
                        && item.request_id == episode_id
                        && item.videos.iter().any(|video| {
                            video.id == episode_id
                                && video.thumbnail.as_deref() == Some(&requested_url)
                        })
                });
                drop(state);
                if current
                    && image_settings_revision() == revision
                    && let Some(app) = bridge.app()
                {
                    app.set_player_poster(Image::from_rgba8(pixels));
                }
            });
        });
    }

    /// Main thread: go back from an episode's streams to the episode list.
    pub(super) fn episodes_back(&self) {
        self.player.release_window_transition();
        self.cancel_season_download();
        self.cancel_watch_now();
        let is_episodic = {
            let state = self.shared.lock().unwrap();
            state
                .modal_item
                .as_ref()
                .map(|m| !catalog_detail::seasons(&state, m).is_empty())
                .unwrap_or(false)
        };
        if !is_episodic {
            return;
        }
        if let Some(app) = self.app() {
            app.set_modal_episodes(true);
            app.set_stream_selector_open(false);
            // The episode list is on screen now, so a deep-link back shortcut
            // no longer applies (system back returns here from new streams).
            app.set_detail_deep_stream(false);
            self.apply_stream_episode_context(&app, None);
            self.clear_streams();
            self.set_stream_hint(None);
            // Reveal the Episodes tab underneath the fullscreen selector.
            app.set_detail_tab(3);
            app.set_detail_kb_zone(3);
            app.set_detail_kb_ci(2);
        }
    }

    /// Reveal the "Up next" episode (what Resume/Start plays now), falling
    /// back to the last observed one when nothing is left to watch. Clear a
    /// stale filter so the revealed episode cannot remain hidden.
    fn reveal_up_next_episode(&self) {
        let Some(app) = self.app() else { return };
        let selection = {
            let mut state = self.shared.lock().unwrap();
            let Some(modal) = state.modal_item.as_ref() else {
                return;
            };
            let video = up_next_episode(&state, modal)
                .or_else(|| last_watched_episode(&state, modal).cloned());
            video.and_then(|video| {
                let modal = state.modal_item.as_ref()?;
                let visible = catalog_detail::seasons(&state, modal);
                let season_index = if state.catalog_detail.active() {
                    0
                } else {
                    visible
                        .iter()
                        .position(|season| Some(*season) == video.season)?
                };
                let index = catalog_detail::episodes(&state, modal, *visible.get(season_index)?)
                    .iter()
                    .position(|v| v.id == video.id)?;
                let modal = state.modal_item.as_mut()?;
                modal.season_index = season_index;
                modal.episode_page = index / EPISODE_PAGE_SIZE;
                Some((season_index, index % EPISODE_PAGE_SIZE))
            })
        };
        if let Some((season_index, local_index)) = selection {
            app.set_episode_filter(SharedString::default());
            app.set_season_combo_idx(season_index as i32);
            self.refresh_episode_rows();
            self.apply_season_cards();
            app.set_detail_kb_ep(local_index as i32);
        }
        app.set_detail_episode_reveal_request(app.get_detail_episode_reveal_request() + 1);
    }

    /// A player opened from Detail returns to the watched episode in its list.
    /// Home shortcuts retain their own return route.
    pub(super) fn restore_detail_after_playback(&self) {
        if let Some(app) = self.app()
            && app.get_modal_visible()
            && !app.get_detail_deep_stream()
            && !app.get_episode_context().is_empty()
        {
            self.episodes_back();
            self.reveal_up_next_episode();
        }
    }

    /// Detail tab bar: 0 = Overview, 3 = Episodes (1/2 are addon-less stubs).
    /// The episode list remains on this tab underneath its stream selector.
    pub(super) fn detail_tab_picked(&self, tab: i32) {
        self.cancel_season_download();
        self.cancel_watch_now();
        let Some(app) = self.app() else {
            return;
        };
        if tab == 4 && app.get_in_library() {
            self.tracking_show();
            return;
        }
        if app.get_tracking_open() {
            self.tracking_close();
        }
        // 5 (Cast & crew) and 6 (More like this) are the wide layouts' split
        // of the Overview extras.
        let tab = match tab {
            3 if !app.get_detail_is_movie() => 3,
            5 | 6 => tab,
            _ => 0,
        };
        app.set_detail_tab(tab);
        app.set_detail_kb_tab(tab);
        if tab == 0 || tab == 6 {
            self.load_detail_similar();
            self.load_detail_age_rating();
        }
    }

    /// Episode filter box: re-render the (filtered) rows + thumbnails.
    pub(super) fn episode_filter_changed(&self, text: SharedString) {
        self.cancel_watch_now();
        self.reset_episode_page();
        if let Some(app) = self.app() {
            app.set_episode_filter(text);
            app.set_detail_kb_ci(1);
            app.set_detail_kb_ep(0);
        }
        self.refresh_episode_rows();
    }
}

#[cfg(test)]
mod source_lookup_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod episode_artwork_tests {
    use super::*;
    #[test]
    fn episode_artwork_survives_native_only_refresh_without_moving_to_other_ids() {
        let cached = vec![Video {
            id: "anikoto:ep:part2-one".into(),
            season: Some(2),
            episode: Some(14),
            thumbnail: Some("https://images.example/14.jpg".into()),
            ..Default::default()
        }];
        let mut fresh = vec![
            Video {
                id: cached[0].id.clone(),
                season: Some(1),
                episode: Some(1),
                ..Default::default()
            },
            Video {
                id: "anikoto:ep:different-part-one".into(),
                season: Some(1),
                episode: Some(1),
                ..Default::default()
            },
        ];
        retain_episode_artwork(&mut fresh, &cached);
        assert_eq!(fresh[0].thumbnail, cached[0].thumbnail);
        assert_eq!(fresh[0].season, Some(1));
        assert_eq!(fresh[0].episode, Some(1));
        assert!(fresh[0].extra.is_empty()); // no stale stream aliases restored
        assert!(fresh[1].thumbnail.is_none());
        fresh[0].thumbnail = Some("https://images.example/new.jpg".into());
        retain_episode_artwork(&mut fresh, &cached);
        assert_eq!(
            fresh[0].thumbnail.as_deref(),
            Some("https://images.example/new.jpg")
        );
    }
}

#[cfg(all(test, feature = "desktop"))]
mod series_open_tests;

#[cfg(test)]
mod player_art_resolution_tests {
    use super::*;

    /// Isolate the exact CPU resample formerly done by episode selection.
    /// Explicitly include Original: it is the default and only clones pixels,
    /// so moving a resize to a worker cannot improve that case.
    #[test]
    #[ignore = "informational cached artwork resize timings; no CI frame threshold"]
    fn measure_cached_player_preview_resize_cost() {
        for (name, width, height, maximum) in [
            ("default-thumbnail-original", 360, 202, None),
            ("default-poster-original", 480, 720, None),
            ("thumbnail-cap-240", 640, 360, Some(240)),
            ("large-thumbnail-cap-720", 1920, 1080, Some(720)),
            ("large-poster-cap-720", 1440, 2160, Some(720)),
        ] {
            let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
            for (index, pixel) in pixels.make_mut_slice().iter_mut().enumerate() {
                *pixel = Rgba8Pixel::new((index % 251) as u8, (index % 239) as u8, 80, 255);
            }
            let settings = CacheSettings {
                player_episode_backdrop_max_side: maximum,
                ..CacheSettings::default()
            };
            // Discard one warm-up so allocator/code page initialization does
            // not dominate the reported median of the actual resample.
            std::hint::black_box(player_episode_preview(&pixels, &settings));
            let mut timings = Vec::new();
            for _ in 0..9 {
                let started = std::time::Instant::now();
                let preview = std::hint::black_box(player_episode_preview(
                    std::hint::black_box(&pixels),
                    std::hint::black_box(&settings),
                ));
                timings.push(started.elapsed().as_nanos());
                assert!(
                    preview.width().max(preview.height()) <= maximum.unwrap_or(width.max(height))
                );
            }
            timings.sort_unstable();
            println!(
                "PLAYER_PREVIEW_RESIZE case={name} source={width}x{height} maximum={maximum:?} median_ns={} min_ns={} max_ns={} debug_assertions={}",
                timings[timings.len() / 2],
                timings[0],
                timings[timings.len() - 1],
                cfg!(debug_assertions),
            );
        }
    }

    #[test]
    fn player_preview_obeys_all_presets_and_original_without_upscaling() {
        let source = SharedPixelBuffer::<Rgba8Pixel>::new(640, 360);
        for maximum in nova_config::IMAGE_RESOLUTION_PRESETS
            .iter()
            .copied()
            .map(Some)
            .chain([None])
        {
            let settings = CacheSettings {
                player_episode_backdrop_max_side: maximum,
                ..CacheSettings::default()
            };
            let preview = player_episode_preview(&source, &settings);
            let longest = maximum.unwrap_or(640).min(640);
            assert_eq!(preview.width(), longest);
            assert!(
                (preview.height() as f64 / preview.width() as f64 - 360.0 / 640.0).abs() < 0.005
            );
            assert_eq!(
                preview.as_bytes().len(),
                preview.width() as usize * preview.height() as usize * 4
            );
        }
    }
}
