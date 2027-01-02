//! The catalogue rows: sources, grouping and refreshing.
use super::*;

/// All selected poster-rail sources, including unavailable addons so their
/// local cached results remain visible while a manifest cannot be fetched.
pub(super) fn home_catalog_row_sources(state: &Shared) -> Vec<HomeCatalogSource> {
    state
        .cache_settings
        .home_addon_sources(true)
        .into_iter()
        .filter(|source| {
            state
                .installed
                .iter()
                .any(|addon| addon.url == source.addon_url && addon.enabled)
        })
        .collect()
}

pub(super) fn home_catalog_row_groups(
    cache: &HomeShowcaseCache,
    sources: &[HomeCatalogSource],
    installed: &[Installed],
) -> Vec<HomeCatalogGroup> {
    sources
        .iter()
        .filter_map(|source| {
            let cached = cache
                .catalogs
                .iter()
                .find(|catalog| &catalog.source == source)?;
            let addon = installed.iter().find(|addon| addon.url == source.addon_url);
            let title = addon
                .and_then(|addon| {
                    addon
                        .manifest
                        .catalog_for(&source.type_, &source.catalog_id)
                })
                .map(|catalog| catalog.name.clone())
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| source.catalog_id.clone());
            let previews = cached
                .previews
                .iter()
                .take(HOME_CATALOG_ROWS_PER_CATALOG)
                .cloned()
                .map(|mut preview| {
                    preview.extra.insert(
                        "novaSourceUrl".into(),
                        serde_json::Value::String(source.addon_url.clone()),
                    );
                    restore_home_showcase_header(&mut preview);
                    if let Some(header) = read_meta_header_for(&preview.type_, &preview.id)
                        && !header.poster_url.trim().is_empty()
                    {
                        preview.poster = Some(header.poster_url);
                    }
                    preview
                })
                .collect();
            Some(HomeCatalogGroup {
                source: HomeRowSource::Addon(source.clone()),
                title,
                previews,
            })
        })
        .collect()
}

pub(in crate::app) fn parse_home_showcase_catalog(
    bytes: &[u8],
    type_: &str,
) -> Option<Vec<MetaPreview>> {
    // A 200 response carrying an addon error or an empty stub is a failed
    // refresh, rather than proof that a previously cached catalog is empty.
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    value.get("metas")?.as_array()?;
    let mut previews = Addon::parse_catalog(bytes).ok()?;
    for preview in &mut previews {
        preview.extra.remove(similar::RECOMMENDATION_SOURCE);
        if preview.type_.is_empty() {
            preview.type_ = type_.into();
        }
    }
    Some(previews)
}

pub(super) fn home_catalog_targets(
    sources: &[HomeCatalogSource],
    installed: &[Installed],
) -> Vec<(HomeCatalogSource, String)> {
    sources
        .iter()
        .filter_map(|source| {
            let addon = installed
                .iter()
                .find(|addon| addon.url == source.addon_url && addon.enabled && addon.available)?;
            addon
                .manifest
                .catalog_for(&source.type_, &source.catalog_id)?;
            let addon = Addon::new(&addon.url).ok()?;
            let extra = if source.genre.is_empty() {
                Vec::new()
            } else {
                vec![("genre", source.genre.as_str())]
            };
            Some((
                source.clone(),
                addon.catalog_url(&source.type_, &source.catalog_id, &extra),
            ))
        })
        .collect()
}

impl Bridge {
    pub(super) fn schedule_home_grouping_candidates(
        &self,
        key: nova_config::CatalogGroupingKey,
        raw: &[MetaPreview],
        projected: &[MetaPreview],
        visible_limit: usize,
    ) {
        if self
            .shared
            .lock()
            .unwrap()
            .cache_settings
            .catalog_grouping_mode(&key)
            == nova_config::CatalogGroupingMode::Original
        {
            return;
        }
        let visible = projected
            .iter()
            .take(visible_limit)
            .flat_map(|preview| {
                self.catalog_grouping_display_context(preview)
                    .map(|context| context.members)
                    .unwrap_or_else(|| {
                        vec![nova_providers::catalog_grouping::SourceIdentity {
                            addon_url: key.addon_url.clone(),
                            media_type: preview.type_.clone(),
                            id: preview.id.clone(),
                        }]
                    })
            })
            .collect::<HashSet<_>>();
        let candidates = raw
            .iter()
            .filter(|preview| {
                visible.contains(&nova_providers::catalog_grouping::SourceIdentity {
                    addon_url: key.addon_url.clone(),
                    media_type: preview.type_.clone(),
                    id: preview.id.clone(),
                })
            })
            .cloned()
            .collect::<Vec<_>>();
        self.schedule_catalog_grouping(key, &candidates);
    }

