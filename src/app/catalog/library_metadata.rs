//! Filling in saved titles in the background: metadata and new episodes.
use super::*;

const SAVED_EPISODE_BATCH: usize = 4;

pub(super) const SAVED_EPISODE_BATCH_INTERVAL: Duration = Duration::from_secs(5 * 60);

pub(super) const SAVED_EPISODE_RECENT_INTERVAL: Duration = Duration::from_secs(30 * 60);

pub(super) const SAVED_EPISODE_OLD_INTERVAL: Duration = Duration::from_secs(6 * 3600);

const SAVED_EPISODE_FAILURE_INTERVAL: Duration = Duration::from_secs(2 * 60);

pub(super) type MetadataOwners = Vec<(String, u64)>;

pub(super) struct SavedEpisodeRefresh {
    pub(super) type_: String,
    pub(super) id: String,
    pub(super) sources: VecDeque<String>,
    pub(super) interval: Duration,
}

fn metadata_owners(state: &Shared) -> MetadataOwners {
    state
        .installed
        .iter()
        .filter(|addon| addon.enabled && addon.available && addon.manifest.has_meta())
        .map(|addon| (addon.url.clone(), addon.generation))
        .collect()
}

pub(super) fn reserve_saved_episode_refresh(
    state: &mut Shared,
    revision: u64,
    now: std::time::Instant,
    wall_now: u64,
) -> VecDeque<SavedEpisodeRefresh> {
    if state.restoring_models
        || state.loading_addons
        || state
            .saved_episode_refresh_next
            .is_some_and(|(rev, at)| rev == revision && now < at)
        || state
            .metadata_prefetch
            .values()
            .any(|job| job.retry_at.is_none())
    {
        return VecDeque::new();
    }
    let mut history = HashMap::<&str, u64>::new();
    for progress in state
        .progress
        .values()
        .filter(|p| p.watched || p.position_secs > 0.0 || p.play_count > 0)
    {
        history
            .entry(&progress.series_id)
            .and_modify(|at| *at = (*at).max(progress.updated_at_secs))
            .or_insert(progress.updated_at_secs);
    }
    let mut candidates = state
        .entries
        .iter()
        .filter_map(|entry| {
            if entry.type_ == "movie" || entry.type_.is_empty() || entry.id.is_empty() {
                return None;
            }
            let owner = profiles::ProfileStore::capture();
            let has_reminder = release_reminders::subscribed(&owner, &entry.type_, &entry.id);
            if !entry.allows_episode_refresh(has_reminder) {
                return None;
            }
            let scheduled =
                has_reminder || smart_offline::enabled_title(&owner, &entry.type_, &entry.id);
            let last_watched = history
                .get(entry.id.as_str())
                .copied()
                .or_else(|| scheduled.then_some(wall_now))?;
            let previous = state
                .metadata_prefetch
                .get(&(entry.type_.clone(), entry.id.clone()));
            if previous.is_some_and(|job| {
                job.revision == revision && job.retry_at.is_none_or(|at| now < at)
            }) {
                return None;
            }
            let sources = state
                .installed
                .iter()
                .filter(|addon| {
                    addon.enabled
                        && addon.available
                        && addon.manifest.accepts("meta", &entry.type_, &entry.id)
                })
                .filter_map(|addon| Addon::new(&addon.url).ok())
                .map(|addon| addon.meta_url(&entry.type_, &entry.id))
                .collect::<VecDeque<_>>();
            if sources.is_empty() {
                return None;
            }
            let interval = if wall_now.saturating_sub(last_watched) < 30 * 24 * 3600 {
                SAVED_EPISODE_RECENT_INTERVAL
            } else {
                SAVED_EPISODE_OLD_INTERVAL
            };
            Some((
                previous.and_then(|job| job.retry_at),
                std::cmp::Reverse(last_watched),
                SavedEpisodeRefresh {
                    type_: entry.type_.clone(),
                    id: entry.id.clone(),
                    sources,
                    interval,
                },
            ))
        })
        .collect::<Vec<_>>();
    // Reserve half the budget for overdue recently watched titles. The other
    // half rotates through unvisited/oldest deadlines, so a large old library
    // neither blocks an active show's next refresh nor loses its own turn.
    candidates.sort_by_key(|(deadline, watched, job)| (*deadline, *watched, job.id.clone()));
    let mut urgent = Vec::new();
    let mut index = 0;
    while index < candidates.len() && urgent.len() < SAVED_EPISODE_BATCH / 2 {
        if candidates[index].0.is_some()
            && candidates[index].2.interval == SAVED_EPISODE_RECENT_INTERVAL
        {
            urgent.push(candidates.remove(index));
        } else {
            index += 1;
        }
    }
    urgent.extend(candidates);
    let candidates = urgent;
    let mut work = VecDeque::new();
    for (_, _, job) in candidates.into_iter().take(SAVED_EPISODE_BATCH) {
        if reserve_metadata_prefetch(state, &job.type_, &job.id, revision, now) {
            work.push_back(job);
        }
    }
    if !work.is_empty() {
        state.saved_episode_refresh_next = Some((revision, now + SAVED_EPISODE_BATCH_INTERVAL));
    }
    work
}

