//! The showcase: titles, artwork, logos and its slides.
use super::*;

/// Device-local catalog results, keyed by the complete configured selection.
/// Failed requests keep the previous batch; only successful responses replace
/// it. Artwork uses the ordinary image cache rather than a second disk copy.
#[derive(Clone, Default, Serialize, Deserialize)]
pub(in crate::app) struct HomeShowcaseCache {
    pub(super) catalogs: Vec<HomeShowcaseCatalog>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct HomeShowcaseCatalog {
    pub(super) source: HomeCatalogSource,
    pub(super) previews: Vec<MetaPreview>,
}

impl HomeShowcaseCache {
    pub(super) fn previews(&self, sources: &[HomeCatalogSource]) -> Vec<MetaPreview> {
        merge_home_showcase_results(
            sources
                .iter()
                .enumerate()
                .filter_map(|(index, source)| {
                    let cached = self
                        .catalogs
                        .iter()
                        .find(|cached| &cached.source == source)?;
                    let mut previews = cached.previews.clone();
                    for preview in &mut previews {
                        preview.extra.insert(
                            "novaSourceUrl".into(),
                            serde_json::Value::String(source.addon_url.clone()),
                        );
                    }
                    Some((index, previews))
                })
                .collect(),
        )
    }

    pub(super) fn update(
        &mut self,
        selected: &[HomeCatalogSource],
        batches: Vec<HomeShowcaseBatch>,
    ) {
        self.update_with_limit(selected, batches, HOME_RAW_CANDIDATES_PER_CATALOG);
    }

    /// The cache already holds titles for this source, so its row is on
    /// screen before the network answers.
    pub(super) fn has_titles(&self, source: &HomeCatalogSource) -> bool {
        self.catalogs
            .iter()
            .any(|cached| cached.source == *source && !cached.previews.is_empty())
    }

    pub(super) fn update_with_limit(
        &mut self,
        selected: &[HomeCatalogSource],
        batches: Vec<HomeShowcaseBatch>,
        per_catalog: usize,
    ) {
        self.catalogs
            .retain(|cached| selected.contains(&cached.source));
        // Keep enough candidates to fill each selected rail after
        // deduplication, without persisting entire addon catalog pages.
        let limit = per_catalog.min(HOME_RAW_CANDIDATES_PER_CATALOG);
        for (source, previews) in batches {
            let Some(previews) = previews.filter(|_| selected.contains(&source)) else {
                continue;
            };
            let mut seen = HashSet::new();
            let previous = self.catalogs.iter().find(|cached| cached.source == source);
            let previews = previews
                .into_iter()
                .filter(|preview| {
                    !preview.id.is_empty()
                        && !preview.title().trim().is_empty()
                        && seen.insert((preview.type_.clone(), preview.id.clone()))
                })
                .take(limit)
                .map(|mut preview| {
                    if let Some(old) = previous.and_then(|cached| {
                        cached
                            .previews
                            .iter()
                            .find(|old| old.id == preview.id && old.type_ == preview.type_)
                    }) {
                        let fresh = preview;
                        preview = old.clone();
                        merge_home_showcase_preview(&mut preview, &fresh);
                    }
                    preview.extra.insert(
                        "novaSourceUrl".into(),
                        serde_json::Value::String(source.addon_url.clone()),
                    );
                    preview
                })
                .collect();
            let cached = HomeShowcaseCatalog { source, previews };
            if let Some(index) = self
                .catalogs
                .iter()
                .position(|entry| entry.source == cached.source)
            {
                self.catalogs[index] = cached;
            } else {
                self.catalogs.push(cached);
            }
        }
    }