    fn project_home_row_cache(
        &self,
        cache: &HomeShowcaseCache,
        sources: &[HomeCatalogSource],
        installed: &[Installed],
    ) -> Vec<HomeCatalogGroup> {
        self.shared.lock().unwrap().catalog_grouping.home_rows_raw = Some(cache.clone());
        let mut projected = cache.clone();
        for catalog in &mut projected.catalogs {
            if !sources.contains(&catalog.source) {
                continue;
            }
            let key = home_grouping_key(&catalog.source);
            let raw = &catalog.previews;
            let previews = self.project_catalog_grouping(&key, raw);
            self.schedule_home_grouping_candidates(
                key,
                raw,
                &previews,
                HOME_CATALOG_ROWS_PER_CATALOG,
            );
            catalog.previews = previews;
        }
        home_catalog_row_groups(&projected, sources, installed)
    }

    /// Reproject the in-memory raw Home batches. Settings changes and accepted
    /// background evidence must not trigger another catalog HTTP request.
    pub(in crate::app) fn reproject_home_catalog_grouping(&self) {
        let (featured, rows, featured_sources, row_sources, installed) = {
            let state = self.shared.lock().unwrap();
            (
                state.catalog_grouping.home_featured_raw.clone(),
                state.catalog_grouping.home_rows_raw.clone(),
                home_showcase_sources(&state),
                home_catalog_row_sources(&state),
                state.installed.clone(),
            )
        };
        if let Some(cache) = featured {
            self.install_home_showcase(self.project_home_showcase_cache(&cache, &featured_sources));
        }
        if let Some(cache) = rows {
            self.install_prepared_home_catalog_rows(self.project_home_row_cache(
                &cache,
                &row_sources,
                &installed,
            ));
        }
    }

    /// Restore cached poster rails immediately, then refresh each configured
    /// addon catalog in the background. This cache is independent of the
    /// rotating banner because the rows can contain larger first pages.
    pub(in crate::app) fn refresh_home_catalog_rows(&self) {
        if profile_policy::restricted() {
            self.install_prepared_home_catalog_rows(Vec::new());
            return;
        }
        let generation = self.home_catalog_rows_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let (selected, sources, targets, restore, installed) = {
            let mut state = self.shared.lock().unwrap();
            let was_loaded = state.home_catalog_rows_loaded;
            state.home_catalog_rows_loaded = true;
            let sources = home_catalog_row_sources(&state);
            let restore = !was_loaded
                || state.home_catalog_row_sources != sources
                || (state.home_catalog_row_groups.is_empty() && !sources.is_empty());
            if restore {
                state.home_catalog_row_sources = sources.clone();
            }
            let targets = home_catalog_targets(&sources, &state.installed);
            (
                state.cache_settings.home_addon_sources(false),
                sources,
                targets,
                restore,
                state.installed.clone(),
            )
        };

        if sources.is_empty() {
            self.install_prepared_home_catalog_rows(Vec::new());
        }
        let bridge = self.clone();
        thread::spawn(move || {
            let mut cached = read_home_cache(HOME_CATALOG_ROWS_CACHE_KEY);
            cached.update_with_limit(&selected, Vec::new(), HOME_RAW_CANDIDATES_PER_CATALOG);
            let _ = profiles::invoke_from_event_loop(move || {
                if bridge.home_catalog_rows_gen.load(Ordering::Relaxed) != generation
                    || home_catalog_row_sources(&bridge.shared.lock().unwrap()) != sources
                {
                    return;
                }
                let base = Arc::new(cached);
                let cached = &*base;
                if restore || sources.is_empty() {
                    let groups = bridge.project_home_row_cache(cached, &sources, &installed);
                    let rows = groups.len();
                    bridge.install_prepared_home_catalog_rows(groups);
                    crate::startup_trace::mark_with(
                        "home.cached_rows_installed",
                        format_args!("{rows} rows from cache, {} catalog requests", targets.len()),
                    );
                }
                let partial = {
                    let bridge = bridge.clone();
                    let sources = sources.clone();
                    let base = base.clone();
                    let shown = Arc::new(AtomicUsize::new(0));
                    move |batches: Vec<HomeShowcaseBatch>| {
                        bridge.partial_home_catalog_rows_refresh(
                            generation, &sources, &base, &shown, batches,
                        );
                    }
                };
                let finish = bridge.clone();
                home_catalog_fetch::fetch_progressive(
                    &bridge,
                    targets,
                    HOME_CATALOG_ROWS_PER_CATALOG,
                    home_catalog_fetch::Scope::Rows(generation),
                    Some(partial),
                    move |batches| {
                        finish
                            .finish_home_catalog_rows_refresh(generation, sources, &base, batches);
                    },
                );
            });
        });
    }

