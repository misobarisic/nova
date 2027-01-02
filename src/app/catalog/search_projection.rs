//! Preparing search results on a worker.
use super::*;

pub(super) enum SearchMemoryEdit {
    Remove(usize),
    Move(usize, usize),
    Insert(usize, PreparedSearchRow),
    Set(usize, PreparedSearchRow, bool),
}

pub(super) fn search_plain_card(row: &PreparedSearchRow) -> MediaCard {
    MediaCard {
        id: row.key.1.clone().into(),
        title: row.title.clone().into(),
        year: row.context.clone().into(),
        badge: row.badge.clone().into(),
        poster_path: row.poster.clone().into(),
        ..Default::default()
    }
}

pub(super) type SearchResultKey = (String, String, String);

pub(super) type SearchEntryKey = (String, String);

#[derive(Clone, PartialEq, Eq)]
pub(super) struct SearchEntryFact {
    pub(super) name: String,
    pub(super) year: String,
    pub(super) poster: String,
    pub(super) poster_admitted: bool,
}

#[derive(Clone, Default)]
pub(super) struct SearchPlainFrame {
    pub(super) keys: Arc<Vec<SearchResultKey>>,
    pub(super) poster_urls: Arc<Vec<String>>,
    pub(super) poster_overrides: Arc<HashMap<SearchResultKey, String>>,
    pub(super) poster_stamp: Option<(u64, u64)>,
    pub(super) remote: Arc<Vec<MetaPreview>>,
    pub(super) remote_rows: Arc<Vec<PreparedSearchRow>>,
    pub(super) remote_rank: Arc<HashMap<SearchResultKey, usize>>,
    pub(super) local_sort: Arc<HashMap<SearchResultKey, String>>,
}

#[derive(Clone)]
pub(super) struct PreparedSearchRow {
    pub(super) key: SearchResultKey,
    pub(super) source: String,
    pub(super) title: String,
    pub(super) context: String,
    pub(super) badge: String,
    pub(super) poster: String,
}

#[derive(Default)]
pub(in crate::app) struct SearchProjectionView {
    pub(super) generation: u64,
    pub(super) requested: u64,
    pub(super) published: u64,
    pub(super) completed_outcomes: u64,
    pub(super) model_revision: u64,
    pub(super) memory_revision: u64,
    seen_entries: HashMap<String, HashMap<String, SearchEntryFact>>,
    seen_count: usize,
    seeded_entries: bool,
    pub(super) base_entries: Arc<HashMap<SearchEntryKey, SearchEntryFact>>,
    pub(super) entry_deltas: Arc<HashMap<SearchEntryKey, Option<SearchEntryFact>>>,
    pub(super) frame: Arc<SearchPlainFrame>,
    pub(super) policy: Option<Arc<profile_policy::TitlePolicySnapshot>>,
    pub(super) policy_stamp: Option<unified_search::PresentationStamp>,
    pub(super) policy_requires_saved: bool,
    pub(super) local_sort_overrides: HashMap<SearchResultKey, String>,
    pub(super) last_sources: Vec<SearchSourceReceipt>,
    pub(super) published_scope: Option<i32>,
}