    pub(super) fn enrich(&mut self, requested: &MetaPreview, preview: &MetaPreview) {
        for catalog in &mut self.catalogs {
            if nova_providers::ExternalId::parse(&requested.id).is_none()
                && requested
                    .extra
                    .get("novaSourceUrl")
                    .and_then(serde_json::Value::as_str)
                    != Some(catalog.source.addon_url.as_str())
            {
                continue;
            }
            for cached in &mut catalog.previews {
                if cached.id == preview.id && cached.type_ == preview.type_ {
                    merge_home_showcase_preview(cached, preview);
                }
            }
        }
    }
}

/// A sparse catalog or failed optional enrichment must not erase known fields.
/// Supplied nonempty values still replace old values on a successful refresh.
pub(super) fn merge_home_showcase_preview(preview: &mut MetaPreview, fresh: &MetaPreview) {
    if !fresh.name.trim().is_empty() {
        preview.name.clone_from(&fresh.name);
    }
    for (field, value) in [
        (&mut preview.title_legacy, &fresh.title_legacy),
        (&mut preview.poster, &fresh.poster),
        (&mut preview.background, &fresh.background),
        (&mut preview.description, &fresh.description),
        (&mut preview.runtime, &fresh.runtime),
        (&mut preview.logo, &fresh.logo),
    ] {
        if value
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
        {
            field.clone_from(value);
        }
    }
    if !fresh.genres.is_empty() {
        preview.genres.clone_from(&fresh.genres);
    }
    for (field, value) in [
        (&mut preview.release_info, &fresh.release_info),
        (&mut preview.imdb_rating, &fresh.imdb_rating),
    ] {
        if value.as_ref().is_some_and(usable_home_metadata_value) {
            field.clone_from(value);
        }
    }
    for (key, value) in &fresh.extra {
        // A detail response may have been supplied by another metadata addon;
        // the catalog's ownership remains the authority for private IDs.
        if usable_home_metadata_value(value)
            && (key != "novaSourceUrl" || !preview.extra.contains_key(key))
            && !matches!(
                key.as_str(),
                "novaCatalogDisplayKey" | "novaCatalogDisplaySeason" | "novaCatalogVirtualSeason"
            )
        {
            preview.extra.insert(key.clone(), value.clone());
        }
    }
    if let Some(season) = catalog_grouping::canonical_season(preview)
        && !fresh.title().trim().is_empty()
        && catalog_grouping::canonical_season(fresh) != Some(season)
    {
        preview.name = format!("{} · {} {season}", fresh.title(), text::tr("Season"));
        preview.title_legacy = None;
    }
}

fn usable_home_metadata_value(value: &serde_json::Value) -> bool {
    !value.is_null() && value.as_str().is_none_or(|value| !value.trim().is_empty())
}

pub(super) fn home_showcase_art_urls(preview: &MetaPreview) -> Vec<String> {
    let mut urls = Vec::new();
    for url in [&preview.background, &preview.poster].into_iter().flatten() {
        let url = url.trim();
        if !url.is_empty() && !urls.iter().any(|existing| existing == url) {
            urls.push(url.to_owned());
        }
    }
    urls
}

pub(super) fn home_showcase_backdrop_image(
    candidate: Option<SharedPixelBuffer<Rgba8Pixel>>,
    same_slide: bool,
    current: Image,
) -> Image {
    candidate.map(Image::from_rgba8).unwrap_or_else(|| {
        if same_slide {
            current
        } else {
            Image::default()
        }
    })
}

pub(super) fn home_showcase_meta_urls(state: &Shared, preview: &MetaPreview) -> Vec<String> {
    let owner = preview
        .extra
        .get("novaSourceUrl")
        .and_then(serde_json::Value::as_str);
    let global_id = nova_providers::ExternalId::parse(&preview.id).is_some();
    let mut candidates = state
        .installed
        .iter()
        .filter(|addon| {
            addon.enabled && addon.available
            && addon.manifest.accepts("meta", &preview.type_, &preview.id)
            // Opaque catalog IDs belong to their originating provider. A
            // wildcard manifest is not evidence of shared identity.
            && (global_id || owner == Some(addon.url.as_str()))
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|addon| owner != Some(addon.url.as_str()));
    candidates
        .into_iter()
        .take(4)
        .filter_map(|installed| {
            Addon::new(&installed.url)
                .ok()
                .map(|addon| addon.meta_url(&preview.type_, &preview.id))
        })
        .collect()
}

fn home_showcase_needs_metadata(preview: &MetaPreview) -> bool {
    [&preview.background, &preview.description, &preview.logo]
        .into_iter()
        .any(|value| value.as_deref().is_none_or(|value| value.trim().is_empty()))
}

/// UI-owned logo keys include the navigation target and the exact processing
/// identity. An inactive prefetch never parks its completion in the window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct HomeLogoIdentity {
    pub(super) index: usize,
    pub(super) generation: u64,
    pub(super) media_type: String,
    pub(super) media_id: String,
    source_url: String,
    pub(super) url: String,
    recipe_key: String,
    pub(super) revision: u64,
}

impl HomeLogoIdentity {
    fn for_preview(preview: &MetaPreview, index: usize, generation: u64) -> Option<Self> {
        let url = preview
            .logo
            .as_deref()
            .filter(|url| !url.trim().is_empty())?
            .to_owned();
        Some(Self {
            index,
            generation,
            media_type: preview.type_.clone(),
            media_id: preview.id.clone(),
            source_url: preview
                .extra
                .get("novaSourceUrl")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .into(),
            recipe_key: image_cache_key(&url, ImageUse::Fixed(None)),
            revision: image_settings_revision(),
            url,
        })
    }
    pub(super) fn key(&self) -> SharedString {
        serde_json::to_string(self)
            .expect("Home logo identity")
            .into()
    }
}

fn clear_home_pending_logo(app: &AppWindow) {
    app.set_home_pending_logo(Image::default());
    app.set_home_pending_logo_identity(SharedString::default());
}

pub(super) struct HomeBackdropRequest {
    pub(super) index: usize,
    pub(super) generation: u64,
    pub(super) image_revision: u64,
    pub(super) url: String,
    pub(super) preferred_url: String,
}

pub(super) fn home_showcase_same_identity(left: &MetaPreview, right: &MetaPreview) -> bool {
    left.id == right.id
        && left.type_ == right.type_
        && catalog_grouping::virtual_season(left) == catalog_grouping::virtual_season(right)
        && (nova_providers::ExternalId::parse(&left.id).is_some()
            || left.extra.get("novaSourceUrl") == right.extra.get("novaSourceUrl"))
}

pub(super) fn restore_home_showcase_header(preview: &mut MetaPreview) {
    let Some(header) = read_meta_header_for(&preview.type_, &preview.id) else {
        return;
    };
    let fresh = preview.clone();
    preview.background = Some(header.background_url);
    preview.logo = Some(header.logo_url);
    preview.description = Some(header.description);
    preview.genres = header.genres;
    if !header.year.is_empty() {
        preview.release_info = Some(serde_json::Value::String(header.year));
    }
    // The latest catalog's supplied values take precedence over header caches.
    merge_home_showcase_preview(preview, &fresh);
}

impl HomeShowcaseArtwork {
    pub(super) fn request(
        &mut self,
        preview: &MetaPreview,
        now: std::time::Instant,
    ) -> (Option<String>, Option<SharedPixelBuffer<Rgba8Pixel>>, bool) {
        self.request_with(preview, now, |url| {
            decoded_cache_get(&image_cache_key(url, effects::screen_backdrop()))
        })
    }