/// Fill an entry's empty display name and poster; returns whether it changed.
pub(super) fn fill_library_identity(entry: &mut LibraryEntry, item: &MetaItem) -> bool {
    let mut changed = false;
    let name = item.preview.title();
    if entry.name.trim().is_empty() && !name.trim().is_empty() {
        entry.name = name.trim().to_owned();
        changed = true;
    }
    if entry.poster_url.trim().is_empty()
        && let Some(poster) = item
            .preview
            .poster
            .as_ref()
            .filter(|p| !p.trim().is_empty())
    {
        entry.poster_url = poster.clone();
        changed = true;
    }
    changed
}

fn saved_name_present(bridge: &Bridge, type_: &str, id: &str) -> bool {
    bridge
        .shared
        .lock()
        .unwrap()
        .entries
        .iter()
        .find(|e| e.type_ == type_ && e.id == id)
        .is_none_or(|e| !e.name.trim().is_empty())
}

pub(super) fn reserve_metadata_prefetch(
    state: &mut Shared,
    type_: &str,
    id: &str,
    revision: u64,
    now: std::time::Instant,
) -> bool {
    let key = (type_.to_owned(), id.to_owned());
    if state.metadata_prefetch.get(&key).is_some_and(|previous| {
        previous.retry_at.is_none()
            || (previous.revision == revision && previous.retry_at.is_some_and(|at| now < at))
    }) {
        return false;
    }
    state.metadata_prefetch.insert(
        key,
        MetadataPrefetch {
            revision,
            retry_at: None,
        },
    );
    true
}

impl Bridge {
    /// Prefetch season/episode metadata for catalog items in the background.
    /// Results are written to the disk cache so `prepare_episodes` finds them
    /// instantly when the user opens a series.
    pub(in crate::app) fn prefetch_background_meta(&self, metas: &[MetaPreview], _generation: u64) {
        // Resolve the current type label once.
        let current_type = {
            let state = self.shared.lock().unwrap();
            state
                .type_defs
                .get(state.chosen_type)
                .map(|td| td.type_.clone())
                .unwrap_or_default()
        };
        eprintln!(
            "prefetch: current_type={:?}, chosen_type={}, type_defs_len={}",
            current_type,
            {
                let state = self.shared.lock().unwrap();
                state.chosen_type
            },
            {
                let state = self.shared.lock().unwrap();
                state.type_defs.len()
            }
        );

        let titles: Vec<(String, String)> = metas
            .iter()
            .map(|m| {
                let t = if m.type_.is_empty() {
                    &current_type
                } else {
                    &m.type_
                };
                (t.clone(), m.id.clone())
            })
            .filter(|(t, id)| t != "movie" && !id.is_empty())
            .collect();
        if titles.is_empty() {
            return;
        }
        // Two storage reads per card, and episode lists can be long: the UI
        // thread only starts the check.
        let bridge = self.clone();
        let context = profiles::capture();
        thread::spawn(move || {
            // Collect items missing episodes or header text. Episodes alone
            // aren't enough: without cached description/genres the detail
            // open still needs a network round-trip for pills + synopsis, so
            // those items are prefetched again for the header.
            let total = titles.len();
            let candidates: Vec<(String, String)> = titles
                .into_iter()
                .filter(|(t, id)| {
                    !(read_episodes_cache_for(t, id).is_some() && header_text_cached(t, id))
                })
                .collect();
            eprintln!(
                "prefetch: {} candidates from {total} titles",
                candidates.len()
            );
            if profiles::is_current(&context) {
                bridge.prefetch_meta_pairs(candidates);
            }
        });
    }

