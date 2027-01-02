//! Discover catalog: fetching, pagination, prefetching and pickers.
use super::*;
use nova_config::{CatalogGroupingKey, CatalogGroupingMode, CatalogSurface};
use nova_providers::catalog_grouping::SourceIdentity;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

mod library_metadata;
mod search_filters;
mod search_history;
mod search_projection;
mod search_ranking;
mod search_results;

#[cfg(test)]
use library_metadata::*;
use search_filters::*;
use search_history::*;
use search_projection::*;
pub(super) use search_projection::{
    SearchProjectionProcessor, SearchProjectionQueue, SearchProjectionRequest, SearchProjectionView,
};
use search_ranking::*;
use search_results::*;

const GROUPING_BACKFILL_PAGES: usize = 3;
const GROUPING_VISIBLE_TARGET: usize = 24;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PageStop {
    #[default]
    Ready,
    Empty,
    Repeated,
    Failed,
    Budget,
}

#[derive(Default)]
pub(super) struct PageState {
    key: Option<CatalogGroupingKey>,
    fingerprints: HashSet<String>,
    stop: PageStop,
    pages_in_wave: usize,
    visible_first: usize,
    visible_last: usize,
    mode: CatalogGroupingMode,
}

impl PageState {
    /// Bound intake retries to the reported viewport or its initial 32-card window.
    pub(super) fn poster_retry_range(&self, row_count: usize) -> std::ops::RangeInclusive<usize> {
        let first = self.visible_first.min(row_count.saturating_sub(1));
        let last = if self.visible_last > first {
            self.visible_last
        } else {
            first.saturating_add(31)
        };
        first
            ..=last
                .min(row_count.saturating_sub(1))
                .min(first.saturating_add(poster_intake::VISIBLE - 1))
    }

    fn accept(&mut self, key: CatalogGroupingKey, page: &[MetaPreview], append: bool) -> bool {
        if !append {
            *self = Self {
                key: Some(key),
                ..Default::default()
            };
        }
        self.pages_in_wave += 1;
        if page.is_empty() {
            self.stop = PageStop::Empty;
            return false;
        }
        let mut identities: Vec<_> = page.iter().map(catalog_source_identity).collect();
        identities.sort();
        identities.dedup();
        let fingerprint = nova_providers::catalog_grouping::projection_fingerprint(&identities);
        if !self.fingerprints.insert(fingerprint) {
            self.stop = PageStop::Repeated;
            return false;
        }
        self.stop = PageStop::Ready;
        true
    }

    fn resume(&mut self) -> bool {
        if !matches!(self.stop, PageStop::Budget | PageStop::Failed) {
            return false;
        }
        self.stop = PageStop::Ready;
        self.pages_in_wave = 0;
        true
    }

    fn should_backfill(
        &mut self,
        mode: CatalogGroupingMode,
        visible: usize,
        old_visible: usize,
        new_page: bool,
    ) -> bool {
        if self.mode != mode {
            self.mode = mode;
            if self.stop == PageStop::Budget {
                self.stop = PageStop::Ready;
            }
            self.pages_in_wave = self.pages_in_wave.min(1);
        }
        if mode == CatalogGroupingMode::Original
            || self.stop != PageStop::Ready
            || visible >= GROUPING_VISIBLE_TARGET
                && !(new_page && visible <= old_visible || !new_page && visible < old_visible)
        {
            return false;
        }
        if self.pages_in_wave >= GROUPING_BACKFILL_PAGES {
            self.stop = PageStop::Budget;
            false
        } else {
            true
        }
    }

    fn paused(&self) -> bool {
        self.stop == PageStop::Budget
    }
    fn terminal(&self) -> bool {
        matches!(self.stop, PageStop::Empty | PageStop::Repeated)
    }
}

fn selected_catalog_key(state: &Shared) -> Option<CatalogGroupingKey> {
    let type_ = state.type_defs.get(state.chosen_type)?;
    let catalog = type_.catalogs.get(state.chosen_catalog)?;
    Some(CatalogGroupingKey {
        addon_url: catalog.addon_url.clone(),
        type_: type_.type_.clone(),
        catalog_id: catalog.id.clone(),
        surface: CatalogSurface::Discover,
    })
}

fn catalog_source_identity(preview: &MetaPreview) -> SourceIdentity {
    SourceIdentity {
        addon_url: preview
            .extra
            .get("novaSourceUrl")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .into(),
        media_type: preview.type_.clone(),
        id: preview.id.clone(),
    }
}

fn append_catalog_raw(raw: &mut Vec<MetaPreview>, page: Vec<MetaPreview>) {
    let mut seen: HashSet<_> = raw.iter().map(catalog_source_identity).collect();
    raw.extend(
        page.into_iter()
            .filter(|preview| seen.insert(catalog_source_identity(preview))),
    );
}

#[derive(Clone)]
struct CatalogAnchor {
    index: usize,
    display_key: String,
    members: Vec<SourceIdentity>,
    season: Option<u32>,
}

fn locate_catalog_anchor(
    anchor: &CatalogAnchor,
    projected: &[(String, Vec<SourceIdentity>, Option<u32>)],
) -> usize {
    projected
        .iter()
        .position(|(key, _, _)| *key == anchor.display_key)
        .or_else(|| {
            projected.iter().position(|(_, members, season)| {
                *season == anchor.season
                    && members.iter().any(|member| anchor.members.contains(member))
            })
        })
        .or_else(|| {
            projected.iter().position(|(_, members, _)| {
                members.iter().any(|member| anchor.members.contains(member))
            })
        })
        .unwrap_or_else(|| anchor.index.min(projected.len().saturating_sub(1)))
}

fn visible_search_poster_identities(
    previews: &[MetaPreview],
    fetch: &[(usize, String)],
    row_ids: &HashMap<usize, String>,
) -> HashMap<usize, (String, String)> {
    fetch
        .iter()
        .filter_map(|(index, _)| {
            let preview = previews.get(*index)?;
            (row_ids.get(index).is_some_and(|id| id == &preview.id))
                .then(|| (*index, (preview.type_.clone(), preview.id.clone())))
        })
        .collect()
}

impl Bridge {
    pub(super) fn load_catalog(&self) {
        // Reset pagination state for a fresh catalog selection.
        {
            let mut state = self.shared.lock().unwrap();
            state.next_skip = 0;
            state.catalog_exhausted = false;
            state.loading_more = false;
            state.catalog_page = PageState::default();
        }
        if let Some(app) = self.app() {
            app.set_loading_more(false);
            app.set_can_load_more(false);
            app.set_discover_pagination_paused(false);
            app.set_discover_pagination_hint(SharedString::default());
        }
        self.fetch_catalog_page(false);
    }