    pub(super) fn request_with(
        &mut self,
        preview: &MetaPreview,
        now: std::time::Instant,
        mut cached: impl FnMut(&str) -> Option<SharedPixelBuffer<Rgba8Pixel>>,
    ) -> (Option<String>, Option<SharedPixelBuffer<Rgba8Pixel>>, bool) {
        if self.loading_url.is_some() {
            return (None, None, false);
        }
        let urls = home_showcase_art_urls(preview);
        for url in urls {
            // A prior successful fetch may have been evicted. Check the shared
            // cache on every visit before treating this URL as ready.
            if let Some(pixels) = cached(&url) {
                self.backdrop_url = url;
                return (None, Some(pixels), true);
            }
            if self
                .failed_urls
                .get(&url)
                .is_some_and(|at| now.saturating_duration_since(*at) < HOME_SHOWCASE_RETRY_DELAY)
            {
                continue;
            }
            self.loading_url = Some(url.clone());
            return (Some(url), None, false);
        }
        // No available image must never stall the carousel. A later visit or
        // rotation can retry failed URLs once their cooldown has elapsed.
        (None, None, true)
    }
}

pub(super) fn home_showcase_sources(state: &Shared) -> Vec<HomeCatalogSource> {
    let mut seen = HashSet::new();
    state
        .cache_settings
        .home_catalog_sources
        .iter()
        .filter(|source| {
            seen.insert((*source).clone())
                && state
                    .installed
                    .iter()
                    .any(|addon| addon.url == source.addon_url && addon.enabled)
        })
        .cloned()
        .collect()
}

impl Bridge {
    pub(super) fn project_home_showcase_cache(
        &self,
        cache: &HomeShowcaseCache,
        sources: &[HomeCatalogSource],
    ) -> Vec<MetaPreview> {
        let policy =
            profile_policy::TitlePolicySnapshot::capture(&profiles::ProfileStore::capture());
        self.shared
            .lock()
            .unwrap()
            .catalog_grouping
            .home_featured_raw = Some(cache.clone());
        let mut projected = cache.clone();
        for catalog in &mut projected.catalogs {
            if !sources.contains(&catalog.source) {
                continue;
            }
            let key = home_grouping_key(&catalog.source);
            let raw = &catalog.previews;
            let previews = self.project_catalog_grouping(&key, raw);
            self.schedule_home_grouping_candidates(key, raw, &previews, HOME_SHOWCASE_PER_CATALOG);
            catalog.previews = previews;
        }
        projected
            .previews(sources)
            .into_iter()
            .filter(|m| {
                policy
                    .as_ref()
                    .is_ok_and(|policy| policy.allows(&m.type_, &m.id))
            })
            .collect()
    }

    /// Load a small first page from each selected Home catalog. Each catalog
    /// contributes at most five distinct titles; Discover's current picker,
    /// pagination and search state are intentionally untouched.
    pub(in crate::app) fn refresh_home_showcase(&self) {
        if profile_policy::restricted() {
            self.install_home_showcase(Vec::new());
            return;
        }
        let generation = self.home_showcase_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let (selected, sources, targets, restore) = {
            let mut state = self.shared.lock().unwrap();
            state.home_showcase_loaded = true;
            let sources = home_showcase_sources(&state);
            let restore = state.home_showcase_sources != sources || state.home_showcase.is_empty();
            if restore {
                state.home_showcase_sources = sources.clone();
                state.home_showcase_refresh = None;
            }
            let targets = home_catalog_targets(&sources, &state.installed);
            (
                state.cache_settings.home_catalog_sources.clone(),
                sources,
                targets,
                restore,
            )
        };
        if sources.is_empty() {
            self.install_home_showcase(Vec::new());
        }
        let bridge = self.clone();
        thread::spawn(move || {
            let mut cached = read_home_cache(HOME_SHOWCASE_CACHE_KEY);
            cached.update(&selected, Vec::new());
            let _ = profiles::invoke_from_event_loop(move || {
                if bridge.home_showcase_gen.load(Ordering::Relaxed) != generation
                    || home_showcase_sources(&bridge.shared.lock().unwrap()) != sources
                {
                    return;
                }
                if restore {
                    bridge.install_home_showcase(
                        bridge.project_home_showcase_cache(&cached, &sources),
                    );
                    crate::startup_trace::mark_with(
                        "home.cached_showcase_installed",
                        format_args!("{} cached catalogs", cached.catalogs.len()),
                    );
                }
                let finish = bridge.clone();
                home_catalog_fetch::fetch(
                    &bridge,
                    targets,
                    HOME_SHOWCASE_PER_CATALOG,
                    home_catalog_fetch::Scope::Showcase(generation),
                    move |batches| {
                        finish.finish_home_showcase_refresh(generation, sources, batches);
                    },
                );
            });
        });
    }

    /// Invalidate any in-flight response when addon/catalog preferences
    /// change. The next visit to Home starts a fresh bounded fetch.
    pub(in crate::app) fn invalidate_home_showcase(&self) {
        self.home_showcase_gen.fetch_add(1, Ordering::Relaxed);
        {
            let mut state = self.shared.lock().unwrap();
            state.home_showcase_loaded = false;
            state.home_showcase_refresh = None;
        }
        if let Some(app) = self.app() {
            app.set_home_featured_refresh_pending(false);
        }
    }

    pub(in crate::app) fn ensure_home_showcase_loaded(&self) {
        let refresh = {
            let state = self.shared.lock().unwrap();
            !state.home_showcase_loaded
                || home_showcase_sources(&state) != state.home_showcase_sources
        };
        if refresh {
            self.refresh_home_showcase();
        } else {
            let (index, generation) = {
                let state = self.shared.lock().unwrap();
                (
                    state.home_showcase_index,
                    state.home_showcase_list_generation,
                )
            };
            self.ensure_home_showcase_art(index, generation);
        }
    }

    pub(super) fn finish_home_showcase_refresh(
        &self,
        generation: u64,
        sources: Vec<HomeCatalogSource>,
        batches: Vec<HomeShowcaseBatch>,
    ) {
        if generation != self.home_showcase_gen.load(Ordering::Relaxed) {
            return;
        }
        let selected = {
            let state = self.shared.lock().unwrap();
            if home_showcase_sources(&state) != sources {
                return;
            }
            state.cache_settings.home_catalog_sources.clone()
        };
        let mut cached = read_home_cache(HOME_SHOWCASE_CACHE_KEY);
        cached.update(&selected, batches);
        write_home_cache(HOME_SHOWCASE_CACHE_KEY, cached.clone());
        crate::startup_trace::mark("home.network_showcase_done");
        let previews = self.project_home_showcase_cache(&cached, &sources);
        if self.shared.lock().unwrap().home_showcase.is_empty() {
            self.install_home_showcase(previews);
        } else {
            let prefetch = {
                let mut state = self.shared.lock().unwrap();
                if serde_json::to_value(&state.home_showcase).ok()
                    == serde_json::to_value(&previews).ok()
                {
                    state.home_showcase_refresh = None;
                    None
                } else {
                    let index = home_showcase_refreshed_index(&state, &previews, 1);
                    let backdrop = previews
                        .get(index)
                        .and_then(|preview| home_showcase_art_urls(preview).into_iter().next());
                    state.home_showcase_refresh = Some(previews);
                    backdrop
                }
            };
            if let Some(app) = self.app() {
                app.set_home_featured_refresh_pending(
                    self.shared.lock().unwrap().home_showcase_refresh.is_some(),
                );
            }
            if let Some(url) = prefetch.filter(|url| !url.is_empty()) {
                // Warm the ordinary image cache without changing visible
                // state. The next index change can commit cached pixels.
                net::fetch_image(url, effects::screen_backdrop(), |_| {});
            }
        }
    }