    /// Prefetch metadata for a list of `(type_, id)` entries in the
    /// background, writing results to the disk cache so `prepare_episodes`
    /// renders instantly. Shared by the catalog grid and the library page.
    pub(in crate::app) fn prefetch_meta_pairs(&self, pairs: Vec<(String, String)>) {
        if pairs.is_empty() {
            return;
        }
        // Early-out: need at least one addon with meta support.
        let installed: Vec<Installed> = {
            let state = self.shared.lock().unwrap();
            state
                .installed
                .iter()
                .filter(|a| a.enabled && a.available && a.manifest.has_meta())
                .cloned()
                .collect()
        };
        if installed.is_empty() {
            eprintln!("prefetch: no addons with meta support, skipping");
            return;
        }
        eprintln!("prefetch: {} addon(s) with meta support", installed.len());

        // Work items: one (type_, id) pair with the meta URLs of every
        // meta-capable addon, tried in order. Fetched sequentially via
        // fetch-continuations.
        let revision = nova_providers::metadata_revision();
        let work: Vec<(String, String, Vec<String>)> = pairs
            .iter()
            .filter_map(|(type_, id)| {
                let urls: Vec<String> = installed
                    .iter()
                    .filter(|cand| cand.manifest.accepts("meta", type_, id))
                    .filter_map(|cand| Addon::new(&cand.url).ok())
                    .map(|a| a.meta_url(type_, id))
                    .collect();
                // Pending manifests and unsupported identities must not
                // consume the retry window before a fetch is possible.
                if urls.is_empty()
                    || !reserve_metadata_prefetch(
                        &mut self.shared.lock().unwrap(),
                        type_,
                        id,
                        revision,
                        std::time::Instant::now(),
                    )
                {
                    return None;
                }
                Some((type_.clone(), id.clone(), urls))
            })
            .collect();
        if work.is_empty() {
            return;
        }

        let bridge = self.clone();
        fn run(
            bridge: Bridge,
            mut work: VecDeque<(String, String, Vec<String>)>,
            mut cached: u32,
            revision: u64,
        ) {
            // Next pair?
            let Some((type_, id, mut urls)) = work.pop_front() else {
                let msg = text::prefetch_done(cached as usize);
                eprintln!("prefetch: {msg}");
                let _ = crate::app::profiles::invoke_from_event_loop(move || {
                    // Newly cached episode lists feed badges/checks/Home.
                    bridge.request_progress_projection();
                    if nova_providers::metadata_revision() != revision
                        && bridge.app().is_some_and(|app| app.get_show_library())
                    {
                        // A manifest may have changed while the old snapshot
                        // was fetching. Revisit those pairs with the new broker.
                        bridge.prefetch_library_meta();
                    }
                });
                return;
            };
            // Skip pairs whose modal was opened while prefetching.
            {
                let state = bridge.shared.lock().unwrap();
                if state
                    .modal_item
                    .as_ref()
                    .map(|m| m.id == id && m.type_ == type_)
                    .unwrap_or(false)
                {
                    drop(state);
                    bridge.finish_metadata_prefetch(&type_, &id, false);
                    run(bridge, work, cached, revision);
                    return;
                }
            }
            if urls.is_empty() {
                eprintln!("prefetch: no addon provided episodes for {type_}/{id}");
                bridge.finish_metadata_prefetch(&type_, &id, false);
                run(bridge, work, cached, revision);
                return;
            }
            let url = urls.remove(0);
            let bridge2 = bridge.clone();
            net::fetch_bytes(url, move |result| {
                let mut pair_done = false;
                match result {
                    Err(e) => {
                        eprintln!(
                            "prefetch: meta fetch failed for {type_}/{id}: {}",
                            e.to_message()
                        );
                    }
                    Ok(bytes) => match Addon::parse_meta(&bytes) {
                        Ok(Some(item)) if meta_matches_request(&item, &type_, &id) => {
                            // Cache the header (background/description/genres/
                            // year) alongside episodes: the prefetch used to
                            // discard it, so pills + synopsis still needed a
                            // network round-trip on open.
                            if let Some(poster) = item
                                .preview
                                .poster
                                .as_ref()
                                .filter(|url| !url.trim().is_empty())
                            {
                                let bridge = bridge2.clone();
                                let poster = poster.clone();
                                let poster_type = type_.clone();
                                let poster_id = id.clone();
                                let _ = crate::app::profiles::invoke_from_event_loop(move || {
                                    bridge.load_discover_poster(poster_type, poster_id, poster);
                                });
                            }
                            if bridge2.cache_background_meta(&type_, &id, &item) > 0 {
                                cached += 1;
                                pair_done = true;
                            }
                            // Movies need the same identity/artwork enrichment
                            // even though they have no season episode list.
                            pair_done |= type_ == "movie";
                        }
                        Ok(_) => {
                            eprintln!("prefetch: addon returned None for {type_}/{id}");
                        }
                        Err(e) => {
                            eprintln!("prefetch: meta parse failed for {type_}/{id}: {e}");
                        }
                    },
                }
                if pair_done {
                    bridge2.finish_metadata_prefetch(&type_, &id, true);
                } else {
                    // Try the next addon URL for this pair.
                    work.push_front((type_, id, urls));
                }
                // Admission rejection can complete synchronously. Post the next
                // request so a large library cannot recurse through all pairs.
                // Parsing and cache writes above remain on the fetch worker.
                let remaining = Arc::new(Mutex::new(Some(work)));
                let queued = remaining.clone();
                let next = bridge2.clone();
                if profiles::invoke_from_event_loop(move || {
                    let work = queued.lock().unwrap().take().unwrap_or_default();
                    run(next, work, cached, revision);
                })
                .is_err()
                {
                    // No continuation will run: retire reservations instead of
                    // leaving this owner's prefetch rows permanently pending.
                    if let Some(work) = remaining.lock().unwrap().take() {
                        for (type_, id, _) in work {
                            bridge2.finish_metadata_prefetch(&type_, &id, false);
                        }
                    }
                }
            });
        }

        run(bridge, work.into(), 0, revision);
    }

