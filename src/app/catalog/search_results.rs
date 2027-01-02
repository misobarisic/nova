//! Running a search and publishing its results.
use super::*;

impl Bridge {
    /// Invalidate the previous query as soon as the user edits the field.
    /// Schedule the next request after a short quiet period; a late response
    /// from the old query must not repopulate results while the user types.
    pub(in crate::app) fn search_edited(&self, text: &str) {
        self.activate_search_filters();
        let has_query = text.trim().chars().count() >= 2;
        let app = self.app();
        let results_open = app
            .as_ref()
            .is_some_and(|app| app.get_discover_search_open());
        let keep_results_open = search_results_open_after_edit(text, results_open);
        let generation = {
            let mut state = self.shared.lock().unwrap();
            state.search_generation = state.search_generation.wrapping_add(1);
            state.search = text.trim().to_owned();
            state.search_targets.clear();
            state.search_previews.clear();
            state.search_poster_inflight.clear();
            state.search_pending_requests = 0;
            state.search_awaiting = has_query;
            state.search_loading_more = false;
            state.search_generation
        };

        if let Some(app) = app {
            app.set_discover_search_animate_results(true);
            app.set_search_results(Rc::new(VecModel::<MediaCard>::from(vec![])).into());
            // The numbers stay, dimmed, until this query has its own.
            set_search_scope_counts(&app, text, [0; 6], false, false);
            app.set_search_loading(has_query);
            app.set_search_loading_more(false);
            app.set_search_can_load_more(false);
            let empty_hint = if has_query {
                text::tr("No results for this search.")
            } else {
                text::tr("Type at least 2 characters to search.")
            };
            app.set_search_empty_hint(SharedString::from(empty_hint));
            if has_query {
                app.set_discover_search_scroll_y(0.0);
                app.set_discover_kb_zone(2);
                app.set_discover_kb_ctl(3);
            }
            // Once results are open, keep them open while the user edits
            // below the minimum; Back is the explicit way out of search.
            app.set_discover_search_open(keep_results_open);
        }

        self.refresh_local_search(text);

        if has_query {
            let query = text.to_string();
            let bridge = self.clone();
            let context = profiles::capture();
            slint::Timer::single_shot(Duration::from_millis(350), move || {
                if !profiles::is_current(&context) {
                    return;
                }
                let current = bridge.shared.lock().unwrap().search_generation == generation;
                if current {
                    bridge.start_search(&query, false);
                }
            });
        }
    }

    pub(in crate::app) fn submit_search(&self, text: &str) {
        self.start_search(text, true);
    }

    pub(super) fn start_search(&self, text: &str, focus_search: bool) {
        self.activate_search_filters();
        let trimmed = text.trim().to_string();
        if trimmed.chars().count() < 2 {
            self.search_edited(&trimmed);
            return;
        }

        let (generation, target_count) = {
            let mut state = self.shared.lock().unwrap();
            state.search_generation = state.search_generation.wrapping_add(1);
            let generation = state.search_generation;
            state.search = trimmed.clone();
            state.search_previews.clear();
            state.search_targets =
                if profile_policy::restricted() && !profile_policy::management_browsing() {
                    vec![SearchTarget {
                        addon_url: String::new(),
                        type_: String::new(),
                        catalog_id: String::new(),
                        genre_options: Vec::new(),
                        genre: String::new(),
                        supports_skip: false,
                        next_skip: 0,
                        exhausted: true,
                        page_fingerprints: HashSet::new(),
                        results: profile_policy::local_previews(&trimmed).into(),
                    }]
                } else {
                    filtered_search_targets(&state.installed, &state.search_filters)
                };
            state.search_pending_requests = 0;
            state.search_awaiting = false;
            state.search_loading_more = false;
            state.search_poster_inflight.clear();
            (generation, state.search_targets.len())
        };

        if let Some(app) = self.app() {
            // Debounced requests must not rewrite an editor whose trailing
            // space is waiting for the next word (especially on Windows).
            if focus_search {
                app.set_search_text(SharedString::from(text));
            }
            app.set_discover_search_animate_results(true);
            app.set_search_results(Rc::new(VecModel::<MediaCard>::from(vec![])).into());
            app.set_discover_search_open(true);
            app.set_discover_search_scroll_y(0.0);
            app.set_discover_kb_idx(0);
            if focus_search {
                app.set_discover_kb_zone(2);
                app.set_discover_kb_ctl(3);
            }
            app.set_search_loading(true);
            app.set_search_loading_more(false);
            app.set_search_can_load_more(false);
            app.set_search_empty_hint(SharedString::from(text::tr("No results for this search.")));
        }

        self.refresh_local_search(&trimmed);
        if target_count == 0
            || profile_policy::restricted() && !profile_policy::management_browsing()
        {
            self.remember_search(&trimmed);
        }

        if profile_policy::restricted() && !profile_policy::management_browsing() {
            self.apply_search_results(generation, Vec::new(), false);
            return;
        }
        let targets = (0..target_count).collect();
        self.fetch_search_pages(generation, trimmed, targets, false);
    }