    /// Endless-scroll: fetch the next page of the current catalog.
    /// Unload card posters outside the keep window (Discover, or Library
    /// when `library`), and (pre)fetch unloaded ones inside the reported
    /// fetch window — which the Slint grids already expand to visible ±2
    /// rows, i.e. one or two rows above/below the viewport.
    /// Keeps marathon endless-scroll sessions flat: card *metadata* stays
    /// (tiny), only the posters (CPU pixels + GPU textures) cycle. Missing
    /// posters reload from the disk / browser cache, not the network.
    ///
    /// The keep window is wider than the fetch window by
    /// `UNLOAD_EXTRA_CARDS` on each side (hysteresis), so preloaded rows
    /// are not blanked the moment the viewport jitters. Fetches run
    /// nearest-to-viewport-center first so the closest preload wins.
    pub(super) fn visible_range(&self, library: bool, first: i32, last: i32) {
        let app = match self.app() {
            Some(a) => a,
            None => return,
        };
        let searching = !library && app.get_discover_search_open();
        let model = if library {
            app.get_library()
        } else if searching {
            app.get_search_results()
        } else {
            app.get_catalog()
        };
        let len = model.row_count();
        if len == 0 {
            return;
        }
        let f = first.max(0) as usize;
        let l = (last.max(0) as usize).min(len.saturating_sub(1));
        if f > l {
            return;
        }
        if library {
            self.library_poster_visible_range(f, l);
            return;
        }
        if !library && !searching {
            {
                let mut state = self.shared.lock().unwrap();
                state.catalog_page.visible_first = f;
                state.catalog_page.visible_last = l;
            }
            self.schedule_visible_catalog_grouping();
        }
        let keep_f = f.saturating_sub(UNLOAD_EXTRA_CARDS);
        let keep_l = (l + UNLOAD_EXTRA_CARDS).min(len.saturating_sub(1));
        let mut blank: Vec<usize> = Vec::new();
        let mut fetch: Vec<(usize, String)> = Vec::new();
        let mut search_row_ids: HashMap<usize, String> = HashMap::new();
        for i in 0..len {
            let row = model.row_data(i);
            let loaded = row.as_ref().map(|c| c.is_loaded).unwrap_or(false);
            if i < keep_f || i > keep_l {
                if loaded {
                    blank.push(i);
                }
            } else if i >= f
                && i <= l
                && !loaded
                && let Some(card) = row
                && !card.poster_path.is_empty()
            {
                fetch.push((i, card.poster_path.to_string()));
                if searching {
                    search_row_ids.insert(i, card.id.to_string());
                }
            }
        }
        let unloaded = !blank.is_empty();
        for i in blank {
            if library {
                app.invoke_clear_library_poster(i as i32, Image::default());
            } else if searching {
                app.invoke_clear_search_card_poster(i as i32, Image::default());
            } else {
                app.invoke_clear_card_poster(i as i32, Image::default());
            }
        }
        // Nearest-to-center first: the row the user is most likely to scroll
        // into next decodes first (matters on desktop where far-away jobs
        // may already fill the background queue, and on Android where the
        // browser caps parallel fetches).
        if !fetch.is_empty() {
            let center = f + (l - f) / 2;
            fetch.sort_by_key(|(i, _)| i.abs_diff(center));
        }
        if searching && !fetch.is_empty() {
            // Snapshot only identities for cards that are about to be fetched.
            // Search previews can carry arbitrary addon JSON in `extra`, so a
            // full result-list clone on every scroll callback is needlessly
            // expensive. Matching row identities also drops stale candidates.
            let (generation, mut candidates) = {
                let state = self.shared.lock().unwrap();
                let candidates = visible_search_poster_identities(
                    &state.search_previews,
                    &fetch,
                    &search_row_ids,
                );
                (state.search_generation, candidates)
            };
            for (index, url) in fetch {
                if let Some((type_, id)) = candidates.remove(&index) {
                    self.fetch_search_card_poster(type_, id, url, generation);
                }
            }
        } else if !searching {
            let batch = poster_intake::Batch::default();
            for (i, url) in fetch {
                self.fetch_card_poster(&batch, library, i, url);
            }
            self.pump_poster_intake();
        }
        // Unloaded images were just dropped — trim on throttled scroll
        // jumps only (the Slint side already gates frequency).
        if unloaded {
            trim_heap();
        }
    }

    pub(super) fn load_more(&self) {
        if self.app().is_some_and(|app| app.get_discover_search_open()) {
            self.load_more_search();
            return;
        }
        let (skip, supports_skip, exhausted) = {
            let state = self.shared.lock().unwrap();
            (
                state.next_skip,
                {
                    let ty = state.type_defs.get(state.chosen_type);
                    let cat = ty.and_then(|t| t.catalogs.get(state.chosen_catalog));
                    cat.is_some_and(|c| c.supports_skip)
                },
                state.catalog_exhausted,
            )
        };
        if exhausted || (!supports_skip && skip > 0) {
            return;
        }
        // loading_more is set synchronously below; the async fetch clears it
        // on completion, so duplicate calls while in-flight are no-ops.
        {
            let mut state = self.shared.lock().unwrap();
            if state.loading_more || state.catalog_page.paused() {
                return;
            }
            state.catalog_page.pages_in_wave = 0;
            state.loading_more = true;
        }
        if let Some(app) = self.app() {
            app.set_loading_more(true);
        }
        self.fetch_catalog_page(skip > 0);
    }