    pub(super) fn install_home_showcase(&self, mut previews: Vec<MetaPreview>) {
        let policy =
            profile_policy::TitlePolicySnapshot::capture(&profiles::ProfileStore::capture());
        previews.retain(|m| {
            policy
                .as_ref()
                .is_ok_and(|policy| policy.allows(&m.type_, &m.id))
        });
        let anchor = self.shared.lock().unwrap().home_showcase_displayed.clone();
        let index = anchor
            .as_ref()
            .and_then(|anchor| {
                previews.iter().position(|preview| {
                    home_showcase_same_identity(preview, anchor)
                        || self
                            .catalog_grouping_display_context(preview)
                            .is_some_and(|context| {
                                context.members.iter().any(|member| {
                                    member.id == anchor.id
                                        && member.media_type == anchor.type_
                                        && anchor
                                            .extra
                                            .get("novaSourceUrl")
                                            .and_then(serde_json::Value::as_str)
                                            == Some(member.addon_url.as_str())
                                }) && (context.canonical_season.is_none()
                                    || context.canonical_season
                                        == catalog_grouping::canonical_season(anchor))
                            })
                })
            })
            .unwrap_or(0);
        let (first, count) = {
            let mut state = self.shared.lock().unwrap();
            replace_home_showcase_list(&mut state, previews, index);
            state.home_showcase_pending_index = (!state.home_showcase.is_empty()).then_some(index);
            state.home_showcase_displayed = state.home_showcase.get(index).cloned();
            (
                state.home_showcase.get(index).cloned(),
                state.home_showcase.len(),
            )
        };
        if let Some(app) = self.app() {
            clear_home_pending_logo(&app);
            app.set_home_featured_logo_identity(SharedString::default());
        }
        self.refresh_home_watch_action();
        let Some(first) = first else {
            if let Some(app) = self.app() {
                app.set_home_featured_refresh_pending(false);
                app.set_home_featured_title(SharedString::default());
                app.set_home_featured_logo(Image::default());
                app.set_home_featured_type(SharedString::default());
                app.set_home_featured_rating(SharedString::default());
                app.set_home_featured_runtime(SharedString::default());
                app.set_home_featured_release_info(SharedString::default());
                app.set_home_featured_tagline(SharedString::default());
                app.set_home_featured_description(SharedString::default());
                app.set_home_featured_backdrop(Image::default());
                app.set_home_featured_index(0);
                app.set_home_featured_count(0);
                app.set_home_featured_revision(app.get_home_featured_revision().wrapping_add(1));
            }
            return;
        };

        // Publish the first title immediately; its backdrop is fetched before
        // it is considered ready for rotation.
        if let Some(app) = self.app() {
            app.set_home_featured_refresh_pending(false);
            app.set_home_featured_title(SharedString::from(first.title()));
            app.set_home_featured_logo(
                transparent_title_logo(first.logo.as_deref().and_then(|url| {
                    decoded_cache_get(&image_cache_key(url, ImageUse::Fixed(None)))
                }))
                .map(Image::from_rgba8)
                .unwrap_or_default(),
            );
            app.set_home_featured_type(SharedString::from(&first.type_));
            app.set_home_featured_rating(SharedString::from(Self::showcase_rating(&first)));
            app.set_home_featured_runtime(SharedString::from(
                first.runtime.as_deref().unwrap_or_default(),
            ));
            app.set_home_featured_release_info(first.year_str().unwrap_or_default().into());
            app.set_home_featured_tagline(
                first
                    .extra
                    .get("tagline")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .into(),
            );
            app.set_home_featured_description(SharedString::from(
                first.description.as_deref().unwrap_or_default(),
            ));
            let backdrop = home_showcase_art_urls(&first).iter().find_map(|url| {
                decoded_cache_get(&image_cache_key(url, effects::screen_backdrop()))
            });
            app.set_home_featured_backdrop(backdrop.map(Image::from_rgba8).unwrap_or_default());
            app.set_home_featured_index(index as i32);
            app.set_home_featured_count(count as i32);
            app.set_home_featured_revision(app.get_home_featured_revision().wrapping_add(1));
        }
        let generation = self.shared.lock().unwrap().home_showcase_list_generation;
        self.ensure_home_showcase_art(index, generation);
    }

    /// Catalog previews are intentionally sparse. Hydrate only the current
    /// and prefetched slide through the same metadata path as Detail, without
    /// blocking native artwork or depending on Discover's prefetch preference.
    fn ensure_home_showcase_metadata(&self, index: usize, generation: u64) {
        let revision = nova_providers::metadata_revision();
        let request = {
            let mut state = self.shared.lock().unwrap();
            if generation != state.home_showcase_list_generation {
                return;
            }
            let Some(preview) = state.home_showcase.get(index).cloned() else {
                return;
            };
            if !home_showcase_needs_metadata(&preview)
                && (preview.type_ == "movie"
                    || read_episodes_cache_for(&preview.type_, &preview.id)
                        .is_some_and(|videos| !videos.is_empty()))
            {
                return;
            }
            if state
                .home_showcase_artwork
                .values()
                .filter(|artwork| artwork.metadata_loading)
                .count()
                >= 2
            {
                return;
            }
            let urls = home_showcase_meta_urls(&state, &preview);
            let artwork = state.home_showcase_artwork.entry(index).or_default();
            if artwork.metadata_loading
                || (artwork.metadata_revision == Some(revision)
                    && artwork
                        .metadata_retry_at
                        .is_none_or(|at| at.elapsed() < HOME_SHOWCASE_RETRY_DELAY))
            {
                return;
            }
            artwork.metadata_revision = Some(revision);
            artwork.metadata_retry_at = None;
            if urls.is_empty() {
                return;
            }
            artwork.metadata_loading = true;
            (preview, urls.into())
        };
        self.fetch_home_showcase_metadata(index, generation, revision, request.0, request.1);
    }