    /// Search the session's enabled catalogs whose manifests declare `search`.
    /// Browse selection is intentionally not modified by a query.
    fn fetch_search_pages(
        &self,
        generation: u64,
        query: String,
        target_indices: Vec<usize>,
        append: bool,
    ) {
        let work: Vec<(usize, String, String, SearchSourceReceipt)> = {
            let mut state = self.shared.lock().unwrap();
            if generation != state.search_generation {
                return;
            }
            let work = target_indices
                .into_iter()
                .filter_map(|index| {
                    let target = state.search_targets.get(index)?;
                    let installed = state.installed.iter().find(|source| {
                        source.url == target.addon_url && source.enabled && source.available
                    })?;
                    let source = SearchSourceReceipt {
                        url: installed.url.clone(),
                        generation: installed.generation,
                        enabled: installed.enabled,
                        available: installed.available,
                    };
                    let addon = Addon::new(&target.addon_url).ok()?;
                    let mut extras = vec![("search", query.clone())];
                    if !target.genre.is_empty() {
                        extras.push(("genre", target.genre.clone()));
                    }
                    if append && target.supports_skip && target.next_skip > 0 {
                        extras.push(("skip", target.next_skip.to_string()));
                    }
                    let refs: Vec<(&str, &str)> = extras
                        .iter()
                        .map(|(key, value)| (*key, value.as_str()))
                        .collect();
                    Some((
                        index,
                        addon.catalog_url(&target.type_, &target.catalog_id, &refs),
                        target.type_.clone(),
                        source,
                    ))
                })
                .collect::<Vec<_>>();
            state.search_pending_requests = work.len();
            work
        };

        if work.is_empty() {
            let bridge = self.clone();
            let _ = crate::app::profiles::invoke_from_event_loop(move || {
                bridge.apply_search_results(generation, Vec::new(), append);
            });
            return;
        }

        for (target_index, url, type_, source) in work {
            let bridge = self.clone();
            net::fetch_bytes(url, move |result| {
                let mut page = result
                    .ok()
                    .and_then(|bytes| Addon::parse_catalog(&bytes).ok());
                if let Some(metas) = &mut page {
                    for meta in metas {
                        if meta.type_.is_empty() {
                            meta.type_ = type_.clone();
                        }
                    }
                }
                let _ = crate::app::profiles::invoke_from_event_loop(move || {
                    let authority_current =
                        bridge.shared.lock().unwrap().installed.iter().any(|now| {
                            now.url == source.url
                                && now.generation == source.generation
                                && now.enabled == source.enabled
                                && now.available == source.available
                        });
                    bridge.apply_search_results(
                        generation,
                        vec![(target_index, if authority_current { page } else { None })],
                        append,
                    );
                });
            });
        }
    }

    #[cfg(test)]
    pub(in crate::app) fn search_test_admit_page(&self, generation: u64, page: Vec<MetaPreview>) {
        self.apply_search_results(generation, vec![(0, Some(page))], false);
    }

    pub(in crate::app) fn repaint_search(&self) {
        let generation = self.shared.lock().unwrap().search_generation;
        self.apply_search_results(generation, Vec::new(), false);
    }