    /// Core fetch: builds URLs (with `skip` extra when appending), fetches
    /// from all matching addons in parallel, and applies the merged result.
    pub(super) fn fetch_catalog_page(&self, append: bool) {
        if profile_policy::restricted() && !profile_policy::management_browsing() {
            let previews = profile_policy::local_previews("");
            if let Some(app) = self.app() {
                app.set_catalog(
                    Rc::new(VecModel::from(
                        previews.iter().map(search_media_card).collect::<Vec<_>>(),
                    ))
                    .into(),
                );
                app.set_loading_more(false);
                app.set_can_load_more(false);
            }
            self.shared.lock().unwrap().previews = previews;
            return;
        }
        let (urls, type_, catalog_id, genre, skip, generation) = {
            let state = self.shared.lock().unwrap();
            if state.chosen_type >= state.type_defs.len() {
                drop(state);
                self.cancel_catalog_page();
                return;
            }
            let ty = &state.type_defs[state.chosen_type];
            if state.chosen_catalog >= ty.catalogs.len() {
                drop(state);
                self.cancel_catalog_page();
                return;
            }
            let cat = &ty.catalogs[state.chosen_catalog];

            // Determine which addon URL(s) to fetch from.
            let urls: Vec<String> = if state.chosen_addon == usize::MAX {
                // "All addons" — find the addon that owns this catalog.
                state
                    .installed
                    .iter()
                    .filter(|a| a.enabled && a.url == cat.addon_url)
                    .map(|a| a.url.clone())
                    .collect()
            } else if state.chosen_addon < state.installed.len() {
                vec![state.installed[state.chosen_addon].url.clone()]
            } else {
                drop(state);
                self.cancel_catalog_page();
                return;
            };

            let generation = if append {
                self.catalog_gen.load(Ordering::Relaxed)
            } else {
                let new_gen = self.catalog_gen.fetch_add(1, Ordering::Relaxed) + 1;
                self.catalog_gen.store(new_gen, Ordering::Relaxed);
                self.poster_intake.invalidate();
                new_gen
            };

            (
                urls,
                ty.type_.clone(),
                cat.id.clone(),
                state.chosen_genre.clone(),
                if append { state.next_skip } else { 0 },
                generation,
            )
        };

        self.shared.lock().unwrap().loading_more = true;
        if let Some(app) = self.app() {
            app.set_loading_more(true);
            app.set_can_load_more(false);
        }

        // Build the endpoint URLs on the main thread (pure URL math), then
        // fetch from all matching addons in parallel and merge.
        let fetch_urls: Vec<(String, String)> = urls
            .iter()
            .filter_map(|url| {
                let addon = Addon::new(url).ok()?;
                let mut extra: Vec<(&str, String)> = if genre.is_empty() {
                    vec![]
                } else {
                    vec![("genre", genre.clone())]
                };
                if append && skip > 0 {
                    extra.push(("skip", skip.to_string()));
                }
                let extra_refs: Vec<(&str, &str)> =
                    extra.iter().map(|(k, v)| (*k, v.as_str())).collect();
                Some((
                    url.clone(),
                    addon.catalog_url(&type_, &catalog_id, &extra_refs),
                ))
            })
            .collect();

        let bridge = self.clone();
        crate::web_log(&format!(
            "nova: loading catalog (skip={skip}, append={append}) from {} addon(s)",
            fetch_urls.len()
        ));
        if fetch_urls.is_empty() {
            let bridge2 = bridge.clone();
            let _ = crate::app::profiles::invoke_from_event_loop(move || {
                bridge2.apply_catalog_page(generation, Vec::new(), append, &HashMap::new());
            });
            return;
        }

        let results = Arc::new(Mutex::new(Vec::<MetaPreview>::new()));
        let remaining = Arc::new(AtomicUsize::new(fetch_urls.len()));
        let failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        for (owner, url) in fetch_urls {
            let bridge = bridge.clone();
            let results = results.clone();
            let remaining = remaining.clone();
            let failed = failed.clone();
            let page_type = type_.clone();
            net::fetch_bytes(url, move |result| {
                if let Ok(bytes) = result
                    && let Ok(mut metas) = Addon::parse_catalog(&bytes)
                {
                    for preview in &mut metas {
                        preview
                            .extra
                            .insert("novaSourceUrl".into(), serde_json::json!(owner));
                    }
                    results.lock().unwrap().extend(metas);
                } else {
                    failed.store(true, Ordering::SeqCst);
                }
                // Last continuation home merges onto the UI thread.
                if remaining.fetch_sub(1, Ordering::SeqCst) == 1 {
                    let all = std::mem::take(&mut *results.lock().unwrap());
                    let posters = saved_posters(&all, &page_type);
                    let bridge2 = bridge.clone();
                    let _ = crate::app::profiles::invoke_from_event_loop(move || {
                        if failed.load(Ordering::SeqCst) {
                            bridge2.catalog_page_failed(generation, append);
                        } else {
                            bridge2.apply_catalog_page(generation, all, append, &posters);
                        }
                    });
                }
            });
        }
    }

    fn cancel_catalog_page(&self) {
        // Invalid selections also invalidate any response from the old source.
        self.catalog_gen.fetch_add(1, Ordering::Relaxed);
        self.poster_intake.invalidate();
        self.shared.lock().unwrap().loading_more = false;
        if let Some(app) = self.app() {
            app.set_loading_more(false);
            app.set_can_load_more(false);
        }
    }

    /// Failed batches leave the cursor intact so scrolling can retry the page.
    fn catalog_page_failed(&self, generation: u64, append: bool) {
        if generation != self.catalog_gen.load(Ordering::Relaxed) {
            return;
        }
        {
            let mut state = self.shared.lock().unwrap();
            state.loading_more = false;
            state.catalog_page.stop = PageStop::Failed;
            if !append {
                // A fresh selection failed: the grid must not keep showing
                // (and opening) the previous catalog under the new label.
                state.previews.clear();
                state.catalog_raw.clear();
            }
        }
        if !append && let Some(app) = self.app() {
            app.set_catalog(Rc::new(VecModel::<MediaCard>::from(vec![])).into());
        }
        self.refresh_catalog_pagination_ui();
    }

    #[cfg(test)]
    pub(super) fn apply_catalog(&self, generation: u64, metas: Vec<MetaPreview>, append: bool) {
        let type_ = selected_catalog_key(&self.shared.lock().unwrap())
            .map(|key| key.type_)
            .unwrap_or_default();
        let posters = saved_posters(&metas, &type_);
        self.apply_catalog_page(generation, metas, append, &posters);
    }