    pub(in crate::app) fn invalidate_home_catalog_rows(&self) {
        self.home_catalog_rows_gen.fetch_add(1, Ordering::Relaxed);
        self.poster_intake.invalidate();
        let mut state = self.shared.lock().unwrap();
        state.home_catalog_rows_loaded = false;
    }

    pub(in crate::app) fn ensure_home_catalog_rows_loaded(&self) {
        let refresh = {
            let state = self.shared.lock().unwrap();
            !state.home_catalog_rows_loaded
                || home_catalog_row_sources(&state) != state.home_catalog_row_sources
        };
        if refresh {
            self.refresh_home_catalog_rows();
        } else {
            self.dispatch_home_catalog_posters();
        }
    }

    /// Reveal rows whose catalog had nothing cached as soon as their addon
    /// answers, instead of waiting for the slowest addon. Rows already shown
    /// from the cache are left alone until the complete refresh, so a warm
    /// start does not rebuild Home once per addon.
    fn partial_home_catalog_rows_refresh(
        &self,
        generation: u64,
        sources: &[HomeCatalogSource],
        base: &HomeShowcaseCache,
        shown: &AtomicUsize,
        batches: Vec<HomeShowcaseBatch>,
    ) {
        if generation != self.home_catalog_rows_gen.load(Ordering::Relaxed) {
            return;
        }
        let fresh: Vec<HomeShowcaseBatch> = batches
            .into_iter()
            .filter(|(source, previews)| {
                previews.as_ref().is_some_and(|p| !p.is_empty()) && !base.has_titles(source)
            })
            .collect();
        if fresh.len() <= shown.load(Ordering::Relaxed) {
            return;
        }
        let (selected, installed) = {
            let state = self.shared.lock().unwrap();
            if home_catalog_row_sources(&state) != sources {
                return;
            }
            (
                state.cache_settings.home_addon_sources(false),
                state.installed.clone(),
            )
        };
        shown.store(fresh.len(), Ordering::Relaxed);
        let mut merged = base.clone();
        merged.update_with_limit(&selected, fresh, HOME_RAW_CANDIDATES_PER_CATALOG);
        let groups = self.project_home_row_cache(&merged, sources, &installed);
        crate::startup_trace::mark_with(
            "home.first_network_rows",
            format_args!("{} rows before the slowest addon", groups.len()),
        );
        self.install_prepared_home_catalog_rows(groups);
    }