    /// Apply each completed source page immediately, preserving deterministic
    /// source ordering and independent cursors for catalogs that support skip.
    pub(super) fn apply_search_results(
        &self,
        generation: u64,
        pages: Vec<(usize, Option<Vec<MetaPreview>>)>,
        append: bool,
    ) {
        #[cfg(test)]
        if std::env::var_os("NOVA_UI05_LEGACY").is_some() {
            self.apply_search_results_legacy(generation, pages, append);
            return;
        }
        #[cfg(test)]
        let began = std::time::Instant::now();
        #[cfg(test)]
        let allocation_scope = search_publication_bench::AllocationScope::begin();
        #[cfg(test)]
        let (ingress_wait_ns, ingress_hold_ns);
        let context = profiles::capture();
        if !profiles::is_current(&context) {
            return;
        }
        let (mut input, retired, needs_retraction) = {
            #[cfg(test)]
            let lock_waiting = std::time::Instant::now();
            let mut state = self.shared.lock().unwrap();
            #[cfg(test)]
            {
                ingress_wait_ns = lock_waiting.elapsed().as_nanos().min(u64::MAX as u128) as u64;
            }
            #[cfg(test)]
            let lock_held = std::time::Instant::now();
            if state.search_generation != generation {
                return;
            }
            let stamp = state
                .unified_search
                .presentation_stamp(self.downloads.clone());
            let local = state.unified_search.projection_local();
            let sources = state
                .installed
                .iter()
                .map(|source| SearchSourceReceipt {
                    url: source.url.clone(),
                    generation: source.generation,
                    enabled: source.enabled,
                    available: source.available,
                })
                .collect();
            let history_entry =
                SearchHistoryEntry::new(&state.search, &state.search_filters, &state.installed);
            let pending_outcomes = state.search_pending_requests;
            let query = state.search.clone();
            let targets = state.search_targets.clone();
            let Shared {
                entries,
                search_projection: view,
                ..
            } = &mut *state;
            view.capture_entries(entries);
            let needs_retraction = !view.frame.keys.is_empty()
                && (profile_policy::entry_blocked()
                    || view
                        .policy_stamp
                        .as_ref()
                        .is_some_and(|prior| prior.visibility_key() != stamp.visibility_key())
                    || view
                        .published_scope
                        .is_some_and(|scope| scope != local.scope)
                    || !view.last_sources.is_empty() && view.last_sources != sources);
            let mut retired = None;
            if view.generation != generation {
                view.generation = generation;
                view.completed_outcomes = 0;
                view.model_revision = view.model_revision.wrapping_add(1);
                retired = Some(std::mem::take(&mut view.frame));
            }
            view.requested = view.requested.wrapping_add(1);
            let captured = (
                SearchProjectionRequest {
                    context,
                    bridge: self.clone(),
                    generation,
                    query,
                    local,
                    stamp,
                    targets,
                    sources,
                    pages,
                    discarded_outcomes: 0,
                    sequence: view.requested,
                    memory_revision: view.memory_revision,
                    model_revision: view.model_revision,
                    base_entries: view.base_entries.clone(),
                    entry_deltas: view.entry_deltas.clone(),
                    frame: view.frame.clone(),
                    append,
                    #[cfg(test)]
                    ingress: Arc::new(AtomicU64::new(0)),
                    #[cfg(test)]
                    ingress_details: Arc::new(Mutex::new(SearchIngressDetails::default())),
                    pending_outcomes,
                    applied_outcomes: view.completed_outcomes,
                    history_entry,
                },
                retired,
                needs_retraction,
            );
            #[cfg(test)]
            {
                ingress_hold_ns = lock_held.elapsed().as_nanos().min(u64::MAX as u128) as u64;
            }
            captured
        };
        if needs_retraction {
            self.retract_search_projection();
            let state = self.shared.lock().unwrap();
            input.frame = state.search_projection.frame.clone();
            input.model_revision = state.search_projection.model_revision;
        }
        #[cfg(test)]
        let ingress = input.ingress.clone();
        #[cfg(test)]
        let ingress_details = input.ingress_details.clone();
        self.enqueue_search_projection(input);
        drop(retired);
        #[cfg(test)]
        ingress.store(
            u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX),
            Ordering::Release,
        );
        #[cfg(test)]
        {
            *ingress_details.lock().unwrap() = SearchIngressDetails {
                allocator: allocation_scope.finish(),
                wait_ns: ingress_wait_ns,
                hold_ns: ingress_hold_ns,
            };
        }
    }

    pub(in crate::app) fn process_search_projection(
        &self,
        task: (SearchProjectionRequest, SearchProjectionProcessor),
        work: Arc<Mutex<unified_search::SearchWork>>,
    ) {
        #[cfg(test)]
        let preparation_began = std::time::Instant::now();
        #[cfg(test)]
        let preparation_allocations = search_publication_bench::AllocationScope::begin();
        let (request, mut processor) = task;
        let context = request.context.clone();
        let prepared = profiles::with_context(context, || {
            let current = || {
                profiles::is_current(&request.context)
                    && work.lock().unwrap().projection_current(&request)
            };
            let query_current = || {
                profiles::is_current(&request.context)
                    && work.lock().unwrap().projection_query_current(&request)
            };
            processor.prepare(request.clone(), current, query_current)
        });
        drop(request);
        #[cfg(test)]
        let prepared = prepared.map(|mut prepared| {
            prepared.stats.elapsed_ns =
                preparation_began.elapsed().as_nanos().min(u64::MAX as u128) as u64;
            prepared.stats.allocator = preparation_allocations.finish();
            prepared
        });
        work.lock().unwrap().finish_projection(processor);
        if let Some(prepared) = prepared {
            let bridge = prepared.request.bridge.clone();
            let _ = profiles::with_context(prepared.request.context.clone(), || {
                profiles::invoke_from_event_loop(move || {
                    bridge.publish_search_projection(prepared, work)
                })
            });
        }
    }

    fn publish_search_projection(
        &self,
        mut prepared: PreparedSearchProjection,
        work: Arc<Mutex<unified_search::SearchWork>>,
    ) {
        #[cfg(test)]
        let _sample = search_publication_bench::Callback::begin();
        let Some(app) = self.app() else { return };
        if !profiles::is_current(&prepared.request.context)
            || !work.lock().unwrap().projection_current(&prepared.request)
        {
            return;
        }
        let request = &prepared.request;
        if profile_policy::entry_blocked() {
            self.retract_search_projection();
            return;
        }
        let (basis, needs_replan) = {
            #[cfg(test)]
            let lock_sample = search_publication_bench::SharedLock::waiting();
            let mut state = self.shared.lock().unwrap();
            #[cfg(test)]
            let _lock_sample = lock_sample.acquired();
            if state.search_generation != request.generation
                || state.search != request.query
                || state.unified_search.projection_local().scope != request.local.scope
            {
                return;
            }
            let sources: Vec<_> = state
                .installed
                .iter()
                .map(|source| SearchSourceReceipt {
                    url: source.url.clone(),
                    generation: source.generation,
                    enabled: source.enabled,
                    available: source.available,
                })
                .collect();
            if sources != request.sources {
                return;
            }
            {
                let Shared {
                    entries,
                    search_projection,
                    ..
                } = &mut *state;
                search_projection.capture_entries(entries);
            }
            (
                state.search_projection.frame.clone(),
                state.search_projection.model_revision != request.model_revision
                    || state.search_projection.memory_revision != request.memory_revision,
            )
        };
        if needs_replan {
            self.repaint_search();
            return;
        }
        let model = app.get_search_results();
        if model
            .as_any()
            .downcast_ref::<VecModel<MediaCard>>()
            .is_none()
        {
            // The initial empty Slint property need not be a VecModel. Install
            // its mutable model once; retained search delegates keep theirs.
            let initial = model.row_count() == 0 && basis.keys.is_empty();
            app.set_search_results(Rc::new(VecModel::<MediaCard>::from(vec![])).into());
            if !initial {
                self.retract_search_projection();
                self.repaint_search();
                return;
            }
        }
        let model = app.get_search_results();
        if model.row_count() != basis.keys.len() {
            self.retract_search_projection();
            self.repaint_search();
            return;
        }
        #[cfg(test)]
        let card_sample = search_publication_bench::Phase::begin("cards");
        let mut old = HashMap::new();
        for (index, key) in basis.keys.iter().enumerate() {
            if let Some(row) = model.row_data(index) {
                old.insert(key.clone(), (index, row));
            }
        }
        let focused = (app.get_kb_active() && app.get_discover_kb_zone() == 3)
            .then(|| app.get_discover_kb_idx() as usize)
            .and_then(|at| basis.keys.get(at))
            .and_then(|key| prepared.frame.keys.iter().position(|next| next == key));
        let mut cards = Vec::with_capacity(prepared.rows.len());
        let mut poster_jobs = Vec::new();
        for (index, row) in prepared.rows.iter_mut().enumerate() {
            let mut card = MediaCard {
                id: row.key.1.clone().into(),
                title: row.title.clone().into(),
                year: row.context.clone().into(),
                badge: row.badge.clone().into(),
                poster_path: row.poster.clone().into(),
                ..Default::default()
            };
            if let Some((at, painted)) = old.remove(&row.key) {
                if painted.poster_path.as_str()
                    != basis
                        .poster_urls
                        .get(at)
                        .map(String::as_str)
                        .unwrap_or_default()
                    && painted.poster_path.as_str() != row.poster
                {
                    // A direct UI delivery changed the URL after preparation.
                    // Preserve that newer memory paint rather than replaying
                    // the older plain row or capturing Image on the worker.
                    row.poster = painted.poster_path.to_string();
                    card.poster_path = painted.poster_path.clone();
                    prepared.metas[index].poster =
                        (!row.poster.is_empty()).then(|| row.poster.clone());
                    Arc::make_mut(&mut Arc::make_mut(&mut prepared.frame).poster_urls)[index] =
                        row.poster.clone();
                    Arc::make_mut(&mut Arc::make_mut(&mut prepared.frame).poster_overrides)
                        .insert(row.key.clone(), row.poster.clone());
                }
                if painted.poster_path == card.poster_path {
                    card.poster = painted.poster;
                    card.is_loaded = painted.is_loaded;
                }
            }
            if !card.is_loaded {
                poster_jobs.push((
                    index,
                    row.key.clone(),
                    row.source.clone(),
                    row.poster.clone(),
                ));
            }
            cards.push(card);
        }
        #[cfg(test)]
        drop(card_sample);
        if !request.stamp.current() {
            self.repaint_search();
            return;
        }
        let Some(model) = model.as_any().downcast_ref::<VecModel<MediaCard>>() else {
            self.repaint_search();
            return;
        };
        let mut cards: Vec<_> = cards.into_iter().map(Some).collect();
        #[cfg(test)]
        let model_sample = search_publication_bench::Phase::begin("model");
        for edit in &prepared.plan {
            match *edit {
                SearchModelEdit::Move(from, to) => {
                    let card = model.remove(from);
                    model.insert(to, card);
                    #[cfg(test)]
                    search_publication_bench::model_edit("move");
                }
                SearchModelEdit::Insert(at) => {
                    model.insert(at, cards[at].as_ref().unwrap().clone());
                    #[cfg(test)]
                    search_publication_bench::model_edit("insert");
                }
                SearchModelEdit::Set(at) => {
                    model.set_row_data(at, cards[at].take().unwrap());
                    #[cfg(test)]
                    search_publication_bench::model_edit("set");
                }
                SearchModelEdit::Remove(at) => {
                    model.remove(at);
                    #[cfg(test)]
                    search_publication_bench::model_edit("remove");
                }
            }
        }
        if let Some(at) = focused {
            app.set_discover_kb_idx(at as i32);
        }
        #[cfg(test)]
        drop(model_sample);
        let model_changed = !basis.keys.is_empty() || !prepared.rows.is_empty();
        let sequence = request.sequence;
        let generation = request.generation;
        let append = request.append;
        let (pending, awaiting, can_load_more, retired, old_policy, memory_changed) = {
            #[cfg(test)]
            let lock_sample = search_publication_bench::SharedLock::waiting();
            let mut state = self.shared.lock().unwrap();
            #[cfg(test)]
            let _lock_sample = lock_sample.acquired();
            {
                let Shared {
                    entries,
                    search_projection,
                    ..
                } = &mut *state;
                search_projection.capture_entries(entries);
            }
            let memory_changed = state.search_projection.memory_revision != request.memory_revision;
            let retired = std::mem::replace(&mut state.search_previews, prepared.metas);
            state.search_targets = prepared.targets;
            let completed = prepared
                .completed_outcomes
                .saturating_sub(state.search_projection.completed_outcomes)
                as usize;
            state.search_projection.completed_outcomes = prepared.completed_outcomes;
            state.search_pending_requests = state.search_pending_requests.saturating_sub(completed);
            let pending = state.search_pending_requests;
            if pending == 0 {
                state.search_loading_more = false;
            }
            let can_load_more =
                pending == 0 && state.search_targets.iter().any(|target| !target.exhausted);
            let view = &mut state.search_projection;
            view.published = view.published.max(sequence);
            if model_changed {
                view.model_revision = view.model_revision.wrapping_add(1);
            }
            view.frame = prepared.frame;
            view.base_entries = prepared.entries;
            if !memory_changed {
                view.entry_deltas = Arc::default();
            }
            let old_policy = std::mem::replace(&mut view.policy, prepared.policy);
            view.policy_requires_saved = prepared.policy_requires_saved;
            view.local_sort_overrides.clear();
            view.policy_stamp = Some(request.stamp.clone());
            view.last_sources = request.sources.clone();
            view.published_scope = Some(request.local.scope);
            (
                pending,
                state.search_awaiting,
                can_load_more,
                retired,
                old_policy,
                memory_changed,
            )
        };
        drop(retired);
        drop(old_policy);
        if memory_changed {
            // Background admission can alter plain entries while Slint applies
            // edits. Retain that delta and overlay it before this callback ends.
            self.repaint_search_memory();
            return;
        }
        #[cfg(test)]
        search_publication_bench::prepared_stats(
            request.ingress.load(Ordering::Acquire),
            &request.ingress_details.lock().unwrap(),
            &prepared.stats,
        );
        #[cfg(test)]
        let poster_sample = search_publication_bench::Phase::begin("posters");
        for (index, key, source, url) in poster_jobs {
            self.fetch_prepared_search_poster(generation, index, key, source, url);
        }
        #[cfg(test)]
        drop(poster_sample);
        if !request.stamp.current() || profile_policy::entry_blocked() {
            self.retract_search_projection();
            self.repaint_search();
            return;
        }
        let catalogs_visible = app.get_search_scope() <= 1;
        app.set_search_loading(pending > 0 && !append && catalogs_visible);
        app.set_search_loading_more(pending > 0 && append && catalogs_visible);
        app.set_search_can_load_more(can_load_more && catalogs_visible);
        let counts = prepared.scope_counts;
        set_search_scope_counts(
            &app,
            &prepared.request.query,
            counts,
            prepared.request.local.ready,
            !awaiting && (pending == 0 || counts[1] > 0),
        );
        if let Some(history) = prepared.history {
            self.apply_search_history(&history);
        }
        #[cfg(test)]
        search_publication_bench::publication_complete(generation, sequence);
    }

    pub(in crate::app) fn repaint_search_memory(&self) {
        let Some(app) = self.app() else { return };
        let scoped = profiles::ProfileStore::capture().is_scoped();
        let (frame, deltas, policy, policy_valid, requires_saved, scope, query) = {
            let mut state = self.shared.lock().unwrap();
            let stamp = state
                .unified_search
                .presentation_stamp(self.downloads.clone());
            let scope = state.unified_search.projection_local().scope;
            let query = state.search.clone();
            let state_sources: Vec<_> = state
                .installed
                .iter()
                .map(|source| SearchSourceReceipt {
                    url: source.url.clone(),
                    generation: source.generation,
                    enabled: source.enabled,
                    available: source.available,
                })
                .collect();
            let Shared {
                entries,
                search_projection: view,
                ..
            } = &mut *state;
            view.capture_entries(entries);
            let source_current = view.last_sources.is_empty() || view.last_sources == state_sources;
            let valid = !profile_policy::entry_blocked()
                && source_current
                && (!scoped
                    || view.policy.is_some()
                        && view.policy_stamp.as_ref().is_some_and(|prior| {
                            prior.instance() == stamp.instance()
                                && prior.visibility_key() == stamp.visibility_key()
                        }));
            (
                view.frame.clone(),
                view.entry_deltas.clone(),
                view.policy.clone(),
                valid,
                view.policy_requires_saved,
                scope,
                query,
            )
        };
        if !policy_valid {
            self.retract_search_projection();
            self.repaint_search();
            return;
        }
        // Clone only the plain key/URL plan basis outside Shared; full remote
        // metadata remains immutable. Each admitted fact changes sparse rows.
        let focused_key = (app.get_kb_active() && app.get_discover_kb_zone() == 3)
            .then(|| app.get_discover_kb_idx() as usize)
            .and_then(|at| frame.keys.get(at).cloned());
        let mut keys = (*frame.keys).clone();
        let mut urls = (*frame.poster_urls).clone();
        let mut changes = Vec::new();
        for ((kind, id), fact) in deltas.iter() {
            let allowed = !scoped
                || policy
                    .as_ref()
                    .is_some_and(|policy| policy.allows(kind, id));
            let title = fact.as_ref().filter(|_| allowed).and_then(|fact| {
                unified_search::memory_saved_document(
                    &query,
                    kind,
                    id,
                    &fact.name,
                    &fact.year,
                    &fact.poster,
                )
            });
            let key = (kind.clone(), id.clone(), String::new());
            let restore = frame
                .remote_rank
                .get(&key)
                .map(|&at| (frame.remote[at].clone(), frame.remote_rows[at].clone(), at));
            changes.push((kind.clone(), id.clone(), key, fact.clone(), title, restore));
        }
        let mut edits = Vec::new();
        let mut retired = Vec::new();
        {
            let mut state = self.shared.lock().unwrap();
            if state.search_previews.len() != keys.len() {
                drop(state);
                self.repaint_search();
                return;
            }
            for (kind, id, key, fact, title, restore) in changes {
                let global = unified_search::global_id(&id);
                let denied = requires_saved && fact.is_none();
                if denied {
                    for at in (0..state.search_previews.len()).rev() {
                        let meta = &state.search_previews[at];
                        let parent = meta
                            .extra
                            .get("novaSearchTitle")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or(&meta.id);
                        if meta.type_ == kind && parent == id {
                            retired.push(state.search_previews.remove(at));
                            keys.remove(at);
                            urls.remove(at);
                            edits.push(SearchMemoryEdit::Remove(at));
                        }
                    }
                    continue;
                }
                if scope <= 1 && global {
                    for at in 0..state.search_previews.len() {
                        let meta = &mut state.search_previews[at];
                        if meta.type_ == kind
                            && meta.id == id
                            && !meta.extra.contains_key("novaLocalSearchAction")
                        {
                            if fact.is_some() {
                                meta.extra.insert("novaSearchLabel".into(), "Saved".into());
                            } else {
                                meta.extra.remove("novaSearchLabel");
                            }
                            let (badge, context) = unified_search::card_text(meta);
                            let force = fact.as_ref().is_some_and(|fact| {
                                fact.poster_admitted && !fact.poster.is_empty()
                            });
                            let poster = if force {
                                fact.as_ref().unwrap().poster.clone()
                            } else {
                                urls[at].clone()
                            };
                            let row = PreparedSearchRow {
                                key: keys[at].clone(),
                                source: meta
                                    .extra
                                    .get("novaSourceUrl")
                                    .and_then(serde_json::Value::as_str)
                                    .unwrap_or_default()
                                    .into(),
                                title: meta.title(),
                                context,
                                badge,
                                poster,
                            };
                            urls[at] = row.poster.clone();
                            edits.push(SearchMemoryEdit::Set(at, row, force));
                        }
                    }
                }
                let at = keys.iter().position(|old| old == &key).filter(|at| {
                    state.search_previews[*at]
                        .extra
                        .get("novaLocalSearchAction")
                        .and_then(serde_json::Value::as_str)
                        == Some("Title")
                });
                if matches!(scope, 0 | 2) {
                    if let Some(meta) = title {
                        let force = fact
                            .as_ref()
                            .is_some_and(|fact| fact.poster_admitted && !fact.poster.is_empty());
                        let (badge, context) = unified_search::card_text(&meta);
                        let poster = if force {
                            fact.as_ref().unwrap().poster.clone()
                        } else {
                            at.or_else(|| {
                                global
                                    .then(|| keys.iter().position(|old| old == &key))
                                    .flatten()
                            })
                            .and_then(|index| urls.get(index).cloned())
                            .or_else(|| restore.as_ref().map(|(_, row, _)| row.poster.clone()))
                            .unwrap_or_else(|| meta.poster.clone().unwrap_or_default())
                        };
                        let row = PreparedSearchRow {
                            key: key.clone(),
                            source: String::new(),
                            title: meta.title(),
                            context,
                            badge,
                            poster,
                        };
                        let mut old_at = at.or_else(|| {
                            global
                                .then(|| keys.iter().position(|old| old == &key))
                                .flatten()
                        });
                        let sort = row.title.to_lowercase();
                        let to = keys
                            .iter()
                            .enumerate()
                            .filter(|(index, _)| Some(*index) != old_at)
                            .position(|(index, old)| {
                                if !state.search_previews[index]
                                    .extra
                                    .contains_key("novaLocalSearchAction")
                                {
                                    return true;
                                }
                                let old_sort = state
                                    .search_projection
                                    .local_sort_overrides
                                    .get(old)
                                    .or_else(|| frame.local_sort.get(old));
                                old_sort.is_some_and(|name| {
                                    (name.as_str(), old.1.as_str(), old.0.as_str())
                                        > (sort.as_str(), key.1.as_str(), key.0.as_str())
                                })
                            })
                            .unwrap_or(keys.len() - usize::from(old_at.is_some()));
                        let local_count = state
                            .search_previews
                            .iter()
                            .filter(|meta| meta.extra.contains_key("novaLocalSearchAction"))
                            .count();
                        let was_local = old_at.is_some_and(|at| {
                            state.search_previews[at]
                                .extra
                                .contains_key("novaLocalSearchAction")
                        });
                        if !was_local && local_count >= 150 {
                            if to >= 150 {
                                continue;
                            }
                            let evicted = state
                                .search_previews
                                .iter()
                                .rposition(|meta| meta.extra.contains_key("novaLocalSearchAction"))
                                .unwrap();
                            let evicted_key = keys.remove(evicted);
                            urls.remove(evicted);
                            retired.push(state.search_previews.remove(evicted));
                            edits.push(SearchMemoryEdit::Remove(evicted));
                            if let Some(index) = old_at.as_mut()
                                && *index > evicted
                            {
                                *index -= 1;
                            }
                            // An evicted portable saved title may still exist
                            // as a catalog hit beyond the bounded local prefix.
                            if scope == 0
                                && unified_search::global_id(&evicted_key.1)
                                && let Some(&rank) = frame.remote_rank.get(&evicted_key)
                            {
                                let meta = frame.remote[rank].clone();
                                let row = frame.remote_rows[rank].clone();
                                let restore_at = keys
                                    .iter()
                                    .enumerate()
                                    .position(|(index, key)| {
                                        !state.search_previews[index]
                                            .extra
                                            .contains_key("novaLocalSearchAction")
                                            && frame
                                                .remote_rank
                                                .get(key)
                                                .is_some_and(|other| *other > rank)
                                    })
                                    .unwrap_or(keys.len());
                                state.search_previews.insert(restore_at, meta);
                                keys.insert(restore_at, evicted_key);
                                urls.insert(restore_at, row.poster.clone());
                                edits.push(SearchMemoryEdit::Insert(restore_at, row));
                                if let Some(index) = old_at.as_mut()
                                    && *index >= restore_at
                                {
                                    *index += 1;
                                }
                            }
                        }
                        if let Some(old_at) = old_at {
                            retired
                                .push(std::mem::replace(&mut state.search_previews[old_at], meta));
                            urls[old_at] = row.poster.clone();
                            edits.push(SearchMemoryEdit::Set(old_at, row.clone(), force));
                            if old_at != to {
                                let meta = state.search_previews.remove(old_at);
                                state.search_previews.insert(to, meta);
                                let k = keys.remove(old_at);
                                keys.insert(to, k);
                                let url = urls.remove(old_at);
                                urls.insert(to, url);
                                edits.push(SearchMemoryEdit::Move(old_at, to));
                            }
                        } else {
                            state.search_previews.insert(to, meta);
                            keys.insert(to, key.clone());
                            urls.insert(to, row.poster.clone());
                            edits.push(SearchMemoryEdit::Insert(to, row));
                        }
                        state
                            .search_projection
                            .local_sort_overrides
                            .insert(key, sort);
                    } else if let Some(at) = at {
                        if scope == 0 && global {
                            if let Some((meta, row, rank)) = restore {
                                retired
                                    .push(std::mem::replace(&mut state.search_previews[at], meta));
                                urls[at] = row.poster.clone();
                                edits.push(SearchMemoryEdit::Set(at, row, false));
                                let to = keys
                                    .iter()
                                    .enumerate()
                                    .filter(|(index, _)| *index != at)
                                    .position(|(index, key)| {
                                        !state.search_previews[index]
                                            .extra
                                            .contains_key("novaLocalSearchAction")
                                            && frame
                                                .remote_rank
                                                .get(key)
                                                .is_some_and(|other| *other > rank)
                                    })
                                    .unwrap_or(keys.len() - 1);
                                if at != to {
                                    let meta = state.search_previews.remove(at);
                                    state.search_previews.insert(to, meta);
                                    let key = keys.remove(at);
                                    keys.insert(to, key);
                                    let url = urls.remove(at);
                                    urls.insert(to, url);
                                    edits.push(SearchMemoryEdit::Move(at, to));
                                }
                            } else {
                                retired.push(state.search_previews.remove(at));
                                keys.remove(at);
                                urls.remove(at);
                                edits.push(SearchMemoryEdit::Remove(at));
                            }
                        } else {
                            retired.push(state.search_previews.remove(at));
                            keys.remove(at);
                            urls.remove(at);
                            edits.push(SearchMemoryEdit::Remove(at));
                        }
                    }
                }
            }
            let view = &mut state.search_projection;
            view.model_revision = view.model_revision.wrapping_add(1);
            // The sparse overlay has already adopted this scope. Its ensuing
            // worker request must not retract those accepted rows as old scope.
            view.published_scope = Some(scope);
            view.frame = Arc::new(SearchPlainFrame {
                keys: Arc::new(keys),
                poster_urls: Arc::new(urls),
                poster_overrides: frame.poster_overrides.clone(),
                poster_stamp: frame.poster_stamp,
                remote: frame.remote.clone(),
                remote_rows: frame.remote_rows.clone(),
                remote_rank: frame.remote_rank.clone(),
                local_sort: frame.local_sort.clone(),
            });
        }
        let model = app.get_search_results();
        if let Some(model) = model.as_any().downcast_ref::<VecModel<MediaCard>>() {
            for edit in edits {
                match edit {
                    SearchMemoryEdit::Remove(at) => {
                        model.remove(at);
                    }
                    SearchMemoryEdit::Move(from, to) => {
                        let card = model.remove(from);
                        model.insert(to, card);
                    }
                    SearchMemoryEdit::Insert(at, row) => model.insert(at, search_plain_card(&row)),
                    SearchMemoryEdit::Set(at, mut row, force) => {
                        let mut card = search_plain_card(&row);
                        if let Some(current) = model.row_data(at) {
                            if !force
                                && current.poster_path.as_str()
                                    != frame
                                        .poster_urls
                                        .get(at)
                                        .map(String::as_str)
                                        .unwrap_or_default()
                            {
                                row.poster = current.poster_path.to_string();
                                card.poster_path = current.poster_path.clone();
                            }
                            if current.poster_path == card.poster_path {
                                card.poster = current.poster;
                                card.is_loaded = current.is_loaded;
                            }
                        }
                        model.set_row_data(at, card);
                    }
                }
            }
        }
        if let Some(key) = focused_key {
            let keys = self
                .shared
                .lock()
                .unwrap()
                .search_projection
                .frame
                .keys
                .clone();
            if let Some(at) = keys.iter().position(|current| current == &key) {
                app.set_discover_kb_idx(at as i32);
            }
        }
        drop(retired);
        self.repaint_search();
    }

    fn retract_search_projection(&self) {
        let old = {
            let mut state = self.shared.lock().unwrap();
            state.search_projection.model_revision =
                state.search_projection.model_revision.wrapping_add(1);
            let frame = state.search_projection.frame.clone();
            state.search_projection.frame = Arc::new(SearchPlainFrame {
                keys: Arc::default(),
                poster_urls: Arc::default(),
                poster_overrides: frame.poster_overrides.clone(),
                poster_stamp: frame.poster_stamp,
                remote: frame.remote.clone(),
                remote_rows: frame.remote_rows.clone(),
                remote_rank: frame.remote_rank.clone(),
                local_sort: frame.local_sort.clone(),
            });
            std::mem::take(&mut state.search_previews)
        };
        if let Some(app) = self.app() {
            let model = app.get_search_results();
            if let Some(model) = model.as_any().downcast_ref::<VecModel<MediaCard>>() {
                while model.row_count() > 0 {
                    model.remove(model.row_count() - 1);
                }
            }
        }
        drop(old);
    }

    #[cfg(test)]
    fn apply_search_results_legacy(
        &self,
        generation: u64,
        pages: Vec<(usize, Option<Vec<MetaPreview>>)>,
        append: bool,
    ) {
        #[cfg(test)]
        let _publication_sample = search_publication_bench::Callback::begin();
        let Some(app) = self.app() else { return };
        let context = profiles::capture();
        let version = progress_projection::revision();
        #[cfg(test)]
        let policy_sample = search_publication_bench::Phase::begin("policy");
        let policy =
            profile_policy::TitlePolicySnapshot::capture_browse(&profiles::ProfileStore::capture());
        #[cfg(test)]
        drop(policy_sample);
        let delivered = !pages.is_empty();
        let (old_previews, ranked_metas, new_count, can_load_more, pending) = {
            #[cfg(test)]
            let lock_sample = search_publication_bench::SharedLock::waiting();
            let mut state = self.shared.lock().unwrap();
            #[cfg(test)]
            let _lock_sample = lock_sample.acquired();
            if generation != state.search_generation {
                return;
            }
            let old_previews = state.search_previews.clone();

            let deliveries = pages.len();
            for (index, metas) in pages {
                record_search_page_outcome(&mut state.search_targets, index, metas);
            }

            let query = state.search.clone();
            let mut merged = ranked_search_results(&query, &state.search_targets);
            merged.retain(|m| {
                policy
                    .as_ref()
                    .is_ok_and(|policy| policy.allows(&m.type_, &m.id))
            });
            if !profiles::is_current(&context) || progress_projection::revision() != version {
                return;
            }
            let merged = unified_search::merge(&state, merged);
            let old_keys: HashSet<_> = old_previews
                .iter()
                .map(unified_search::result_key)
                .collect();
            let new_count = merged
                .iter()
                .filter(|meta| !old_keys.contains(&unified_search::result_key(meta)))
                .count();
            state.search_previews = merged;
            let ranked_metas = state.search_previews.clone();
            state.search_pending_requests =
                state.search_pending_requests.saturating_sub(deliveries);
            let pending = state.search_pending_requests;
            if pending == 0 {
                state.search_loading_more = false;
            }
            let can_load_more =
                pending == 0 && state.search_targets.iter().any(|target| !target.exhausted);
            (
                old_previews,
                ranked_metas,
                new_count,
                can_load_more,
                pending,
            )
        };

        // Rebuild in relevance order while carrying already-decoded posters
        // across position changes. Poster completions are resolved by metadata
        // identity below, so an in-flight image remains attached to its item.
        #[cfg(test)]
        let card_sample = search_publication_bench::Phase::begin("cards");
        let old_model = app.get_search_results();
        let mut old_cards = HashMap::new();
        for (index, meta) in old_previews.iter().enumerate() {
            if let Some(card) = old_model.row_data(index) {
                old_cards.insert(unified_search::result_key(meta), card);
            }
        }

        let mut cards = Vec::with_capacity(ranked_metas.len());
        let mut poster_jobs = Vec::new();
        for meta in &ranked_metas {
            let key = unified_search::result_key(meta);
            let mut known = meta.clone();
            let header = read_meta_header_for(&meta.type_, &meta.id);
            #[cfg(test)]
            search_publication_bench::header_read(header.is_some());
            {
                #[cfg(test)]
                let lock_sample = search_publication_bench::SharedLock::waiting();
                let state = self.shared.lock().unwrap();
                #[cfg(test)]
                let _lock_sample = lock_sample.acquired();
                reuse_discover_poster(
                    &mut known,
                    header.as_ref().map(|header| header.poster_url.as_str()),
                    &state.entries,
                );
            }
            let mut card = search_media_card(&known);
            if let Some(old) = old_cards.remove(&key)
                && old.poster_path == card.poster_path
            {
                card.poster = old.poster;
                card.is_loaded = old.is_loaded;
            }
            if !card.is_loaded {
                poster_jobs.push((
                    meta.type_.clone(),
                    meta.id.clone(),
                    card.poster_path.to_string(),
                ));
            }
            cards.push(card);
        }
        let focused_index = (app.get_kb_active() && app.get_discover_kb_zone() == 3)
            .then(|| app.get_discover_kb_idx() as usize)
            .and_then(|index| unified_search::restored_focus(&old_previews, &ranked_metas, index));
        #[cfg(test)]
        drop(card_sample);
        #[cfg(test)]
        let model_sample = search_publication_bench::Phase::begin("model");
        update_search_result_model(&app, &old_previews, &ranked_metas, cards);
        if let Some(index) = focused_index {
            app.set_discover_kb_idx(index as i32);
        }
        #[cfg(test)]
        drop(model_sample);
        #[cfg(test)]
        let poster_sample = search_publication_bench::Phase::begin("posters");
        for (type_, id, poster) in poster_jobs {
            self.fetch_search_card_poster(type_, id, poster, generation);
        }
        #[cfg(test)]
        drop(poster_sample);
        let catalogs_visible = app.get_search_scope() <= 1;
        app.set_search_loading(pending > 0 && !append && catalogs_visible);
        app.set_search_loading_more(pending > 0 && append && catalogs_visible);
        app.set_search_can_load_more(can_load_more && catalogs_visible);
        if !append && pending == 0 && delivered {
            let query = {
                #[cfg(test)]
                let lock_sample = search_publication_bench::SharedLock::waiting();
                let state = self.shared.lock().unwrap();
                #[cfg(test)]
                let _lock_sample = lock_sample.acquired();
                state.search.clone()
            };
            self.remember_search(&query);
        }
        crate::web_log(&format!(
            "nova: search source applied ({} new items, pending={pending}, append={append}, can_load_more={can_load_more})",
            new_count,
        ));
    }

    pub(in crate::app) fn load_more_search(&self) {
        let (generation, query, targets) = {
            let mut state = self.shared.lock().unwrap();
            if state.search_loading_more || state.search_pending_requests > 0 {
                return;
            }
            let targets: Vec<usize> = state
                .search_targets
                .iter()
                .enumerate()
                .filter_map(|(index, target)| (!target.exhausted).then_some(index))
                .collect();
            if targets.is_empty() {
                return;
            }
            state.search_loading_more = true;
            (state.search_generation, state.search.clone(), targets)
        };
        if let Some(app) = self.app() {
            app.set_search_loading_more(true);
        }
        self.fetch_search_pages(generation, query, targets, true);
    }

    pub(in crate::app) fn close_search_results(&self) {
        {
            let mut state = self.shared.lock().unwrap();
            state.unified_search.clear_scope();
            state.search_generation = state.search_generation.wrapping_add(1);
            state.search.clear();
            state.search_filters = SearchFilters::default();
            state.search_targets.clear();
            state.search_poster_inflight.clear();
            state.search_pending_requests = 0;
            state.search_awaiting = false;
            state.search_loading_more = false;
        }
        if let Some(app) = self.app() {
            app.set_search_scope(unified_search::DEFAULT_SCOPE);
            app.set_search_text(SharedString::default());
            app.set_search_loading(false);
            app.set_search_loading_more(false);
            app.set_search_can_load_more(false);
            app.set_discover_search_open(false);
            app.set_discover_search_focused(false);
            app.set_discover_search_filters_open(false);
        }
        self.refresh_local_search("");
        self.apply_search_filters_to_ui();
    }
}