    /// Main thread: raw page accounting precedes every display projection.
    /// `posters` were read by the fetch worker (`saved_posters`).
    fn apply_catalog_page(
        &self,
        generation: u64,
        mut metas: Vec<MetaPreview>,
        append: bool,
        posters: &SavedPosters,
    ) {
        if generation != self.catalog_gen.load(Ordering::Relaxed) {
            return;
        }
        let (key, accepted, old_visible_count) = {
            let mut state = self.shared.lock().unwrap();
            let Some(key) = selected_catalog_key(&state) else {
                return;
            };
            let old_visible_count = state.previews.len();
            for meta in &mut metas {
                if meta.type_.is_empty() {
                    meta.type_ = key.type_.clone();
                }
                // Ownership comes from the selected installed catalog, never
                // from provider-supplied display labels or extension claims.
                meta.extra
                    .insert("novaSourceUrl".into(), serde_json::json!(key.addon_url));
                reuse_discover_poster(
                    meta,
                    posters
                        .get(&(meta.type_.clone(), meta.id.clone()))
                        .map(String::as_str),
                    &state.entries,
                );
            }
            let raw_count = metas.len();
            if !append {
                state.catalog_raw.clear();
                state.next_skip = 0;
            }
            let accepted = state.catalog_page.accept(key.clone(), &metas, append);
            state.next_skip = state.next_skip.saturating_add(raw_count);
            if accepted {
                append_catalog_raw(&mut state.catalog_raw, metas);
            }
            state.catalog_exhausted = state.catalog_page.terminal();
            state.catalog_gen = generation;
            state.loading_more = false;
            (key, accepted, old_visible_count)
        };
        if accepted || !append {
            self.publish_catalog_projection(&key, !append);
        }
        self.refresh_catalog_pagination_ui();
        if accepted {
            self.backfill_grouped_catalog(old_visible_count, true);
        }
        trim_heap();
    }

    pub(super) fn continue_catalog_pagination(&self) {
        {
            let mut state = self.shared.lock().unwrap();
            if state.loading_more || !state.catalog_page.resume() {
                return;
            }
        }
        self.load_more();
    }

    fn refresh_catalog_pagination_ui(&self) {
        let Some(app) = self.app() else {
            return;
        };
        let (loading, can_load, paused, stop) = {
            let state = self.shared.lock().unwrap();
            let supports_skip = state
                .type_defs
                .get(state.chosen_type)
                .and_then(|type_| type_.catalogs.get(state.chosen_catalog))
                .is_some_and(|catalog| catalog.supports_skip);
            let paused = matches!(state.catalog_page.stop, PageStop::Budget | PageStop::Failed);
            (
                state.loading_more,
                supports_skip && !state.catalog_exhausted && !paused && !state.loading_more,
                paused,
                state.catalog_page.stop,
            )
        };
        app.set_loading_more(loading);
        app.set_can_load_more(can_load);
        app.set_discover_pagination_paused(paused);
        app.set_discover_pagination_hint(
            text::tr(match stop {
                PageStop::Budget => {
                    "More source pages are available. Continue browsing to load another batch."
                }
                PageStop::Failed => "This catalog page could not be loaded. Continue to retry.",
                PageStop::Repeated => "This addon repeated an earlier page.",
                _ => "",
            })
            .into(),
        );
    }

    fn capture_catalog_anchor(
        &self,
        previews: &[MetaPreview],
        index: usize,
    ) -> Option<CatalogAnchor> {
        let preview = previews.get(index)?;
        let context = self.catalog_grouping_display_context(preview);
        Some(CatalogAnchor {
            index,
            display_key: catalog_grouping::display_key(preview),
            members: context.as_ref().map_or_else(
                || vec![catalog_source_identity(preview)],
                |context| context.members.clone(),
            ),
            season: context.and_then(|context| context.canonical_season),
        })
    }

    fn publish_catalog_projection(&self, key: &CatalogGroupingKey, fresh: bool) {
        let Some(app) = self.app() else {
            return;
        };
        let (raw, old, first, generation) = {
            let state = self.shared.lock().unwrap();
            if state.catalog_page.key.as_ref() != Some(key)
                || selected_catalog_key(&state).as_ref() != Some(key)
            {
                return;
            }
            (
                state.catalog_raw.clone(),
                state.previews.clone(),
                state.catalog_page.visible_first,
                self.catalog_gen.load(Ordering::Relaxed),
            )
        };
        // Snapshot old membership before common projection replaces its action registry.
        let focus = (!fresh)
            .then(|| self.capture_catalog_anchor(&old, app.get_discover_kb_idx().max(0) as usize))
            .flatten();
        let viewport = (!fresh)
            .then(|| self.capture_catalog_anchor(&old, first))
            .flatten();
        let old_model = app.get_catalog();
        let old_pixels: Vec<_> = old
            .iter()
            .enumerate()
            .filter_map(|(index, preview)| {
                old_model
                    .row_data(index)
                    .filter(|card| card.is_loaded)
                    .map(|card| {
                        (
                            catalog_source_identity(preview),
                            catalog_grouping::canonical_season(preview),
                            preview.poster.clone().unwrap_or_default(),
                            card,
                        )
                    })
            })
            .collect();
        let projected = self.project_catalog_grouping(key, &raw);
        let contexts: Vec<_> = projected
            .iter()
            .map(|preview| {
                let context = self.catalog_grouping_display_context(preview);
                (
                    catalog_grouping::display_key(preview),
                    context.as_ref().map_or_else(
                        || vec![catalog_source_identity(preview)],
                        |context| context.members.clone(),
                    ),
                    context.and_then(|context| context.canonical_season),
                )
            })
            .collect();
        let cards: Vec<_> = projected
            .iter()
            .map(|preview| {
                let source = catalog_source_identity(preview);
                let season = catalog_grouping::canonical_season(preview);
                let url = preview.poster.clone().unwrap_or_default();
                let retained =
                    old_pixels
                        .iter()
                        .find(|(identity, previous_season, previous_url, _)| {
                            *identity == source
                                && *previous_url == url
                                && (*previous_season == season
                                    || previous_season.is_none()
                                    || season.is_none())
                        });
                MediaCard {
                    id: preview.id.as_str().into(),
                    title: preview.title().into(),
                    year: preview.year_str().unwrap_or_default().into(),
                    poster_path: url.into(),
                    poster: retained
                        .map_or_else(Image::default, |(_, _, _, card)| card.poster.clone()),
                    is_loaded: retained.is_some(),
                    badge: season.map_or_else(SharedString::default, |season| {
                        text::season_label(season).into()
                    }),
                    ..Default::default()
                }
            })
            .collect();
        let len = projected.len();
        {
            let mut state = self.shared.lock().unwrap();
            state.previews = projected.clone();
        }
        app.set_catalog(Rc::new(VecModel::from(cards)).into());
        app.set_empty_hint(text::tr("No results for this selection.").into());
        if let Some(focus) = focus {
            app.set_discover_kb_idx(locate_catalog_anchor(&focus, &contexts) as i32);
        }
        if let Some(viewport) = viewport {
            let mapped = locate_catalog_anchor(&viewport, &contexts);
            self.shared.lock().unwrap().catalog_page.visible_first = mapped;
            app.global::<nova_ui::DiscoverBridge>()
                .invoke_remap_catalog_anchor(viewport.index as i32, mapped as i32);
        }
        let mut background_saturated = false;
        let poster_batch = poster_intake::Batch::default();
        for (index, preview) in projected.iter().enumerate() {
            if let Some(_url) = preview.poster.as_ref().filter(|url| !url.trim().is_empty()) {
                if app
                    .get_catalog()
                    .row_data(index)
                    .is_some_and(|card| !card.is_loaded)
                    && !background_saturated
                {
                    background_saturated = matches!(
                        self.queue_poster_batch(
                            &poster_batch,
                            poster_intake::Surface::Catalog,
                            index,
                            false,
                            String::new(),
                        ),
                        poster_intake::Admission::DeferredCapacity
                            | poster_intake::Admission::Closed
                            | poster_intake::Admission::Obsolete
                    );
                }
            } else {
                self.recover_catalog_artwork(generation, index, "");
            }
        }
        // Refresh promotes the current viewport before the first background
        // request is dispatched, and pumps the admitted batch once.
        self.refresh_poster_intake();
        if fresh && active_cache_settings().prefetch_metadata {
            self.prefetch_background_meta(&projected, generation);
        }
        self.schedule_visible_catalog_grouping();
        crate::web_log(&format!("nova: catalog projected {len} cards"));
    }