    fn fetch_home_showcase_metadata(
        &self,
        index: usize,
        generation: u64,
        revision: u64,
        preview: MetaPreview,
        mut urls: VecDeque<String>,
    ) {
        let Some(url) = urls.pop_front() else {
            return;
        };
        let bridge = self.clone();
        net::fetch_bytes(url, move |result| {
            let item = result
                .ok()
                .and_then(|bytes| Addon::parse_meta(&bytes).ok().flatten())
                .filter(|item| meta_matches_request(item, &preview.type_, &preview.id));
            let _ = crate::app::profiles::invoke_from_event_loop(move || {
                bridge.finish_home_showcase_metadata(
                    index, generation, revision, preview, urls, item,
                );
            });
        });
    }

    pub(super) fn finish_home_showcase_metadata(
        &self,
        index: usize,
        generation: u64,
        revision: u64,
        requested: MetaPreview,
        urls: VecDeque<String>,
        item: Option<MetaItem>,
    ) {
        {
            let mut state = self.shared.lock().unwrap();
            if generation != state.home_showcase_list_generation
                || state
                    .home_showcase
                    .get(index)
                    .is_none_or(|preview| !home_showcase_same_identity(preview, &requested))
            {
                return;
            }
            let artwork = state.home_showcase_artwork.entry(index).or_default();
            if revision != nova_providers::metadata_revision() {
                artwork.metadata_loading = false;
                artwork.metadata_revision = None;
                drop(state);
                self.ensure_home_showcase_metadata(index, generation);
                return;
            }
            if item.is_none() && !urls.is_empty() {
                drop(state);
                self.fetch_home_showcase_metadata(index, generation, revision, requested, urls);
                return;
            }
            artwork.metadata_loading = false;
            // Retry only a failed fetch. Many catalogs (anime ones especially)
            // never supply a logo or background; an answer without them is
            // final for this metadata revision, not a reason to refetch on
            // every carousel turn.
            artwork.metadata_retry_at = item.is_none().then(std::time::Instant::now);
            if let Some(item) = &item {
                if let Some(cache) = &mut state.catalog_grouping.home_featured_raw {
                    cache.enrich(&requested, &item.preview);
                }
                let previous = serde_json::to_value(&state.home_showcase[index]).ok();
                merge_home_showcase_preview(&mut state.home_showcase[index], &item.preview);
                let changed = previous != serde_json::to_value(&state.home_showcase[index]).ok();
                if let Some(refresh) = &mut state.home_showcase_refresh {
                    for preview in refresh {
                        if home_showcase_same_identity(preview, &requested) {
                            merge_home_showcase_preview(preview, &item.preview);
                        }
                    }
                }
                if changed
                    && state.home_showcase_index == index
                    && state.home_showcase_pending_index.is_none()
                {
                    state.home_showcase_pending_index = Some(index);
                }
            }
        }
        if let Some(item) = item {
            // Share successful metadata with Detail/Library and keep the richer
            // Home snapshot across restarts and later sparse catalog refreshes.
            // Three storage writes behind the persistence barrier: off the
            // UI thread (the hero rotates every 9 s on TV Home).
            let header = meta_header_from_item(&item);
            let mut cached = read_home_cache(HOME_SHOWCASE_CACHE_KEY);
            cached.enrich(&requested, &item.preview);
            write_home_cache(HOME_SHOWCASE_CACHE_KEY, cached);
            let metadata = (requested.clone(), item.clone());
            let bridge = self.clone();
            thread::spawn(move || {
                let (requested, item) = metadata;
                merge_meta_header_for(&requested.type_, &requested.id, &header);
                if !item.videos.is_empty() {
                    write_episode_meta_cache_for(&requested.type_, &requested.id, &item);
                    // The watch action reads these episodes.
                    let _ = profiles::invoke_from_event_loop(move || {
                        bridge.refresh_home_watch_action();
                    });
                }
            });
        }
        self.refresh_home_watch_action();
        self.ensure_home_showcase_art(index, generation);
        let (current, count) = {
            let state = self.shared.lock().unwrap();
            (
                state
                    .home_showcase_pending_index
                    .unwrap_or(state.home_showcase_index),
                state.home_showcase.len(),
            )
        };
        if count > 0 {
            self.ensure_home_showcase_metadata(current, generation);
            self.ensure_home_showcase_metadata((current + 1) % count, generation);
        }
    }

    /// Begin loading the requested slide's art, while keeping the currently
    /// displayed slide intact. The next slide is prefetched after every commit.
    fn ensure_home_showcase_art(&self, index: usize, generation: u64) {
        self.ensure_home_showcase_metadata(index, generation);
        self.ensure_home_showcase_logo(index, generation);
        let (fetch, backdrop, ready) = {
            let mut state = self.shared.lock().unwrap();
            if generation != state.home_showcase_list_generation {
                return;
            }
            let Some(preview) = state.home_showcase.get(index).cloned() else {
                return;
            };
            let artwork = state.home_showcase_artwork.entry(index).or_default();
            artwork.request(&preview, std::time::Instant::now())
        };

        if ready {
            let should_commit =
                self.shared.lock().unwrap().home_showcase_pending_index == Some(index);
            if should_commit {
                self.commit_home_showcase_index(index, generation, backdrop);
            }
        }
        if let Some(url) = fetch {
            self.fetch_home_showcase_artwork(index, generation, url);
        }
    }

    /// Settings/list/target changes can invalidate parked pixels even while
    /// Home is covered. This only releases UI ownership; it starts no work.
    pub(in crate::app) fn invalidate_home_pending_logo(&self) {
        let Some(app) = self.app() else { return };
        let target_key = {
            let state = self.shared.lock().unwrap();
            state
                .home_showcase_pending_index
                .and_then(|target| {
                    state.home_showcase.get(target).and_then(|preview| {
                        HomeLogoIdentity::for_preview(
                            preview,
                            target,
                            state.home_showcase_list_generation,
                        )
                    })
                })
                .map(|identity| identity.key())
                .unwrap_or_default()
        };
        if app.get_home_pending_logo_identity() != target_key {
            clear_home_pending_logo(&app);
        }
    }