    fn finish_home_catalog_rows_refresh(
        &self,
        generation: u64,
        sources: Vec<HomeCatalogSource>,
        base: &HomeShowcaseCache,
        batches: Vec<HomeShowcaseBatch>,
    ) {
        if generation != self.home_catalog_rows_gen.load(Ordering::Relaxed) {
            return;
        }
        let (selected, installed) = {
            let state = self.shared.lock().unwrap();
            if home_catalog_row_sources(&state) != sources {
                return;
            }
            (
                state.cache_settings.home_addon_sources(false),
                state.installed.clone(),
            )
        };
        // Merge into the cache read when this generation started: refreshes are
        // the key's regular writer and older generations returned above.
        // Reusing it keeps a redb read and JSON decode off the UI thread.
        let mut cached = base.clone();
        cached.update_with_limit(&selected, batches, HOME_RAW_CANDIDATES_PER_CATALOG);
        write_home_cache(HOME_CATALOG_ROWS_CACHE_KEY, cached.clone());
        let groups = self.project_home_row_cache(&cached, &sources, &installed);
        crate::startup_trace::mark_with(
            "home.network_rows_all",
            format_args!("{} rows", groups.len()),
        );
        self.install_prepared_home_catalog_rows(groups);
        self.request_progress_projection();
    }

    pub(in crate::app) fn install_home_catalog_rows(&self, groups: Vec<HomeCatalogGroup>) {
        if self.app().is_none() {
            return;
        }
        self.rebuild_watch_history_list();
        self.install_prepared_home_catalog_rows(groups);
    }