    fn schedule_visible_catalog_grouping(&self) {
        let (key, candidates) = {
            let state = self.shared.lock().unwrap();
            let Some(key) = state
                .catalog_page
                .key
                .clone()
                .filter(|key| selected_catalog_key(&state).as_ref() == Some(key))
            else {
                return;
            };
            let first = state.catalog_page.visible_first.min(state.previews.len());
            let last = state
                .catalog_page
                .visible_last
                .saturating_add(1)
                .max(first.saturating_add(GROUPING_VISIBLE_TARGET))
                .min(state.previews.len());
            let visible: HashSet<_> = state.previews[first..last]
                .iter()
                .map(catalog_source_identity)
                .collect();
            let candidates = state
                .catalog_raw
                .iter()
                .filter(|preview| visible.contains(&catalog_source_identity(preview)))
                .take(48)
                .cloned()
                .collect::<Vec<_>>();
            (key, candidates)
        };
        self.schedule_catalog_grouping(key, &candidates);
    }

    /// Rebuild only the derived grid. Raw source order, cursor and selection survive.
    pub(super) fn reproject_catalog_grouping_discover(&self) {
        let (key, old_count) = {
            let state = self.shared.lock().unwrap();
            let Some(key) = state
                .catalog_page
                .key
                .clone()
                .filter(|key| selected_catalog_key(&state).as_ref() == Some(key))
            else {
                return;
            };
            (key, state.previews.len())
        };
        self.publish_catalog_projection(&key, false);
        self.refresh_catalog_pagination_ui();
        self.backfill_grouped_catalog(old_count, false);
    }

    fn backfill_grouped_catalog(&self, old_visible_count: usize, new_page: bool) {
        let fetch = {
            let mut state = self.shared.lock().unwrap();
            let Some(key) = state.catalog_page.key.clone() else {
                return;
            };
            let mode = state.cache_settings.catalog_grouping_mode(&key);
            let supports_skip = state
                .type_defs
                .get(state.chosen_type)
                .and_then(|type_| type_.catalogs.get(state.chosen_catalog))
                .is_some_and(|catalog| catalog.supports_skip);
            if state.loading_more
                || !supports_skip
                || state.catalog_exhausted
                || state.catalog_raw.is_empty()
            {
                false
            } else {
                let visible = state.previews.len();
                state
                    .catalog_page
                    .should_backfill(mode, visible, old_visible_count, new_page)
            }
        };
        self.refresh_catalog_pagination_ui();
        if fetch {
            self.fetch_catalog_page(true);
        }
    }

    #[cfg(test)]
    pub(super) fn catalog_poster_slot_matches(
        &self,
        generation: u64,
        index: usize,
        key: &str,
        url: &str,
    ) -> bool {
        generation == self.catalog_gen.load(Ordering::Relaxed)
            && self
                .shared
                .lock()
                .unwrap()
                .previews
                .get(index)
                .is_some_and(|preview| {
                    catalog_grouping::display_key(preview) == key
                        && preview.poster.as_deref().unwrap_or_default() == url
                })
    }

    /// Queue only the current visible window. Capacity retries always inspect
    /// the current model/profile rather than a releasing request's old viewport.
    pub(super) fn queue_visible_catalog_posters(&self) {
        let Some(app) = self.app() else { return };
        if app.get_show_home()
            || app.get_show_library()
            || app.get_more_open()
            || app.get_show_settings()
            || app.get_show_about()
            || app.get_show_calendar()
            || app.get_show_downloads()
            || app.get_player_open()
            || app.get_modal_visible()
            || app.get_profiles_require_selection()
            || app.get_discover_search_open()
        {
            return;
        }
        let _timing = perf::Timer::new("poster.visible_retry");
        let model = app.get_catalog();
        if model.row_count() == 0 {
            return;
        }
        let range = self
            .shared
            .lock()
            .unwrap()
            .catalog_page
            .poster_retry_range(model.row_count());
        let center = range.start() + (range.end() - range.start()) / 2;
        let mut indices = range.collect::<Vec<_>>();
        indices.sort_by_key(|index| index.abs_diff(center));
        let batch = poster_intake::Batch::default();
        for (index, _) in indices
            .into_iter()
            .filter_map(|index| model.row_data(index).map(|row| (index, row)))
            .filter(|(_, row)| !row.is_loaded && !row.poster_path.is_empty())
        {
            if matches!(
                self.queue_poster_batch(
                    &batch,
                    poster_intake::Surface::Catalog,
                    index,
                    true,
                    String::new(),
                ),
                poster_intake::Admission::DeferredCapacity | poster_intake::Admission::Closed
            ) {
                break;
            }
        }
    }

    pub(super) fn pick_addon(&self, label: &str) {
        // The picker model is (re)built on catalog refreshes, so it can still
        // hold the source name from before a language switch: accept both.
        let idx = if label == text::tr("All addons") || label == "All addons" {
            usize::MAX
        } else {
            let state = self.shared.lock().unwrap();
            discover_addon_indices(&state.installed)
                .into_iter()
                .find(|&index| state.installed[index].label == label)
                .unwrap_or(usize::MAX)
        };
        {
            let mut state = self.shared.lock().unwrap();
            state.chosen_addon = idx;
        }
        self.refresh_all(true);
    }