    /// Both missing-metadata prefetch and failed-image repair receive enriched
    /// native responses. Keep their mappings instead of discarding everything
    /// except the poster, so Library recovery does not require opening Detail.
    pub(in crate::app) fn cache_background_meta(
        &self,
        type_: &str,
        id: &str,
        item: &MetaItem,
    ) -> usize {
        if !meta_matches_request(item, type_, id) {
            return 0;
        }
        let header = meta_header_from_item(item);
        merge_meta_header_for(type_, id, &header);
        self.fill_saved_library_identity(type_, id, item);
        if !header.background_url.is_empty() {
            self.persist_backdrop_for(type_, id, &header.background_url);
        }
        self.persist_header_for(
            type_,
            id,
            &header.genres,
            &header.description,
            &header.year,
            false,
        );
        if item.videos.is_empty() {
            return 0;
        }
        write_episode_meta_cache_for(type_, id, item).len()
    }

    /// A saved entry without a name or poster renders as a blank card. Fill
    /// only those empty fields from a confirmed response; never rename.
    fn fill_saved_library_identity(&self, type_: &str, id: &str, item: &MetaItem) {
        let changed = {
            let mut state = self.shared.lock().unwrap();
            state
                .entries
                .iter_mut()
                .find(|e| e.type_ == type_ && e.id == id)
                .is_some_and(|entry| fill_library_identity(entry, item))
        };
        if !changed {
            return;
        }
        let Some(_reservation) = persistence::reserve(1) else {
            return;
        };
        self.persist_library();
        let bridge = self.clone();
        let _ = profiles::invoke_from_event_loop(move || bridge.apply_library_to_ui());
    }