    /// Progress workers already joined history against metadata. Keep this
    /// publication path free of the cache reads in rebuild_watch_history_list.
    pub(in crate::app) fn install_prepared_home_catalog_rows(
        &self,
        mut groups: Vec<HomeCatalogGroup>,
    ) {
        let policy =
            profile_policy::TitlePolicySnapshot::capture(&profiles::ProfileStore::capture());
        // "Not interested" (TV Hold OK) reuses the profile's synced set of
        // dismissed recommendation identities: one hide list for every
        // Home catalog row, not a second store.
        let hidden = self
            .shared
            .lock()
            .unwrap()
            .cache_settings
            .home_recommendations_hidden
            .clone();
        for group in &mut groups {
            group.previews.retain(|m| {
                policy
                    .as_ref()
                    .is_ok_and(|policy| policy.allows(&m.type_, &m.id))
                    && (hidden.is_empty()
                        || !hidden.contains(&watch_history::title_key(&m.type_, &m.id)))
            });
        }
        let Some(app) = self.app() else { return };
        let view = app.get_home_view();
        let history_was_open = view >= 3
            && (view - 3) as usize == self.shared.lock().unwrap().home_catalog_row_groups.len();
        let open_source = if view >= 3 {
            self.shared
                .lock()
                .unwrap()
                .home_catalog_row_groups
                .get((view - 3) as usize)
                .map(|group| group.source.clone())
        } else {
            None
        };
        // Recommendation results are independent of addon catalog refreshes;
        // always inject the current profile's filtered projection.
        groups.retain(|group| group.source != HomeRowSource::BecauseYouWatched);
        if let Some(group) = self.recommendation_group() {
            groups.push(group);
        }
        // Keep live decoded images when language/progress changes republish
        // models after their original cache entries have been evicted.
        let previous_cards: HashMap<_, _> = app
            .get_home_catalog_cards()
            .iter()
            .chain(app.get_home_history_archive_cards().iter())
            .filter(|card| card.is_loaded)
            .map(|card| {
                (
                    (
                        card.media_type.to_string(),
                        card.id.to_string(),
                        card.poster_url.to_string(),
                    ),
                    card.poster,
                )
            })
            .collect();
        let mut sections = Vec::new();
        let mut scroll_keys = Vec::new();
        let mut cards = Vec::new();
        let mut items = Vec::new();
        let groups = groups
            .into_iter()
            .filter(|group| !group.previews.is_empty())
            .collect::<Vec<_>>();
        for group in &groups {
            scroll_keys.push(home_catalog_scroll_key(&group.source));
            let section_index = sections.len() as i32;
            sections.push(HomeCatalogSection {
                title: SharedString::from(&group.title),
                first_card: cards.len() as i32,
                card_count: group.previews.len() as i32,
                // The group has already passed typed exclusions and MAX_CARDS.
                tmdb_attribution: group.source == HomeRowSource::BecauseYouWatched
                    && similar::tmdb_attribution(&group.previews),
                is_history: false,
            });
            for preview in &group.previews {
                let flat_index = items.len();
                let poster_url = preview.poster.as_deref().unwrap_or_default();
                let pixels = (!poster_url.is_empty())
                    .then(|| {
                        decoded_cache_get(&image_cache_key(
                            poster_url,
                            ImageUse::Fixed(Some(DISPLAY_POSTER_SIDE)),
                        ))
                    })
                    .flatten();
                let previous = previous_cards.get(&(
                    preview.type_.clone(),
                    preview.id.clone(),
                    poster_url.to_owned(),
                ));
                cards.push(HomeCatalogCard {
                    recommendation: group.source == HomeRowSource::BecauseYouWatched,
                    section_index,
                    flat_index: flat_index as i32,
                    id: SharedString::from(&preview.id),
                    media_type: SharedString::from(&preview.type_),
                    title: SharedString::from(preview.title()),
                    year: SharedString::from(preview.year_str().unwrap_or_default()),
                    history_action: SharedString::default(),
                    history_date: SharedString::default(),
                    progress: 0.0,
                    poster_url: SharedString::from(poster_url),
                    poster: pixels
                        .as_ref()
                        .map(|pixels| Image::from_rgba8(pixels.clone()))
                        .or_else(|| previous.cloned())
                        .unwrap_or_default(),
                    is_loaded: pixels.is_some() || previous.is_some(),
                });
                items.push(preview.clone());
            }
        }
        let (history, has_archive) = {
            let state = self.shared.lock().unwrap();
            let row_enabled = state
                .cache_settings
                .effective_home_rows()
                .into_iter()
                .any(|row| row.enabled && row.source == HomeRowSource::WatchHistory);
            (
                state.home_history_list.clone(),
                row_enabled && !state.home_history_archive.is_empty(),
            )
        };
        // An all-finished history still gets its row: it holds only the
        // "View all history" tile then.
        if !history.is_empty() || has_archive {
            scroll_keys.push(home_catalog_scroll_key(&HomeRowSource::WatchHistory));
            let section_index = sections.len() as i32;
            sections.push(HomeCatalogSection {
                title: text::tr("Watch history").into(),
                first_card: cards.len() as i32,
                card_count: history.len() as i32,
                tmdb_attribution: false,
                is_history: true,
            });
            for (index, entry) in history.iter().enumerate() {
                let pixels = (!entry.poster_url.is_empty())
                    .then(|| {
                        decoded_cache_get(&image_cache_key(
                            &entry.poster_url,
                            ImageUse::Fixed(Some(DISPLAY_POSTER_SIDE)),
                        ))
                    })
                    .flatten();
                let previous = previous_cards.get(&(
                    entry.type_.clone(),
                    entry.series_id.clone(),
                    entry.poster_url.clone(),
                ));
                cards.push(HomeCatalogCard {
                    recommendation: false,
                    section_index,
                    flat_index: (items.len() + index) as i32,
                    id: entry.series_id.clone().into(),
                    media_type: entry.type_.clone().into(),
                    title: entry.title.clone().into(),
                    year: entry.caption().into(),
                    history_date: SharedString::default(),
                    history_action: entry.action_label().into(),
                    progress: if entry.can_resume() {
                        progress_fraction(entry.position_secs, entry.duration_secs)
                    } else {
                        0.0
                    },
                    poster_url: entry.poster_url.clone().into(),
                    poster: pixels
                        .as_ref()
                        .map(|pixels| Image::from_rgba8(pixels.clone()))
                        .or_else(|| previous.cloned())
                        .unwrap_or_default(),
                    is_loaded: pixels.is_some() || previous.is_some(),
                });
            }
        }
        // A settings reorder must keep an open grid tied to its source,
        // rather than silently displaying the new catalog at the old index.
        let next_view = if history_was_open && !history.is_empty() {
            groups.len() as i32 + 3
        } else {
            open_source
                .as_ref()
                .and_then(|source| groups.iter().position(|group| &group.source == source))
                .map_or(0, |index| index as i32 + 3)
        };
        {
            let mut state = self.shared.lock().unwrap();
            state.home_catalog_row_groups = groups;
            state.home_catalog_row_items = items;
        }
        app.set_home_catalog_scroll_keys(Rc::new(VecModel::from(scroll_keys)).into());
        app.set_home_catalog_sections(Rc::new(VecModel::from(sections)).into());
        app.set_home_catalog_cards(Rc::new(VecModel::from(cards)).into());
        let archive = self.shared.lock().unwrap().home_history_archive.clone();
        let archive_cards = archive
            .iter()
            .map(|entry| {
                let pixels = decoded_cache_get(&image_cache_key(
                    &entry.poster_url,
                    ImageUse::Fixed(Some(DISPLAY_POSTER_SIDE)),
                ));
                let previous = previous_cards.get(&(
                    entry.type_.clone(),
                    entry.series_id.clone(),
                    entry.poster_url.clone(),
                ));
                let (year, month, day) =
                    civil_from_days(calendar::calendar_day_of_secs(entry.played_at_secs));
                let date = text::absolute_date(day, month, year);
                let caption = entry.caption();
                HomeCatalogCard {
                    id: entry.series_id.clone().into(),
                    media_type: entry.type_.clone().into(),
                    title: entry.title.clone().into(),
                    year: caption.into(),
                    history_date: date.into(),
                    history_action: entry.action_label().into(),
                    progress: if entry.can_resume() {
                        progress_fraction(entry.position_secs, entry.duration_secs)
                    } else {
                        0.0
                    },
                    poster_url: entry.poster_url.clone().into(),
                    poster: pixels
                        .as_ref()
                        .map(|pixels| Image::from_rgba8(pixels.clone()))
                        .or_else(|| previous.cloned())
                        .unwrap_or_default(),
                    is_loaded: pixels.is_some() || previous.is_some(),
                    ..Default::default()
                }
            })
            .collect::<Vec<_>>();
        app.set_home_history_archive_cards(Rc::new(VecModel::from(archive_cards)).into());
        self.publish_home_catalog_order();
        if view >= 3 {
            app.set_home_view(next_view);
        }
        self.dispatch_home_catalog_posters();
    }