    pub(super) fn pick_type(&self, label: &str) {
        let (changed, idx) = {
            let state = self.shared.lock().unwrap();
            let idx = state
                .type_defs
                .iter()
                .position(|t| t.label == label)
                .unwrap_or(0);
            (idx != state.chosen_type, idx)
        };
        if !changed {
            return;
        }
        {
            let mut state = self.shared.lock().unwrap();
            state.chosen_type = idx;
            state.chosen_catalog = 0;
            keep_offered_genre(&mut state);
        }
        if changed {
            self.apply_selection_to_ui();
            self.load_catalog();
        }
    }

    pub(super) fn pick_catalog(&self, label: &str) {
        let (changed, idx) = {
            let state = self.shared.lock().unwrap();
            let catalog_count = state
                .type_defs
                .get(state.chosen_type)
                .map(|t| t.catalogs.len())
                .unwrap_or(0);
            let idx = state
                .type_defs
                .get(state.chosen_type)
                .and_then(|t| t.catalogs.iter().position(|c| c.label == label))
                .unwrap_or(0);
            (idx != state.chosen_catalog || catalog_count == 0, idx)
        };
        if !changed {
            return;
        }
        {
            let mut state = self.shared.lock().unwrap();
            state.chosen_catalog = idx;
            keep_offered_genre(&mut state);
        }
        if changed {
            // Only update the combo index — the model (catalog_names) hasn't
            // changed, so we must not replace it or the Dropdown loses its
            // visual selection. Genre options follow the newly chosen catalog;
            // global search availability is independent of this selection.
            if let Some(app) = self.app() {
                app.set_catalog_combo_idx(idx as i32);
            }
            self.apply_genre_selection_to_ui();
            self.apply_search_support_to_ui();
            self.load_catalog();
        }
    }

    pub(super) fn pick_genre(&self, label: &str) {
        let genre = if label == text::tr("All genres") || label == "All genres" {
            String::new()
        } else {
            label.to_string()
        };
        let changed = {
            let mut state = self.shared.lock().unwrap();
            let options = state
                .type_defs
                .get(state.chosen_type)
                .and_then(|ty| ty.catalogs.get(state.chosen_catalog))
                .map(|cat| &cat.genre_options);
            let valid = genre.is_empty() || options.is_some_and(|items| items.contains(&genre));
            if !valid || state.chosen_genre == genre {
                false
            } else {
                state.chosen_genre = genre;
                true
            }
        };
        if changed {
            self.apply_genre_selection_to_ui();
            self.load_catalog();
        }
    }

    /// Refresh just the catalog combo (after type/catalog index changes).
    pub(super) fn apply_selection_to_ui(&self) {
        let app = match self.app() {
            Some(a) => a,
            None => return,
        };
        let (type_idx, catalog_idx, catalog_names, hint, _searchable, has_grid, supports_skip) = {
            let state = self.shared.lock().unwrap();
            let type_idx = state.chosen_type;
            let catalog_idx = state.chosen_catalog.min(
                state
                    .type_defs
                    .get(state.chosen_type)
                    .map(|t| t.catalogs.len().saturating_sub(1))
                    .unwrap_or(0),
            );
            let names: Vec<SharedString> = state
                .type_defs
                .get(state.chosen_type)
                .map(|t| {
                    t.catalogs
                        .iter()
                        .map(|c| SharedString::from(&c.label))
                        .collect()
                })
                .unwrap_or_default();
            // Search is global across all enabled addons, while pagination
            // for the browse grid still belongs to the selected catalog.
            let supports_search = !build_search_targets(&state.installed).is_empty();
            let hint = if supports_search {
                text::tr("Search movies, shows…").to_string()
            } else {
                text::tr("Search your library, episodes and bookmarks.").to_string()
            };
            let supports_skip = state
                .type_defs
                .get(state.chosen_type)
                .and_then(|t| t.catalogs.get(catalog_idx))
                .map(|c| c.supports_skip)
                .unwrap_or(false);
            (
                type_idx,
                catalog_idx,
                names,
                hint,
                supports_search,
                !state.type_defs.is_empty(),
                supports_skip,
            )
        };
        app.set_catalog_names(Rc::new(VecModel::from(catalog_names)).into());
        self.apply_catalog_labels_to_ui();
        app.set_type_combo_idx(type_idx as i32);
        app.set_catalog_combo_idx(catalog_idx as i32);
        self.apply_genre_selection_to_ui();
        if has_grid {
            app.set_searchable_hint(SharedString::from(hint));
            app.set_searchable(true);
            // can_load_more is set after fetch completes; for now only mark
            // it available when the catalog supports skip.
            app.set_can_load_more(supports_skip);
        } else {
            app.set_searchable_hint(SharedString::from(""));
            app.set_searchable(true);
            app.set_can_load_more(false);
        }
    }

    /// Build the genre filter from the selected catalog's declared `genre`
    /// extra. The empty option clears the filter and remains localized.
    pub(super) fn apply_genre_selection_to_ui(&self) {
        let Some(app) = self.app() else { return };
        let (mut names, selected) = {
            let state = self.shared.lock().unwrap();
            let options = state
                .type_defs
                .get(state.chosen_type)
                .and_then(|ty| ty.catalogs.get(state.chosen_catalog))
                .map(|cat| cat.genre_options.clone())
                .unwrap_or_default();
            let selected = state.chosen_genre.clone();
            (options, selected)
        };
        let index = if names.is_empty() {
            0
        } else {
            names.insert(0, text::tr("All genres").to_string());
            if selected.is_empty() {
                0
            } else {
                names
                    .iter()
                    .position(|genre| genre == &selected)
                    .unwrap_or(0)
            }
        };
        app.set_genre_names(
            Rc::new(VecModel::from(
                names
                    .into_iter()
                    .map(SharedString::from)
                    .collect::<Vec<_>>(),
            ))
            .into(),
        );
        app.set_genre_combo_idx(index as i32);
    }