    fn finish_metadata_prefetch(&self, type_: &str, id: &str, success: bool) {
        if let Some(prefetch) = self
            .shared
            .lock()
            .unwrap()
            .metadata_prefetch
            .get_mut(&(type_.into(), id.into()))
        {
            prefetch.retry_at = Some(
                std::time::Instant::now() + Duration::from_secs(if success { 5 * 60 } else { 60 }),
            );
        }
    }

    /// Fill missing Library metadata through Detail's enrichment transport.
    /// Complete cached entries keep their cache; failed/missing images trigger
    /// their own repair path, which also saves any newly confirmed mappings.
    pub(in crate::app) fn prefetch_library_meta(&self) {
        let (entries, displayed) = {
            let mut state = self.shared.lock().unwrap();
            if state.library_prefetch_preparing || state.restoring_models {
                return;
            }
            state.library_prefetch_preparing = true;
            (
                state
                    .entries
                    .iter()
                    .map(|e| {
                        (
                            e.type_.clone(),
                            e.id.clone(),
                            (!e.description.is_empty() || !e.genres.is_empty())
                                && !e.name.trim().is_empty(),
                        )
                    })
                    .collect::<Vec<_>>(),
                state.library_displayed.clone(),
            )
        };
        let bridge = self.clone();
        let context = profiles::capture();
        thread::spawn(move || {
            let order = displayed
                .into_iter()
                .enumerate()
                .map(|(i, key)| (key, i))
                .collect::<HashMap<_, _>>();
            // Entries saved without a media type match no meta resource; they
            // take a separate type-discovery path below.
            let untyped = entries
                .iter()
                .filter(|(type_, id, _)| type_.is_empty() && !id.is_empty())
                .map(|(_, id, _)| id.clone())
                .collect::<Vec<_>>();
            let mut entries = entries;
            entries.sort_by_key(|(type_, id, _)| {
                order
                    .get(&(type_.clone(), id.clone()))
                    .copied()
                    .unwrap_or(usize::MAX)
            });
            let mut pairs = entries
                .into_iter()
                .filter_map(|(type_, id, text)| {
                    if !profiles::is_current(&context) || type_.is_empty() || id.is_empty() {
                        return None;
                    }
                    // An unnamed entry always refetches: its card has no title.
                    let has_text = text
                        || (header_text_cached(&type_, &id)
                            && saved_name_present(&bridge, &type_, &id));
                    let has_episodes = type_ == "movie"
                        || read_episodes_cache_for(&type_, &id).is_some_and(|v| !v.is_empty());
                    (!(has_text && has_episodes)).then_some((type_, id))
                })
                .collect::<Vec<_>>();
            let saved = {
                let mut state = bridge.shared.lock().unwrap();
                state.library_prefetch_preparing = false;
                state
                    .entries
                    .iter()
                    .map(|e| (e.type_.clone(), e.id.clone()))
                    .collect::<HashSet<_>>()
            };
            pairs.retain(|key| saved.contains(key));
            if profiles::is_current(&context) {
                bridge.prefetch_meta_pairs(pairs);
                bridge.repair_untyped_library_entries(untyped, context.clone());
            }
        });
    }