    /// Optional logo fetches never delay navigation or backdrop readiness.
    pub(in crate::app) fn ensure_home_showcase_logo(&self, index: usize, generation: u64) {
        let Some(app) = self.app() else { return };
        self.invalidate_home_pending_logo();
        let identity = {
            let mut state = self.shared.lock().unwrap();
            if generation != state.home_showcase_list_generation {
                return;
            }
            let Some(preview) = state.home_showcase.get(index).cloned() else {
                return;
            };
            let displayed = state.home_showcase_index == index
                && state
                    .home_showcase_displayed
                    .as_ref()
                    .is_some_and(|shown| home_showcase_same_identity(shown, &preview));
            let pending = state.home_showcase_pending_index == Some(index);
            let Some(identity) = HomeLogoIdentity::for_preview(&preview, index, generation) else {
                if displayed {
                    app.set_home_featured_logo(Image::default());
                    app.set_home_featured_logo_identity(SharedString::default());
                }
                return;
            };
            let key = identity.key();
            // The window's current or target logo is already a successful
            // delivery. Cache eviction must not trigger another download.
            if (displayed
                && app.get_home_featured_logo_identity() == key
                && app.get_home_featured_logo().size().width > 0)
                || (pending
                    && app.get_home_pending_logo_identity() == key
                    && app.get_home_pending_logo().size().width > 0)
            {
                return;
            }
            let artwork = state.home_showcase_artwork.entry(index).or_default();
            if artwork.logo_url != identity.url {
                artwork.logo_url = identity.url.clone();
                artwork.logo_loading = false;
                artwork.logo_failed_at = None;
            }
            if let Some(pixels) = transparent_title_logo(decoded_cache_get(&identity.recipe_key)) {
                let image = Image::from_rgba8(pixels);
                if displayed {
                    app.set_home_featured_logo(image.clone());
                    app.set_home_featured_logo_identity(key.clone());
                    app.set_home_featured_revision(
                        app.get_home_featured_revision().wrapping_add(1),
                    );
                }
                if pending {
                    app.set_home_pending_logo(image);
                    app.set_home_pending_logo_identity(key);
                }
                return;
            }
            if artwork.logo_loading
                || artwork
                    .logo_failed_at
                    .is_some_and(|at| at.elapsed() < HOME_SHOWCASE_RETRY_DELAY)
            {
                return;
            }
            artwork.logo_loading = true;
            identity
        };
        let bridge = self.clone();
        net::fetch_image(identity.url.clone(), ImageUse::Fixed(None), move |pixels| {
            let pixels = transparent_title_logo(pixels);
            let _ = crate::app::profiles::invoke_from_event_loop(move || {
                let Some(app) = bridge.app() else { return };
                let mut state = bridge.shared.lock().unwrap();
                if state.home_showcase_list_generation != identity.generation {
                    return;
                }
                let current = state.home_showcase.get(identity.index).cloned();
                let exact = current
                    .as_ref()
                    .and_then(|preview| {
                        HomeLogoIdentity::for_preview(preview, identity.index, identity.generation)
                    })
                    .as_ref()
                    == Some(&identity);
                let artwork = state
                    .home_showcase_artwork
                    .entry(identity.index)
                    .or_default();
                if artwork.logo_url != identity.url {
                    return;
                }
                artwork.logo_loading = false;
                if !exact {
                    let target = state
                        .home_showcase_pending_index
                        .unwrap_or(state.home_showcase_index);
                    let retry = target == identity.index;
                    drop(state);
                    bridge.invalidate_home_pending_logo();
                    if retry {
                        bridge.ensure_home_showcase_logo(identity.index, identity.generation);
                    }
                    return;
                }
                artwork.logo_failed_at = pixels.is_none().then(std::time::Instant::now);
                let displayed = state.home_showcase_index == identity.index
                    && state
                        .home_showcase_displayed
                        .as_ref()
                        .zip(current.as_ref())
                        .is_some_and(|(shown, preview)| {
                            home_showcase_same_identity(shown, preview)
                        });
                let pending = state.home_showcase_pending_index == Some(identity.index);
                drop(state);
                let key = identity.key();
                if displayed {
                    app.set_home_featured_logo(
                        pixels.clone().map(Image::from_rgba8).unwrap_or_default(),
                    );
                    app.set_home_featured_logo_identity(if pixels.is_some() {
                        key.clone()
                    } else {
                        SharedString::default()
                    });
                    app.set_home_featured_revision(
                        app.get_home_featured_revision().wrapping_add(1),
                    );
                }
                if pending {
                    app.set_home_pending_logo(pixels.map(Image::from_rgba8).unwrap_or_default());
                    app.set_home_pending_logo_identity(
                        if app.get_home_pending_logo().size().width > 0 {
                            key
                        } else {
                            SharedString::default()
                        },
                    );
                }
            });
        });
    }

    fn fetch_home_showcase_artwork(&self, index: usize, generation: u64, url: String) {
        let bridge = self.clone();
        let preferred_url = self
            .shared
            .lock()
            .unwrap()
            .home_showcase
            .get(index)
            .and_then(|preview| home_showcase_art_urls(preview).into_iter().next())
            .unwrap_or_else(|| url.clone());
        let request = HomeBackdropRequest {
            index,
            generation,
            image_revision: image_settings_revision(),
            url: url.clone(),
            preferred_url,
        };
        // The add-on's own artwork rather than the smaller detail-banner
        // derivative, decoded at the screen's size: sources run to 3840px and
        // a full-size decode is wasted under the scrims on a TV box.
        net::fetch_image(url.clone(), effects::screen_backdrop(), move |pixels| {
            let _ = crate::app::profiles::invoke_from_event_loop(move || {
                bridge.finish_home_showcase_artwork_request(request, pixels);
            });
        });
    }

    #[cfg(test)]
    pub(in crate::app) fn finish_home_showcase_artwork(
        &self,
        index: usize,
        generation: u64,
        image_revision: u64,
        url: String,
        pixels: Option<SharedPixelBuffer<Rgba8Pixel>>,
    ) {
        self.finish_home_showcase_artwork_request(
            HomeBackdropRequest {
                index,
                generation,
                image_revision,
                preferred_url: url.clone(),
                url,
            },
            pixels,
        );
    }