    /// Dropdown labels are separate from its values, so hiding source names
    /// cannot make two identically named catalogs select the wrong add-on.
    pub(super) fn apply_catalog_labels_to_ui(&self) {
        let Some(app) = self.app() else {
            return;
        };
        let labels = {
            let state = self.shared.lock().unwrap();
            let hide_prefix = state.chosen_addon == usize::MAX
                && !state.cache_settings.discover_catalog_addon_names;
            state
                .type_defs
                .get(state.chosen_type)
                .map(|ty| {
                    ty.catalogs
                        .iter()
                        .map(|cat| SharedString::from(catalog_display_label(cat, hide_prefix)))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        app.set_catalog_labels(Rc::new(VecModel::from(labels)).into());
        self.apply_search_filters_to_ui();
    }

    /// Refresh global-search availability without rebuilding picker models —
    /// used after addon installs/toggles.
    pub(super) fn apply_search_support_to_ui(&self) {
        let Some(app) = self.app() else {
            return;
        };
        let (hint, _searchable) = {
            let state = self.shared.lock().unwrap();
            let searchable = !build_search_targets(&state.installed).is_empty();
            let hint = if searchable {
                text::tr("Search movies, shows…").to_string()
            } else {
                text::tr("Search your library, episodes and bookmarks.").to_string()
            };
            (hint, searchable)
        };
        app.set_searchable_hint(SharedString::from(hint));
        app.set_searchable(true);
    }

    /// Rebuild localized Discover labels without changing the active catalog,
    /// query, pagination, or search-result models.
    pub(super) fn refresh_catalog_language_text(&self) {
        let Some(app) = self.app() else { return };
        // Search-only catalogs stay usable even when the browse picker is empty.
        self.apply_search_support_to_ui();

        let query = app.get_search_text();
        let search_hint = if query.trim().chars().count() >= 2 {
            text::tr("No results for this search.")
        } else {
            text::tr("Type at least 2 characters to search.")
        };
        app.set_search_empty_hint(SharedString::from(search_hint));
        self.apply_catalog_labels_to_ui();
        self.apply_genre_selection_to_ui();
        self.refresh_catalog_pagination_ui();
    }
}

#[cfg(test)]
mod scope_count_tests {
    use super::settled_scope_counts;

    #[test]
    fn numbers_stay_until_the_query_has_its_own() {
        let new = [9, 5, 4, 0, 0, 0];
        assert_eq!(
            settled_scope_counts(&[], new, false, false),
            ([-1; 6], [true; 6])
        );
        let shown = [31, 18, 6, 4, 2, 1];
        assert_eq!(
            settled_scope_counts(&shown, new, false, false),
            (shown, [true; 6])
        );
        assert_eq!(
            settled_scope_counts(&shown, new, true, false),
            (
                [31, 18, 4, 0, 0, 0],
                [true, true, false, false, false, false]
            )
        );
        assert_eq!(
            settled_scope_counts(&shown, new, false, true),
            ([31, 5, 6, 4, 2, 1], [true, false, true, true, true, true])
        );
        assert_eq!(
            settled_scope_counts(&shown, new, true, true),
            (new, [false; 6])
        );
    }
}

/// Another type or catalog keeps the chosen genre where it offers it too.
fn keep_offered_genre(state: &mut Shared) {
    let offered = state
        .type_defs
        .get(state.chosen_type)
        .and_then(|ty| ty.catalogs.get(state.chosen_catalog))
        .is_some_and(|catalog| catalog.genre_options.contains(&state.chosen_genre));
    if !offered {
        state.chosen_genre.clear();
    }
}

fn catalog_display_label(cat: &CatDef, hide_prefix: bool) -> &str {
    if hide_prefix {
        cat.label
            .strip_prefix(&format!("{} — ", cat.addon_label))
            .unwrap_or(&cat.label)
    } else {
        &cat.label
    }
}

/// A thin catalog can omit artwork that Detail/Library already knows. Prefer
/// the last metadata header, then the saved entry, retaining the native preview
/// when neither contains a usable URL. Cache identity includes media type.
/// Decoded poster URLs already saved for a page's titles, by type and ID.
type SavedPosters = HashMap<(String, String), String>;

/// One storage read per card, so this belongs on the fetch worker. Titles
/// without a type of their own take the catalog's, as the page itself does.
fn saved_posters(metas: &[MetaPreview], page_type: &str) -> SavedPosters {
    metas
        .iter()
        .filter_map(|meta| {
            let type_ = if meta.type_.is_empty() {
                page_type
            } else {
                &meta.type_
            };
            let poster = read_meta_header_for(type_, &meta.id)?.poster_url;
            (!poster.trim().is_empty()).then(|| ((type_.to_owned(), meta.id.clone()), poster))
        })
        .collect()
}

fn reuse_discover_poster(meta: &mut MetaPreview, saved: Option<&str>, entries: &[LibraryEntry]) {
    let known = saved.filter(|url| !url.trim().is_empty()).or_else(|| {
        entries
            .iter()
            .find(|entry| entry.id == meta.id && entry.type_ == meta.type_)
            .map(|entry| entry.poster_url.as_str())
            .filter(|url| !url.trim().is_empty())
    });
    if let Some(url) = known {
        meta.poster = Some(url.into());
    }
}

/// Browse can supply genre/skip extras, but has no search query. Share the
/// same eligibility rule between its source picker and catalog definitions.
pub(crate) fn browsable_catalogs(manifest: &Manifest) -> impl Iterator<Item = &addons::Catalog> {
    manifest.catalogs.iter().filter(move |catalog| {
        (manifest.resources.is_empty() || manifest.accepts("catalog", &catalog.type_, &catalog.id))
            && !catalog
                .extra
                .iter()
                .any(|extra| extra.name == "search" && extra.is_required)
    })
}

pub(crate) fn build_type_defs(
    manifest: &Manifest,
    addon_label: &str,
    addon_url: &str,
) -> Vec<TypeDef> {
    use std::collections::HashMap;

    let mut by_type: HashMap<String, Vec<&addons::Catalog>> = HashMap::new();
    for cat in browsable_catalogs(manifest) {
        by_type.entry(cat.type_.clone()).or_default().push(cat);
    }

    // Order: types as declared by the manifest first, then any extra catalog
    // types, but only types that actually have catalogs (grid needs them).
    let mut ordered: Vec<String> = Vec::new();
    for t in &manifest.types {
        if by_type.contains_key(t) && !ordered.contains(t) {
            ordered.push(t.clone());
        }
    }
    for t in by_type.keys() {
        if !ordered.contains(t) {
            ordered.push(t.clone());
        }
    }

    ordered
        .into_iter()
        .filter_map(|type_| {
            let cats = by_type.get(&type_)?;
            // Disambiguate catalog labels (a type could declare two catalogs
            // with the same display name).
            let mut counts: HashMap<String, usize> = HashMap::new();
            for c in cats {
                *counts.entry(c.name.clone()).or_insert(0) += 1;
            }
            let catalogs: Vec<CatDef> = cats
                .iter()
                .map(|c| {
                    let label = if counts[&c.name] > 1 {
                        format!("{} ({})", c.name, c.id)
                    } else {
                        c.name.clone()
                    };
                    CatDef {
                        id: c.id.clone(),
                        addon_url: addon_url.into(),
                        supports_skip: c.supports_extra("skip"),
                        genre_options: catalog_genres(c),
                        label,
                        addon_label: addon_label.to_string(),
                    }
                })
                .collect();
            Some(TypeDef {
                type_: type_.clone(),
                label: type_.clone(),
                catalogs,
            })
        })
        .collect()
}
/// Merge type_defs from the enabled addons into a single list.
/// Catalog labels are prefixed with the addon name for disambiguation.
/// Disabled addons are skipped so they never feed Discover.
pub(crate) fn build_merged_type_defs(installed: &[Installed]) -> Vec<TypeDef> {
    use std::collections::HashMap;

    let active: Vec<&Installed> = discover_addon_indices(installed)
        .into_iter()
        .map(|index| &installed[index])
        .collect();

    // Collect all (type, catalog, addon_label) triples.
    type MergedCatalog = (String, String, bool, Vec<String>, String, String);
    let mut by_type: HashMap<String, Vec<MergedCatalog>> = HashMap::new();
    for inst in &active {
        for cat in browsable_catalogs(&inst.manifest) {
            by_type.entry(cat.type_.clone()).or_default().push((
                cat.id.clone(),
                cat.name.clone(),
                cat.supports_extra("skip"),
                catalog_genres(cat),
                inst.label.clone(),
                inst.url.clone(),
            ));
        }
    }

    // Stable type order: types from the first addon first, then extras.
    let mut ordered: Vec<String> = Vec::new();
    for inst in &active {
        for t in &inst.manifest.types {
            if by_type.contains_key(t) && !ordered.contains(t) {
                ordered.push(t.clone());
            }
        }
    }
    for t in by_type.keys() {
        if !ordered.contains(t) {
            ordered.push(t.clone());
        }
    }

    ordered
        .into_iter()
        .filter_map(|type_| {
            let cats = by_type.get(&type_)?;
            // Picking resolves a label back to its catalog, so every label
            // must be unique: equal names (or two addons with one label)
            // would otherwise all select the first match.
            let base: Vec<String> = cats
                .iter()
                .map(|(_, name, _, _, addon, _)| format!("{addon} — {name}"))
                .collect();
            let count = |labels: &[String], label: &String| {
                labels.iter().filter(|other| *other == label).count()
            };
            let with_id: Vec<String> = base
                .iter()
                .zip(cats)
                .map(|(label, (id, ..))| {
                    if count(&base, label) > 1 {
                        format!("{label} ({id})")
                    } else {
                        label.clone()
                    }
                })
                .collect();
            let labels: Vec<String> = with_id
                .iter()
                .enumerate()
                .map(|(index, label)| {
                    if count(&with_id, label) > 1 {
                        let nth = with_id[..=index].iter().filter(|o| *o == label).count();
                        format!("{label} #{nth}")
                    } else {
                        label.clone()
                    }
                })
                .collect();
            let catalogs: Vec<CatDef> = cats
                .iter()
                .zip(labels)
                .map(|((id, _name, skip, genres, addon, owner), label)| CatDef {
                    id: id.clone(),
                    addon_url: owner.clone(),
                    supports_skip: *skip,
                    genre_options: genres.clone(),
                    label,
                    addon_label: addon.clone(),
                })
                .collect();
            Some(TypeDef {
                type_: type_.clone(),
                label: type_.clone(),
                catalogs,
            })
        })
        .collect()
}

pub(super) fn catalog_genres(catalog: &addons::Catalog) -> Vec<String> {
    let Some(extra) = catalog.extra.iter().find(|extra| extra.name == "genre") else {
        return Vec::new();
    };
    let choices = if extra.options.is_empty() {
        &catalog.genres
    } else {
        &extra.options
    };
    let mut seen = HashSet::new();
    choices
        .iter()
        .filter(|genre| !genre.is_empty() && seen.insert((*genre).clone()))
        .cloned()
        .collect()
}

#[cfg(test)]
mod search_publication_bench;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod poster_range_tests {
    use super::*;

    #[test]
    fn poster_retry_window_prioritizes_reported_rows_and_bounds_initial_or_stale_ranges() {
        let initial = PageState::default();
        assert_eq!(initial.poster_retry_range(320), 0..=31);
        assert_eq!(initial.poster_retry_range(5), 0..=4);
        let reported = PageState {
            visible_first: 0,
            visible_last: 8,
            ..Default::default()
        };
        assert_eq!(reported.poster_retry_range(320), 0..=8);
        let stale = PageState {
            visible_first: 999,
            visible_last: 999,
            ..Default::default()
        };
        assert_eq!(stale.poster_retry_range(4), 3..=3);
        let wide = PageState {
            visible_first: 0,
            visible_last: 319,
            ..Default::default()
        };
        assert_eq!(wide.poster_retry_range(320), 0..=127);
    }
}

#[cfg(test)]
mod library_identity_tests {
    use super::*;

    #[test]
    fn confirmed_metadata_fills_only_empty_library_names_and_posters() {
        let item: MetaItem = serde_json::from_value(serde_json::json!({
            "id": "tt0076759", "type": "movie", "name": "Star Wars",
            "poster": "https://example.invalid/poster.jpg"
        }))
        .unwrap();
        let mut blank: LibraryEntry = serde_json::from_value(serde_json::json!({
            "id": "tt0076759", "type_": "", "name": ""
        }))
        .unwrap();
        assert!(fill_library_identity(&mut blank, &item));
        assert_eq!(blank.name, "Star Wars");
        assert_eq!(blank.poster_url, "https://example.invalid/poster.jpg");
        assert!(!fill_library_identity(&mut blank, &item), "already filled");
        let mut named: LibraryEntry = serde_json::from_value(serde_json::json!({
            "id": "tt0076759", "type_": "movie", "name": "My title", "poster_url": "kept"
        }))
        .unwrap();
        assert!(!fill_library_identity(&mut named, &item), "never renames");
        assert_eq!(named.name, "My title");
        assert_eq!(named.poster_url, "kept");
    }
}