pub(super) fn search_results_open_after_edit(query: &str, was_open: bool) -> bool {
    was_open || query.trim().chars().count() >= 2
}

#[cfg(test)]
fn update_search_result_model(
    app: &AppWindow,
    old_previews: &[MetaPreview],
    new_previews: &[MetaPreview],
    cards: Vec<MediaCard>,
) {
    let model = app.get_search_results();
    let Some(model) = model.as_any().downcast_ref::<VecModel<MediaCard>>() else {
        #[cfg(test)]
        search_publication_bench::model_edit("replace");
        app.set_search_results(Rc::new(VecModel::from(cards)).into());
        return;
    };
    if model.row_count() != old_previews.len() {
        #[cfg(test)]
        search_publication_bench::model_edit("replace");
        app.set_search_results(Rc::new(VecModel::from(cards)).into());
        return;
    }

    let mut current_keys: Vec<_> = old_previews
        .iter()
        .map(unified_search::result_key)
        .collect();
    for (index, (meta, card)) in new_previews.iter().zip(cards).enumerate() {
        let key = unified_search::result_key(meta);
        if current_keys.get(index) != Some(&key) {
            if let Some(previous_index) = current_keys
                .iter()
                .enumerate()
                .skip(index + 1)
                .find_map(|(at, old_key)| (old_key == &key).then_some(at))
            {
                let previous_card = model.remove(previous_index);
                #[cfg(test)]
                search_publication_bench::model_edit("move");
                model.insert(index, previous_card);
                current_keys.remove(previous_index);
                current_keys.insert(index, key);
            } else {
                #[cfg(test)]
                search_publication_bench::model_edit("insert");
                model.insert(index, card.clone());
                current_keys.insert(index, key);
            }
        }
        model.set_row_data(index, card);
        #[cfg(test)]
        search_publication_bench::model_edit("set");
    }
    while current_keys.len() > new_previews.len() {
        #[cfg(test)]
        search_publication_bench::model_edit("remove");
        model.remove(current_keys.len() - 1);
        current_keys.pop();
    }
}