    /// Older imports could save an entry with an empty media type (and often
    /// no name or poster). Such a card stays blank because every metadata
    /// request is keyed by type. Ask meta addons for the ID as a series, then
    /// as a movie, and adopt the first response that names that exact ID.
    /// Series go first and need episodes: Cinemeta answers any IMDb ID as a
    /// movie, turning a show into the TMDB movie that shares its number (Good
    /// Omens came back as a 2013 AC/DC documentary), but only answers real
    /// shows as series.
    pub(in crate::app) fn repair_untyped_library_entries(
        &self,
        ids: Vec<String>,
        context: profiles::Context,
    ) {
        if ids.is_empty() {
            return;
        }
        let installed: Vec<Installed> = {
            let state = self.shared.lock().unwrap();
            state
                .installed
                .iter()
                .filter(|a| a.enabled && a.available && a.manifest.has_meta())
                .cloned()
                .collect()
        };
        let revision = nova_providers::metadata_revision();
        let work: VecDeque<(String, Vec<(String, String)>)> = ids
            .into_iter()
            .filter_map(|id| {
                let mut urls = Vec::new();
                for type_ in ["series", "movie"] {
                    for addon in installed
                        .iter()
                        .filter(|a| a.manifest.accepts("meta", type_, &id))
                        .filter_map(|a| Addon::new(&a.url).ok())
                    {
                        urls.push((type_.to_owned(), addon.meta_url(type_, &id)));
                    }
                }
                (!urls.is_empty()
                    && reserve_metadata_prefetch(
                        &mut self.shared.lock().unwrap(),
                        "",
                        &id,
                        revision,
                        std::time::Instant::now(),
                    ))
                .then_some((id, urls))
            })
            .collect();
        fn run(
            bridge: Bridge,
            mut work: VecDeque<(String, Vec<(String, String)>)>,
            context: profiles::Context,
        ) {
            let Some((id, mut urls)) = work.pop_front() else {
                return;
            };
            if urls.is_empty() || !profiles::is_current(&context) {
                bridge.finish_metadata_prefetch("", &id, false);
                run(bridge, work, context);
                return;
            }
            let (type_, url) = urls.remove(0);
            let bridge2 = bridge.clone();
            net::fetch_bytes(url, move |result| {
                let item = result
                    .ok()
                    .and_then(|bytes| Addon::parse_meta(&bytes).ok().flatten())
                    .filter(|item| {
                        meta_matches_request(item, &type_, &id)
                            && !item.preview.title().trim().is_empty()
                            && (type_ != "series" || !item.videos.is_empty())
                    });
                if let Some(item) = item {
                    bridge2.cache_background_meta(&type_, &id, &item);
                    bridge2.finish_metadata_prefetch("", &id, true);
                    let adopt = bridge2.clone();
                    let adopt_context = context.clone();
                    let _ = profiles::invoke_from_event_loop(move || {
                        if profiles::is_current(&adopt_context) {
                            adopt.adopt_untyped_library_entry(&id, &type_, &item);
                        }
                    });
                } else {
                    work.push_front((id, urls));
                }
                // Post the next request, as the prefetch does, so a large
                // library cannot recurse through every entry synchronously.
                let remaining = Arc::new(Mutex::new(Some(work)));
                let queued = remaining.clone();
                let next = bridge2.clone();
                let next_context = context.clone();
                if profiles::invoke_from_event_loop(move || {
                    let work = queued.lock().unwrap().take().unwrap_or_default();
                    run(next, work, next_context);
                })
                .is_err()
                    && let Some(work) = remaining.lock().unwrap().take()
                {
                    for (id, _) in work {
                        bridge2.finish_metadata_prefetch("", &id, false);
                    }
                }
            });
        }
        run(self.clone(), work, context);
    }

    /// Give an untyped entry the confirmed type and fill only empty fields.
    /// When the typed entry already exists, the untyped duplicate is dropped.
    fn adopt_untyped_library_entry(&self, id: &str, type_: &str, item: &MetaItem) {
        let Some(_reservation) = persistence::reserve(1) else {
            return;
        };
        let header = meta_header_from_item(item);
        let changed = {
            let mut state = self.shared.lock().unwrap();
            let Some(index) = state
                .entries
                .iter()
                .position(|e| e.type_.is_empty() && e.id == id)
            else {
                return;
            };
            if state.entries.iter().any(|e| e.type_ == type_ && e.id == id) {
                state.entries.remove(index);
            } else {
                let entry = &mut state.entries[index];
                entry.type_ = type_.into();
                fill_library_identity(entry, item);
                if entry.year.is_empty() {
                    entry.year = header.year.clone();
                }
                if entry.background_url.is_empty() {
                    entry.background_url = header.background_url.clone();
                }
                if entry.genres.is_empty() {
                    entry.genres = header.genres.clone();
                }
                if entry.description.is_empty() {
                    entry.description = header.description.clone();
                }
            }
            true
        };
        if changed {
            self.persist_library();
            self.apply_library_to_ui();
        }
    }