    /// Negative IDs are built-ins; nonnegative IDs address catalog sections.
    /// Cached groups own stable source identities, so missing/empty catalogs
    /// never shift another configured row into their slot.
    pub(in crate::app) fn publish_home_catalog_order(&self) {
        let Some(app) = self.app() else { return };
        let continue_count = app.get_home_continue().row_count();
        let upcoming_count = app.get_home_upcoming().row_count();
        let new_count = app.get_home_new_episodes().row_count();
        let order = {
            let state = self.shared.lock().unwrap();
            state
                .cache_settings
                .effective_home_rows()
                .into_iter()
                .filter(|row| row.enabled)
                .filter_map(|row| match row.source {
                    HomeRowSource::ContinueWatching if continue_count > 0 => Some(-1),
                    HomeRowSource::Upcoming if upcoming_count > 0 => Some(-2),
                    HomeRowSource::NewEpisodes if new_count > 0 => Some(-3),
                    HomeRowSource::WatchHistory
                        if !state.home_history_list.is_empty()
                            || !state.home_history_archive.is_empty() =>
                    {
                        Some(state.home_catalog_row_groups.len() as i32)
                    }
                    source @ (HomeRowSource::Addon(_) | HomeRowSource::BecauseYouWatched) => state
                        .home_catalog_row_groups
                        .iter()
                        .position(|group| group.source == source)
                        .map(|index| index as i32),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let mut positions = vec![-1; app.get_home_catalog_sections().row_count() + 3];
        for (position, id) in order.iter().enumerate() {
            let slot = match id {
                -1 => 0,
                -2 => 1,
                -3 => app.get_home_catalog_sections().row_count() + 2,
                id => *id as usize + 2,
            };
            if let Some(value) = positions.get_mut(slot) {
                *value = position as i32;
            }
        }
        app.set_home_catalog_positions(Rc::new(VecModel::from(positions)).into());
        app.set_home_catalog_order(Rc::new(VecModel::from(order)).into());
    }
}