pub(super) fn record_search_page_outcome(
    targets: &mut [SearchTarget],
    index: usize,
    page: Option<Vec<MetaPreview>>,
) {
    if let Some(metas) = page {
        record_search_source_page(targets, index, metas);
    }
}

pub(super) fn record_search_source_page(
    targets: &mut [SearchTarget],
    index: usize,
    mut metas: Vec<MetaPreview>,
) {
    let Some(target) = targets.get_mut(index) else {
        return;
    };
    for meta in &mut metas {
        unified_search::tag_catalog(meta, &target.addon_url);
    }
    let raw_len = metas.len();
    if raw_len == 0 || !target.supports_skip {
        target.exhausted = true;
    } else {
        // The provider cursor counts its raw rows, including duplicates.
        target.next_skip = target.next_skip.saturating_add(raw_len);
    }
    if raw_len == 0 {
        return;
    }
    let mut identities: Vec<_> = metas.iter().map(unified_search::result_key).collect();
    identities.sort();
    identities.dedup();
    let fingerprint = nova_providers::catalog_grouping::projection_fingerprint(&identities);
    if !target.page_fingerprints.insert(fingerprint) {
        target.exhausted = true;
        return;
    }
    let mut seen: HashSet<_> = target
        .results
        .iter()
        .map(unified_search::result_key)
        .collect();
    let previous_len = target.results.len();
    // Keep the first metadata from each source, matching display deduplication.
    Arc::make_mut(&mut target.results).extend(
        metas
            .into_iter()
            .filter(|meta| seen.insert(unified_search::result_key(meta))),
    );
    // A source may cycle through new subsets of earlier pages without repeating
    // any one page verbatim. No new identities means it cannot advance the view.
    if target.results.len() == previous_len {
        target.exhausted = true;
    }
}

pub(super) fn search_media_card(meta: &MetaPreview) -> MediaCard {
    let (label, context) = unified_search::card_text(meta);
    MediaCard {
        id: SharedString::from(&meta.id),
        title: SharedString::from(meta.title()),
        year: context.into(),
        poster_path: SharedString::from(meta.poster.clone().unwrap_or_default()),
        poster: Image::default(),
        is_loaded: false,
        badge: label.into(),
        watched: false,
        ..Default::default()
    }
}