    /// Revalidate watched saved series even when their cache looks complete.
    /// Completion/Ended is derived from that same inventory and cannot be used
    /// to decide that a title will never gain a new season.
    pub(in crate::app) fn refresh_saved_episode_metadata(&self) {
        let Some(app) = self.app() else {
            return;
        };
        if !remote_playback::is_foreground()
            || !app.window().is_visible()
            || app.window().is_minimized()
            || (!app.get_show_home() && !app.get_show_library() && !app.get_show_calendar())
            || app.get_player_open()
            || app.get_modal_visible()
        {
            return;
        }
        {
            let mut state = self.shared.lock().unwrap();
            if state.saved_episode_refresh_preparing
                || state.restoring_models
                || state.saved_episode_refresh_next.is_some_and(|(rev, at)| {
                    rev == nova_providers::metadata_revision() && std::time::Instant::now() < at
                })
                || state
                    .metadata_prefetch
                    .values()
                    .any(|job| job.retry_at.is_none())
            {
                return;
            }
            state.saved_episode_refresh_preparing = true;
        }
        let bridge = self.clone();
        let context = profiles::capture();
        thread::spawn(move || {
            let version = progress_projection::revision();
            let revision = nova_providers::metadata_revision();
            let current =
                || profiles::is_current(&context) && progress_projection::revision() == version;
            let mut prepared = progress_projection::snapshot(&bridge, current);
            if let Some(data) = prepared.as_mut() {
                let state = bridge.shared.lock().unwrap();
                data.installed = state.installed.clone();
                data.metadata_prefetch = state.metadata_prefetch.clone();
                data.saved_episode_refresh_next = state.saved_episode_refresh_next;
                data.loading_addons = state.loading_addons;
            }
            let owners = prepared.as_ref().map(metadata_owners).unwrap_or_default();
            let work = prepared
                .as_mut()
                .map(|data| {
                    reserve_saved_episode_refresh(
                        data,
                        revision,
                        std::time::Instant::now(),
                        now_secs(),
                    )
                })
                .unwrap_or_default();
            let _ = profiles::invoke_from_event_loop(move || {
                let accepted = {
                    let mut state = bridge.shared.lock().unwrap();
                    state.saved_episode_refresh_preparing = false;
                    if progress_projection::revision() != version
                        || nova_providers::metadata_revision() != revision
                        || metadata_owners(&state) != owners
                    {
                        drop(state);
                        bridge.refresh_saved_episode_metadata();
                        return;
                    }
                    // Claim only the bounded prepared batch against current
                    // reservations; a concurrent missing-metadata pass wins.
                    let mut accepted = VecDeque::new();
                    if !state
                        .metadata_prefetch
                        .values()
                        .any(|job| job.retry_at.is_none())
                    {
                        for job in work {
                            if state
                                .entries
                                .iter()
                                .any(|e| e.id == job.id && e.type_ == job.type_)
                                && reserve_metadata_prefetch(
                                    &mut state,
                                    &job.type_,
                                    &job.id,
                                    revision,
                                    std::time::Instant::now(),
                                )
                            {
                                accepted.push_back(job);
                            }
                        }
                    }
                    if !accepted.is_empty() {
                        state.saved_episode_refresh_next = Some((
                            revision,
                            std::time::Instant::now() + SAVED_EPISODE_BATCH_INTERVAL,
                        ));
                    }
                    accepted
                };
                bridge.run_saved_episode_refresh(accepted, owners, revision);
            });
        });
    }

    fn finish_saved_episode_refresh(&self, job: &SavedEpisodeRefresh, success: bool) {
        let owner = profiles::ProfileStore::capture();
        if release_reminders::subscribed(&owner, &job.type_, &job.id) {
            release_reminders::note_metadata_refresh(
                &owner,
                if success {
                    Ok(())
                } else {
                    Err(text::tr("Metadata refresh pending; cached schedule retained").into())
                },
            );
        }
        if let Some(prefetch) = self
            .shared
            .lock()
            .unwrap()
            .metadata_prefetch
            .get_mut(&(job.type_.clone(), job.id.clone()))
        {
            prefetch.retry_at = Some(
                std::time::Instant::now()
                    + if success {
                        job.interval
                    } else {
                        SAVED_EPISODE_FAILURE_INTERVAL
                    },
            );
        }
    }