    pub(super) fn finish_home_showcase_artwork_request(
        &self,
        request: HomeBackdropRequest,
        pixels: Option<SharedPixelBuffer<Rgba8Pixel>>,
    ) {
        let HomeBackdropRequest {
            index,
            generation,
            image_revision,
            url,
            preferred_url,
        } = request;
        let (valid_url, should_commit, preferred_changed) = {
            let mut state = self.shared.lock().unwrap();
            if generation != state.home_showcase_list_generation {
                return;
            }
            let Some(preview) = state.home_showcase.get(index) else {
                return;
            };
            let urls = home_showcase_art_urls(preview);
            let valid_url = urls.contains(&url);
            let preferred_changed = urls
                .first()
                .is_some_and(|current| current != &preferred_url);
            let Some(artwork) = state.home_showcase_artwork.get_mut(&index) else {
                return;
            };
            if artwork.loading_url.as_deref() != Some(&url) {
                return;
            }
            if image_revision != image_settings_revision() {
                artwork.loading_url = None;
                drop(state);
                self.ensure_home_showcase_art(index, generation);
                return;
            }
            artwork.loading_url = None;
            if valid_url {
                if pixels.is_some() {
                    artwork.backdrop_url = url.clone();
                    artwork.failed_urls.remove(&url);
                } else {
                    artwork.failed_urls.insert(url, std::time::Instant::now());
                }
            }
            if state.home_showcase_index == index && state.home_showcase_pending_index.is_none() {
                state.home_showcase_pending_index = Some(index);
            }
            (
                valid_url,
                state.home_showcase_pending_index == Some(index),
                preferred_changed,
            )
        };
        if valid_url && pixels.is_some() {
            // A successful image need not fit the LRU, and another worker may
            // evict it before this callback runs. Hand its pixels straight to
            // the visible slide; inactive prefetches keep only their key.
            if should_commit {
                self.commit_home_showcase_index(index, generation, pixels);
                // Metadata can add or replace the preferred background while
                // a poster fallback is loading. Keep its delivered pixels
                // visible, then pursue only that changed preference; ordinary
                // failed-background fallbacks must not restart a zero-LRU loop.
                if preferred_changed {
                    self.shared.lock().unwrap().home_showcase_pending_index = Some(index);
                    self.ensure_home_showcase_art(index, generation);
                }
            }
        } else {
            self.ensure_home_showcase_art(index, generation);
        }
    }

    pub(in crate::app) fn commit_home_showcase_index(
        &self,
        index: usize,
        generation: u64,
        backdrop: Option<SharedPixelBuffer<Rgba8Pixel>>,
    ) {
        let (preview, count, same_slide) = {
            let mut state = self.shared.lock().unwrap();
            if generation != state.home_showcase_list_generation {
                return;
            }
            if state.home_showcase_pending_index != Some(index) {
                return;
            }
            if !state.home_showcase_artwork.contains_key(&index) {
                return;
            }
            let Some(preview) = state.home_showcase.get(index).cloned() else {
                return;
            };
            let count = state.home_showcase.len();
            let same_slide = state
                .home_showcase_displayed
                .as_ref()
                .is_some_and(|displayed| home_showcase_same_identity(displayed, &preview));
            state.home_showcase_index = index;
            state.home_showcase_pending_index = None;
            state.home_showcase_displayed = Some(preview.clone());
            (preview, count, same_slide)
        };

        self.refresh_home_watch_action();

        if let Some(app) = self.app() {
            app.set_home_featured_title(SharedString::from(preview.title()));
            let identity = HomeLogoIdentity::for_preview(&preview, index, generation);
            let key = identity
                .as_ref()
                .map(|identity| identity.key())
                .unwrap_or_default();
            let logo = if !key.is_empty() && app.get_home_pending_logo_identity() == key {
                app.get_home_pending_logo()
            } else if let Some(pixels) = identity
                .as_ref()
                .and_then(|identity| decoded_cache_get(&identity.recipe_key))
                .and_then(|pixels| transparent_title_logo(Some(pixels)))
            {
                Image::from_rgba8(pixels)
            } else if same_slide && !key.is_empty() && app.get_home_featured_logo_identity() == key
            {
                app.get_home_featured_logo()
            } else {
                Image::default()
            };
            app.set_home_featured_logo_identity(if logo.size().width > 0 {
                key
            } else {
                SharedString::default()
            });
            app.set_home_featured_logo(logo);
            clear_home_pending_logo(&app);
            app.set_home_featured_type(SharedString::from(&preview.type_));
            app.set_home_featured_rating(SharedString::from(Self::showcase_rating(&preview)));
            app.set_home_featured_runtime(SharedString::from(
                preview.runtime.as_deref().unwrap_or_default(),
            ));
            app.set_home_featured_release_info(preview.year_str().unwrap_or_default().into());
            app.set_home_featured_tagline(
                preview
                    .extra
                    .get("tagline")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .into(),
            );
            app.set_home_featured_description(SharedString::from(
                preview.description.as_deref().unwrap_or_default(),
            ));
            let image = home_showcase_backdrop_image(
                backdrop,
                same_slide,
                app.get_home_featured_backdrop(),
            );
            app.set_home_featured_backdrop(image);
            app.set_home_featured_index(index as i32);
            app.set_home_featured_count(count as i32);
            app.set_home_featured_revision(app.get_home_featured_revision().wrapping_add(1));
        }

        if count > 1 {
            self.ensure_home_showcase_art((index + 1) % count, generation);
        }
    }

    /// A title's text and whatever of its art is in memory.
    fn home_showcase_slide(preview: &MetaPreview) -> crate::FeaturedSlideData {
        crate::FeaturedSlideData {
            title: preview.title().into(),
            media_type: preview.type_.as_str().into(),
            rating: Self::showcase_rating(preview).into(),
            runtime: preview.runtime.as_deref().unwrap_or_default().into(),
            release_info: preview.year_str().unwrap_or_default().into(),
            tagline: preview
                .extra
                .get("tagline")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .trim()
                .into(),
            description: preview.description.as_deref().unwrap_or_default().into(),
            logo: transparent_title_logo(
                preview.logo.as_deref().and_then(|url| {
                    decoded_cache_get(&image_cache_key(url, ImageUse::Fixed(None)))
                }),
            )
            .map(Image::from_rgba8)
            .unwrap_or_default(),
            backdrop: home_showcase_art_urls(preview)
                .iter()
                .find_map(|url| {
                    decoded_cache_get(&image_cache_key(url, effects::screen_backdrop()))
                })
                .map(Image::from_rgba8)
                .unwrap_or_default(),
        }
    }