impl SearchProjectionView {
    pub(super) fn capture_entries(&mut self, entries: &[LibraryEntry]) {
        let matches = |entry: &LibraryEntry| {
            self.seen_entries
                .get(entry.type_.as_str())
                .and_then(|titles| titles.get(entry.id.as_str()))
                .is_some_and(|old| {
                    old.name == entry.name
                        && old.year == entry.year
                        && old.poster == entry.poster_url
                })
        };
        if entries.len() == self.seen_count && entries.iter().all(matches) {
            self.seeded_entries = true;
            return;
        }
        let live: HashSet<_> = entries
            .iter()
            .map(|entry| (entry.type_.as_str(), entry.id.as_str()))
            .collect();
        let removed: Vec<_> = self
            .seen_entries
            .iter()
            .flat_map(|(kind, titles)| titles.keys().map(move |id| (kind, id)))
            .filter(|(kind, id)| !live.contains(&(kind.as_str(), id.as_str())))
            .map(|(kind, id)| (kind.clone(), id.clone()))
            .collect();
        let changes = Arc::make_mut(&mut self.entry_deltas);
        for (kind, id) in removed {
            self.seen_entries.get_mut(&kind).unwrap().remove(&id);
            changes.insert((kind, id), None);
        }
        for entry in entries {
            let titles = self.seen_entries.entry(entry.type_.clone()).or_default();
            if titles.get(entry.id.as_str()).is_some_and(|old| {
                old.name == entry.name && old.year == entry.year && old.poster == entry.poster_url
            }) {
                continue;
            }
            let poster_admitted = self.seeded_entries
                && titles
                    .get(entry.id.as_str())
                    .is_none_or(|old| old.poster != entry.poster_url)
                || changes
                    .get(&(entry.type_.clone(), entry.id.clone()))
                    .and_then(Option::as_ref)
                    .is_some_and(|fact| fact.poster_admitted && fact.poster == entry.poster_url);
            let fact = SearchEntryFact {
                name: entry.name.clone(),
                year: entry.year.clone(),
                poster: entry.poster_url.clone(),
                poster_admitted,
            };
            titles.insert(entry.id.clone(), fact.clone());
            changes.insert((entry.type_.clone(), entry.id.clone()), Some(fact));
        }
        self.seen_count = entries.len();
        self.seeded_entries = true;
        self.memory_revision = self.memory_revision.wrapping_add(1);
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct SearchSourceReceipt {
    pub(super) url: String,
    pub(super) generation: u64,
    pub(super) enabled: bool,
    pub(super) available: bool,
}

#[derive(Clone)]
pub(in crate::app) struct SearchProjectionRequest {
    pub(in crate::app) context: profiles::Context,
    pub(in crate::app) bridge: Bridge,
    pub(super) generation: u64,
    pub(super) query: String,
    pub(super) local: unified_search::ProjectionLocal,
    pub(super) stamp: unified_search::PresentationStamp,
    pub(super) targets: Vec<SearchTarget>,
    pub(super) sources: Vec<SearchSourceReceipt>,
    pub(super) pages: Vec<(usize, Option<Vec<MetaPreview>>)>,
    pub(super) discarded_outcomes: usize,
    pub(super) sequence: u64,
    pub(super) memory_revision: u64,
    pub(super) model_revision: u64,
    pub(super) base_entries: Arc<HashMap<SearchEntryKey, SearchEntryFact>>,
    pub(super) entry_deltas: Arc<HashMap<SearchEntryKey, Option<SearchEntryFact>>>,
    pub(super) frame: Arc<SearchPlainFrame>,
    pub(super) append: bool,
    #[cfg(test)]
    pub(super) ingress: Arc<AtomicU64>,
    #[cfg(test)]
    pub(super) ingress_details: Arc<Mutex<SearchIngressDetails>>,
    pub(super) pending_outcomes: usize,
    pub(super) applied_outcomes: u64,
    pub(super) history_entry: SearchHistoryEntry,
}

impl SearchProjectionRequest {
    pub(in crate::app) fn query(&self) -> &str {
        &self.query
    }
    pub(in crate::app) fn same_activation(
        &self,
        context: &profiles::Context,
        instance: u64,
    ) -> bool {
        self.context == *context && self.stamp.instance() == instance
    }
}

pub(super) struct SearchProjectionOwner {
    pub(super) context: profiles::Context,
    pub(super) generation: u64,
    pub(super) query: String,
    pub(super) scope: i32,
    pub(super) stamp: unified_search::PresentationStamp,
    pub(super) memory_revision: u64,
    pub(super) sources: Vec<SearchSourceReceipt>,
}

impl SearchProjectionOwner {
    pub(super) fn from(request: &SearchProjectionRequest) -> Self {
        let mut context = request.context.clone();
        context.session = None;
        Self {
            context,
            generation: request.generation,
            query: request.query.clone(),
            scope: request.local.scope,
            stamp: request.stamp.clone(),
            memory_revision: request.memory_revision,
            sources: request.sources.clone(),
        }
    }
    pub(super) fn matches(&self, request: &SearchProjectionRequest) -> bool {
        self.context == request.context
            && self.generation == request.generation
            && self.query == request.query
            && self.scope == request.local.scope
            && self.stamp == request.stamp
            && self.memory_revision == request.memory_revision
            && self.sources == request.sources
    }
}

#[derive(Default)]
pub(in crate::app) struct SearchProjectionQueue {
    pub(in crate::app) latest: Option<SearchProjectionRequest>,
    pub(super) owner: Option<SearchProjectionOwner>,
    pub(super) processor: SearchProjectionProcessor,
}

impl SearchProjectionQueue {
    pub(in crate::app) fn submit(
        &mut self,
        mut request: SearchProjectionRequest,
    ) -> Option<SearchProjectionRequest> {
        let mut retired = None;
        if let Some(mut prior) = self.latest.take() {
            if prior.context == request.context
                && prior.generation == request.generation
                && prior.query == request.query
                && prior.stamp.instance() == request.stamp.instance()
            {
                request.discarded_outcomes += prior.discarded_outcomes;
                if prior.sources == request.sources {
                    prior.pages.append(&mut request.pages);
                    request.pages = std::mem::take(&mut prior.pages);
                } else {
                    // A page admitted before an authority change settles its
                    // old request, but cannot supply rows to the new authority.
                    request.discarded_outcomes += prior.pages.len();
                }
                retired = Some(prior);
            } else {
                retired = Some(prior);
            }
        }
        self.owner = Some(SearchProjectionOwner::from(&request));
        self.latest = Some(request);
        retired
    }
    pub(in crate::app) fn query_current(&self, request: &SearchProjectionRequest) -> bool {
        self.owner.as_ref().is_some_and(|owner| {
            owner.context == request.context
                && owner.generation == request.generation
                && owner.query == request.query
                && owner.stamp.instance() == request.stamp.instance()
        })
    }
    pub(in crate::app) fn current(&self, request: &SearchProjectionRequest) -> bool {
        self.owner
            .as_ref()
            .is_some_and(|owner| owner.matches(request))
            && request.stamp.current()
    }
    pub(in crate::app) fn take(
        &mut self,
    ) -> Option<(SearchProjectionRequest, SearchProjectionProcessor)> {
        self.latest
            .take()
            .map(|request| (request, std::mem::take(&mut self.processor)))
    }
    pub(in crate::app) fn put_processor(&mut self, processor: SearchProjectionProcessor) {
        self.processor = processor;
    }
}

pub(super) type SearchProjectionIdentity = (String, u64, u64, u64, String);

#[derive(Default)]
pub(in crate::app) struct SearchProjectionProcessor {
    pub(super) owner: Option<SearchProjectionIdentity>,
    pub(super) targets: Vec<SearchTarget>,
    source_receipts: Vec<SearchSourceReceipt>,
    pub(super) header_stamp: Option<(u64, u64)>,
    pub(super) headers: HashMap<SearchEntryKey, Option<String>>,
    pub(super) header_order: VecDeque<SearchEntryKey>,
    pub(super) header_bytes: usize,
    pub(super) scores: HashMap<SearchResultKey, u32>,
    score_stamp: Option<(u64, u64)>,
    pub(super) normalized_query: String,
    pub(super) completed_outcomes: u64,
}

#[cfg(test)]
#[derive(Default, Clone)]
pub(super) struct SearchIngressDetails {
    pub(super) allocator: search_publication_bench::AllocationSample,
    pub(super) wait_ns: u64,
    pub(super) hold_ns: u64,
}

#[cfg(test)]
#[derive(Default, Clone)]
pub(super) struct SearchPreparationStats {
    pub(super) elapsed_ns: u64,
    pub(super) header_reads: u64,
    pub(super) header_decodes: u64,
    pub(super) score_calls: u64,
    #[cfg(test)]
    pub(super) allocator: search_publication_bench::AllocationSample,
}

pub(super) struct PreparedSearchProjection {
    pub(super) request: SearchProjectionRequest,
    pub(super) targets: Vec<SearchTarget>,
    pub(super) metas: Vec<MetaPreview>,
    pub(super) rows: Vec<PreparedSearchRow>,
    pub(super) frame: Arc<SearchPlainFrame>,
    pub(super) entries: Arc<HashMap<SearchEntryKey, SearchEntryFact>>,
    pub(super) policy: Option<Arc<profile_policy::TitlePolicySnapshot>>,
    pub(super) policy_requires_saved: bool,
    pub(super) plan: Vec<SearchModelEdit>,
    #[cfg(test)]
    pub(super) stats: SearchPreparationStats,
    pub(super) completed_outcomes: u64,
    pub(super) history: Option<Vec<SearchHistoryEntry>>,
    pub(super) scope_counts: [i32; 6],
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum SearchModelEdit {
    Move(usize, usize),
    Insert(usize),
    Set(usize),
    Remove(usize),
}

pub(super) fn search_edit_plan(
    old: &[SearchResultKey],
    new: &[SearchResultKey],
) -> Vec<SearchModelEdit> {
    let mut plan = Vec::new();
    if new.starts_with(old) {
        for index in 0..new.len() {
            if index >= old.len() {
                plan.push(SearchModelEdit::Insert(index));
            }
            plan.push(SearchModelEdit::Set(index));
        }
        return plan;
    }
    let positions: HashMap<_, _> = old.iter().enumerate().map(|(at, key)| (key, at)).collect();
    let mut live = vec![0usize; old.len() + 1];
    for (i, value) in live.iter_mut().enumerate().skip(1) {
        *value = i.isolate_lowest_one();
    }
    let mut remaining = old.len();
    for (index, key) in new.iter().enumerate() {
        if let Some(&original) = positions.get(key) {
            let mut at = original + 1;
            let mut rank = 0;
            while at > 0 {
                rank += live[at];
                at -= at.isolate_lowest_one();
            }
            let previous = index + rank - 1;
            if previous != index {
                plan.push(SearchModelEdit::Move(previous, index));
            }
            let mut at = original + 1;
            while at < live.len() {
                live[at] -= 1;
                at += at.isolate_lowest_one();
            }
            remaining -= 1;
        } else {
            plan.push(SearchModelEdit::Insert(index));
        }
        plan.push(SearchModelEdit::Set(index));
    }
    for left in (0..remaining).rev() {
        plan.push(SearchModelEdit::Remove(new.len() + left));
    }
    plan
}

#[cfg(test)]
pub(super) static SEARCH_PROJECTION_TEST_GATE: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> =
    Mutex::new(None);

impl SearchProjectionProcessor {
    fn reset_headers(&mut self) {
        self.headers.clear();
        self.header_order.clear();
        self.header_bytes = 0;
        self.header_stamp = None;
    }
    pub(super) fn select_owner(&mut self, owner: SearchProjectionIdentity) -> bool {
        if self.owner.as_ref() == Some(&owner) {
            return false;
        }
        self.reset_headers();
        self.owner = Some(owner);
        true
    }
    pub(super) fn replace_sources(
        &mut self,
        sources: &[SearchSourceReceipt],
    ) -> Option<Vec<SearchSourceReceipt>> {
        if self.source_receipts == sources {
            return None;
        }
        self.reset_headers();
        Some(std::mem::replace(
            &mut self.source_receipts,
            sources.to_vec(),
        ))
    }
    pub(super) fn prepare(
        &mut self,
        request: SearchProjectionRequest,
        current: impl Fn() -> bool,
        query_current: impl Fn() -> bool,
    ) -> Option<PreparedSearchProjection> {
        if !query_current() {
            return None;
        }
        let owner = (
            request.context.id.clone(),
            request.context.epoch,
            request.stamp.instance(),
            request.generation,
            request.query.clone(),
        );
        if self.select_owner(owner) {
            self.targets = request.targets.clone();
            self.source_receipts = request.sources.clone();
            self.scores.clear();
            self.completed_outcomes = 0;
            self.normalized_query = normalize_search_text(&request.query);
        }
        if let Some(old_sources) = self.replace_sources(&request.sources) {
            let old = std::mem::take(&mut self.targets);
            self.targets = request
                .targets
                .iter()
                .map(|target| {
                    let mut next = target.clone();
                    let before = old_sources
                        .iter()
                        .find(|source| source.url == target.addon_url);
                    let after = request
                        .sources
                        .iter()
                        .find(|source| source.url == target.addon_url);
                    let unchanged = before == after
                        && after.is_some_and(|source| source.enabled && source.available);
                    if unchanged {
                        if let Some(prior) = old.iter().find(|prior| {
                            prior.addon_url == target.addon_url
                                && prior.type_ == target.type_
                                && prior.catalog_id == target.catalog_id
                                && prior.genre == target.genre
                        }) {
                            next = prior.clone();
                        }
                    } else {
                        next.results = Arc::default();
                        next.page_fingerprints.clear();
                        next.next_skip = 0;
                    }
                    next
                })
                .collect();
            self.scores.clear();
        }
        self.completed_outcomes = self
            .completed_outcomes
            .saturating_add(request.discarded_outcomes as u64);
        for (index, mut page) in request.pages.iter().cloned() {
            if let Some(target) = self.targets.get(index)
                && request
                    .sources
                    .iter()
                    .find(|source| source.url == target.addon_url)
                    .is_some_and(|source| !source.enabled || !source.available)
            {
                page = None;
            }
            record_search_page_outcome(&mut self.targets, index, page);
            self.completed_outcomes = self.completed_outcomes.wrapping_add(1);
        }
        #[cfg(test)]
        {
            let gate = SEARCH_PROJECTION_TEST_GATE.lock().unwrap().clone();
            if let Some(gate) = gate {
                gate();
            }
        }
        if !current() {
            return None;
        }
        let mut entries = (*request.base_entries).clone();
        for (key, value) in request.entry_deltas.iter() {
            if let Some(value) = value {
                entries.insert(key.clone(), value.clone());
            } else {
                entries.remove(key);
            }
        }
        let entries = Arc::new(entries);
        let saved: HashSet<_> = entries.keys().cloned().collect();
        let policy =
            profile_policy::TitlePolicySnapshot::capture_browse(&profiles::ProfileStore::capture())
                .ok()
                .map(Arc::new);
        if !current() {
            return None;
        }
        #[cfg(test)]
        let mut stats = SearchPreparationStats::default();
        if self.score_stamp != Some(request.stamp.metadata_key()) {
            self.scores.clear();
            self.score_stamp = Some(request.stamp.metadata_key());
        }
        let mut remote = unique_search_results(&self.targets);
        remote.sort_by_cached_key(|meta| {
            let key = unified_search::result_key(meta);
            let score = *self.scores.entry(key).or_insert_with(|| {
                #[cfg(test)]
                {
                    stats.score_calls += 1;
                }
                {
                    let title = normalize_search_text(&meta.title());
                    let year = meta.year_str().map(|year| normalize_search_text(&year));
                    search_match_score_normalized(&self.normalized_query, &title, year.as_deref())
                }
            });
            std::cmp::Reverse(score)
        });
        let requires_saved = profile_policy::restricted() && !profile_policy::management_browsing();
        let allowed = |kind: &str, id: &str| {
            policy
                .as_ref()
                .is_some_and(|policy| policy.allows(kind, id))
                && (!requires_saved || entries.contains_key(&(kind.to_owned(), id.to_owned())))
        };
        remote.retain(|meta| allowed(&meta.type_, &meta.id));
        let local = unified_search::replace_saved_documents(
            &request.local,
            entries
                .iter()
                .filter(|((kind, id), _)| allowed(kind, id))
                .filter_map(|((kind, id), fact)| {
                    unified_search::memory_saved_document(
                        &request.query,
                        kind,
                        id,
                        &fact.name,
                        &fact.year,
                        &fact.poster,
                    )
                }),
            &saved,
        );
        let metas = unified_search::merge_plain(&local, &saved, remote.clone());
        let scope_counts = unified_search::scope_counts(&local, &saved, &remote);
        if self.header_stamp != Some(request.stamp.metadata_key()) {
            self.headers.clear();
            self.header_order.clear();
            self.header_bytes = 0;
            self.header_stamp = Some(request.stamp.metadata_key());
        }
        let mut hydrate = |meta: &MetaPreview| -> PreparedSearchRow {
            let key = (meta.type_.clone(), meta.id.clone());
            let poster = self.headers.get(&key).cloned().unwrap_or_else(|| {
                #[cfg(test)]
                {
                    stats.header_reads += 1;
                }
                let header = read_meta_header_for(&meta.type_, &meta.id);
                #[cfg(test)]
                {
                    stats.header_decodes += u64::from(header.is_some());
                }
                let poster = header.and_then(|header| {
                    (!header.poster_url.trim().is_empty()).then_some(header.poster_url)
                });
                let bytes = key.0.len() + key.1.len() + poster.as_ref().map_or(0, String::len);
                const MAX_BYTES: usize = 4 * 1024 * 1024;
                const MAX_HEADERS: usize = 16_384;
                while self.headers.len() >= MAX_HEADERS
                    || self.header_bytes.saturating_add(bytes) > MAX_BYTES
                {
                    let Some(old) = self.header_order.pop_front() else {
                        break;
                    };
                    if let Some(value) = self.headers.remove(&old) {
                        self.header_bytes = self.header_bytes.saturating_sub(
                            old.0.len() + old.1.len() + value.as_ref().map_or(0, String::len),
                        );
                    }
                }
                if bytes <= MAX_BYTES {
                    self.header_bytes += bytes;
                    self.header_order.push_back(key.clone());
                    self.headers.insert(key.clone(), poster.clone());
                }
                poster
            });
            let poster = request
                .entry_deltas
                .get(&key)
                .and_then(Option::as_ref)
                .filter(|fact| fact.poster_admitted && !fact.poster.trim().is_empty())
                .map(|fact| fact.poster.clone())
                .or_else(|| {
                    (request.frame.poster_stamp == Some(request.stamp.metadata_key()))
                        .then(|| {
                            request
                                .frame
                                .poster_overrides
                                .get(&unified_search::result_key(meta))
                        })
                        .flatten()
                        .cloned()
                })
                .or(poster)
                .or_else(|| {
                    entries.get(&key).and_then(|entry| {
                        (!entry.poster.trim().is_empty()).then(|| entry.poster.clone())
                    })
                })
                .or_else(|| meta.poster.clone())
                .unwrap_or_default();
            let (badge, context) = unified_search::card_text(meta);
            PreparedSearchRow {
                key: unified_search::result_key(meta),
                source: meta
                    .extra
                    .get("novaSourceUrl")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                title: meta.title(),
                context,
                badge,
                poster,
            }
        };
        let rows: Vec<_> = metas.iter().map(&mut hydrate).collect();
        let remote_rows = remote.iter().map(&mut hydrate).collect();
        let frame = Arc::new(SearchPlainFrame {
            keys: Arc::new(rows.iter().map(|row| row.key.clone()).collect()),
            poster_urls: Arc::new(rows.iter().map(|row| row.poster.clone()).collect()),
            poster_stamp: Some(request.stamp.metadata_key()),
            poster_overrides: Arc::new(
                rows.iter()
                    .filter_map(|row| {
                        let typed = (row.key.0.clone(), row.key.1.clone());
                        let admitted = request
                            .entry_deltas
                            .get(&typed)
                            .and_then(Option::as_ref)
                            .is_some_and(|fact| fact.poster_admitted && !fact.poster.is_empty());
                        let retained = request.frame.poster_stamp
                            == Some(request.stamp.metadata_key())
                            && request.frame.poster_overrides.contains_key(&row.key);
                        (admitted || retained).then(|| (row.key.clone(), row.poster.clone()))
                    })
                    .collect(),
            ),
            remote_rank: Arc::new(
                remote
                    .iter()
                    .enumerate()
                    .map(|(at, meta)| (unified_search::result_key(meta), at))
                    .collect(),
            ),
            local_sort: Arc::new(
                metas
                    .iter()
                    .filter(|meta| meta.extra.contains_key("novaLocalSearchAction"))
                    .map(|meta| (unified_search::result_key(meta), meta.name.to_lowercase()))
                    .collect(),
            ),
            remote: Arc::new(remote),
            remote_rows: Arc::new(remote_rows),
        });
        let plan = search_edit_plan(&request.frame.keys, &frame.keys);
        if !current() {
            return None;
        }
        let newly_completed = self
            .completed_outcomes
            .saturating_sub(request.applied_outcomes) as usize;
        let history = if newly_completed > 0
            && request.pending_outcomes.saturating_sub(newly_completed) == 0
            && !request.append
        {
            let mut history = read_search_history();
            remember_search_entry(&mut history, request.history_entry.clone());
            if current() {
                background_json::write("discover:search_history:v2", &history);
                Some(history)
            } else {
                None
            }
        } else {
            None
        };
        Some(PreparedSearchProjection {
            request,
            targets: self.targets.clone(),
            metas,
            rows,
            frame,
            entries,
            policy,
            policy_requires_saved: requires_saved,
            plan,
            #[cfg(test)]
            stats,
            completed_outcomes: self.completed_outcomes,
            history,
            scope_counts,
        })
    }
}