    fn run_saved_episode_refresh(
        &self,
        mut work: VecDeque<SavedEpisodeRefresh>,
        owners: MetadataOwners,
        revision: u64,
    ) {
        let Some(mut job) = work.pop_front() else {
            return;
        };
        let current = {
            let state = self.shared.lock().unwrap();
            remote_playback::is_foreground()
                && self.app().is_some_and(|app| {
                    app.window().is_visible()
                        && !app.window().is_minimized()
                        && (app.get_show_home()
                            || app.get_show_library()
                            || app.get_show_calendar())
                        && !app.get_player_open()
                        && !app.get_modal_visible()
                })
                && metadata_owners(&state) == owners
                && revision == nova_providers::metadata_revision()
        };
        if !current {
            self.finish_saved_episode_refresh(&job, false);
            for pending in &work {
                self.finish_saved_episode_refresh(pending, false);
            }
            self.shared.lock().unwrap().saved_episode_refresh_next = None;
            return;
        }
        let eligible = self.shared.lock().unwrap().entries.iter().any(|entry| {
            entry.id == job.id
                && entry.type_ == job.type_
                && entry.allows_episode_refresh(release_reminders::subscribed(
                    &profiles::ProfileStore::capture(),
                    &entry.type_,
                    &entry.id,
                ))
        });
        let Some(url) = job.sources.pop_front().filter(|_| eligible) else {
            self.finish_saved_episode_refresh(&job, false);
            self.run_saved_episode_refresh(work, owners, revision);
            return;
        };
        // Detail or another metadata request may publish while this slower
        // background fetch is in flight. Keep that newer inventory intact.
        // The episode list is read, compared and written on workers: each
        // was a full read (zstd, JSON) or a write behind the persistence
        // barrier on the UI thread, once per saved title.
        let bridge = self.clone();
        thread::spawn(move || {
            let baseline = storage::get_str(&episodes_key(&job.type_, &job.id));
            net::fetch_bytes(url, move |result| {
                let item = result
                    .ok()
                    .and_then(|bytes| Addon::parse_meta(&bytes).ok().flatten())
                    .filter(|item| meta_matches_request(item, &job.type_, &job.id));
                // Publication is UI-thread/profile gated: old profile completions
                // cannot mutate replacement Shared state or its caches. Validate
                // the source generation/inventory again after the HTTP/broker work.
                let _ = profiles::invoke_from_event_loop(move || {
                    let current = {
                        let state = bridge.shared.lock().unwrap();
                        metadata_owners(&state) == owners
                            && revision == nova_providers::metadata_revision()
                            && state.entries.iter().any(|entry| {
                                entry.id == job.id
                                    && entry.type_ == job.type_
                                    && entry.allows_episode_refresh(release_reminders::subscribed(
                                        &profiles::ProfileStore::capture(),
                                        &entry.type_,
                                        &entry.id,
                                    ))
                            })
                    };
                    if !current {
                        bridge.finish_saved_episode_refresh(&job, false);
                        bridge.run_saved_episode_refresh(work, owners, revision);
                        return;
                    }
                    let Some(item) = item else {
                        // A failed/empty source must not replace the known episode
                        // list; try the next accepting addon within the same slot.
                        work.push_front(job);
                        bridge.run_saved_episode_refresh(work, owners, revision);
                        return;
                    };
                    let worker = bridge.clone();
                    thread::spawn(move || {
                        let unchanged =
                            storage::get_str(&episodes_key(&job.type_, &job.id)) == baseline;
                        let cached = unchanged
                            && worker.cache_background_meta(&job.type_, &job.id, &item) > 0;
                        let _ = profiles::invoke_from_event_loop(move || {
                            if !unchanged {
                                worker.finish_saved_episode_refresh(&job, false);
                            } else if cached {
                                worker.finish_saved_episode_refresh(&job, true);
                                worker.request_progress_projection();
                            } else {
                                work.push_front(job);
                            }
                            worker.run_saved_episode_refresh(work, owners, revision);
                        });
                    });
                });
            });
        });
    }
}