    /// A swipe on the hero fades into the title on either side, with the art
    /// that is in memory; what is missing is fetched for the next one.
    pub(in crate::app) fn home_showcase_peek(&self) {
        let (sides, listed, generation) = {
            let state = self.shared.lock().unwrap();
            // A list refreshed meanwhile takes over with the next step.
            let titles = home_showcase_peek_titles(&state);
            let Some(titles) = titles else { return };
            (
                titles,
                state.home_showcase_refresh.is_none(),
                state.home_showcase_list_generation,
            )
        };
        let [next, prev] = sides
            .each_ref()
            .map(|(_, preview)| Self::home_showcase_slide(preview));
        if let Some(app) = self.app() {
            let bridge = app.global::<crate::HomeBridge>();
            bridge.set_featured_next(next);
            bridge.set_featured_prev(prev);
        }
        for (index, preview) in sides {
            if listed {
                self.ensure_home_showcase_art(index, generation);
            } else if let Some(url) = home_showcase_art_urls(&preview).into_iter().next() {
                net::fetch_image(url, effects::screen_backdrop(), |_| {});
            }
        }
    }

    pub(in crate::app) fn home_showcase_step(&self, delta: i32) {
        if delta == 0 {
            return;
        }
        let (index, generation, empty) = {
            let mut state = self.shared.lock().unwrap();
            let index = if let Some(previews) = state.home_showcase_refresh.take() {
                let index = home_showcase_refreshed_index(&state, &previews, delta);
                replace_home_showcase_list(&mut state, previews, index);
                index
            } else {
                let count = state.home_showcase.len();
                if count < 2 {
                    return;
                }
                let base = state
                    .home_showcase_pending_index
                    .unwrap_or(state.home_showcase_index);
                (base as i64 + delta as i64).rem_euclid(count as i64) as usize
            };
            let empty = state.home_showcase.is_empty();
            state.home_showcase_pending_index = (!empty).then_some(index);
            (index, state.home_showcase_list_generation, empty)
        };
        if let Some(app) = self.app() {
            clear_home_pending_logo(&app);
            app.set_home_featured_refresh_pending(false);
        }
        if empty {
            self.install_home_showcase(Vec::new());
            return;
        }
        self.ensure_home_showcase_art(index, generation);
    }

    pub(in crate::app) fn home_showcase_picked(&self) {
        self.open_home_showcase(false);
    }

    pub(in crate::app) fn home_showcase_watch_now(&self) {
        self.open_home_showcase(true);
    }

    fn open_home_showcase(&self, watch_now: bool) {
        let preview = {
            let state = self.shared.lock().unwrap();
            state.home_showcase_displayed.clone()
        };
        if let Some(preview) = preview {
            self.open_preview(preview, 0, false, None, watch_now);
        }
    }

    fn showcase_rating(preview: &MetaPreview) -> String {
        let Some(rating) = preview.rating_str() else {
            return String::new();
        };
        match rating.parse::<f32>() {
            // Stremio's IMDb catalog values use a 0–10 scale; the showcase uses
            // the compact 0–100 score shown in its rating pill.
            Ok(value) if (0.0..=10.0).contains(&value) => format!("{:.0}", value * 10.0),
            _ => rating,
        }
    }
}

/// Swap the list at a navigation boundary, reusing completed art by URL. A
/// separate list generation rejects artwork callbacks whose indices belonged
/// to the old list, without cancelling metadata refreshes or valid old art.
pub(super) fn replace_home_showcase_list(
    state: &mut Shared,
    mut previews: Vec<MetaPreview>,
    index: usize,
) {
    for preview in &mut previews {
        restore_home_showcase_header(preview);
    }
    state.home_showcase_artwork = previews
        .iter()
        .enumerate()
        .map(|(index, _)| (index, HomeShowcaseArtwork::default()))
        .collect();
    state.home_showcase_index = index.min(previews.len().saturating_sub(1));
    state.home_showcase = previews;
    state.home_showcase_list_generation = state.home_showcase_list_generation.wrapping_add(1);
    state.home_showcase_refresh = None;
}

pub(super) fn home_showcase_refreshed_index(
    state: &Shared,
    previews: &[MetaPreview],
    delta: i32,
) -> usize {
    if previews.is_empty() {
        return 0;
    }
    let base = state
        .home_showcase_pending_index
        .unwrap_or(state.home_showcase_index);
    let current = state
        .home_showcase
        .get(base)
        .or(state.home_showcase_displayed.as_ref());
    let base = current
        .and_then(|current| {
            previews
                .iter()
                .position(|preview| home_showcase_same_identity(preview, current))
        })
        .unwrap_or(base);
    (base as i64 + delta as i64).rem_euclid(previews.len() as i64) as usize
}

/// The titles a step forward and back lead to, with their places in the list
/// that step will use.
pub(super) fn home_showcase_peek_titles(state: &Shared) -> Option<[(usize, MetaPreview); 2]> {
    let previews = state
        .home_showcase_refresh
        .as_ref()
        .unwrap_or(&state.home_showcase);
    if previews.len() < 2 {
        return None;
    }
    Some([1, -1].map(|delta| {
        let index = home_showcase_refreshed_index(state, previews, delta);
        (index, previews[index].clone())
    }))
}

/// Preserve the settings order of selected catalogs, cap each at five distinct
/// titles, and avoid showing the same `(type, id)` twice when catalogs overlap.
pub(super) fn merge_home_showcase_results(
    mut batches: Vec<(usize, Vec<MetaPreview>)>,
) -> Vec<MetaPreview> {
    batches.sort_by_key(|(index, _)| *index);
    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    for (_, previews) in batches {
        let mut added = 0;
        for preview in previews {
            if preview.id.is_empty() || preview.title().trim().is_empty() {
                continue;
            }
            let owner = nova_providers::ExternalId::parse(&preview.id)
                .is_none()
                .then(|| {
                    preview
                        .extra
                        .get("novaSourceUrl")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_owned()
                });
            if seen.insert((
                preview.type_.clone(),
                preview.id.clone(),
                owner,
                catalog_grouping::virtual_season(&preview),
            )) {
                merged.push(preview);
                added += 1;
                if added == HOME_SHOWCASE_PER_CATALOG {
                    break;
                }
            }
        }
    }
    merged
}
