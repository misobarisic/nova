//! Continue watching and New episodes: building, hiding and their actions.
use super::*;

pub(super) struct ContinueRowDraft {
    pub(super) id: String,
    pub(super) type_: String,
    pub(super) episode_id: String,
    pub(super) title: String,
    pub(super) subtitle: String,
    pub(super) episode_title: String,
    pub(super) ep_no: String,
    pub(super) remaining: String,
    pub(super) art_url: String,
    pub(super) poster_url: String,
    pub(super) progress: f32,
    pub(super) badge: i32,
}

/// A queued Home projection may outlive a synced/manual completion. Prune
/// against live progress before exposing rows, keeping row/action indexes equal.
pub(super) fn prune_watched_new_episode_rows(state: &mut Shared) {
    let Shared {
        entries,
        progress,
        new_episodes_list,
        ..
    } = state;
    new_episodes_list.retain(|row| {
        entries.iter().any(|entry| {
            entry.id == row.series_id && entry.type_ == row.type_ && entry.allows_active_viewing()
        }) && !progress
            .get(&progress_map_key(&row.series_id, &row.episode_id))
            .is_some_and(|record| record.watched)
    });
}

impl Bridge {
    /// Rebuild [`Shared::continue_list`] from the progress map: one entry per
    /// library item with resumable playback — a series' in-progress or next
    /// not-yet-watched episode, or a movie still in progress. An in-progress
    /// episode (started, not watched) is offered as-is, whatever its air
    /// date; once the latest episode is finished, the next dated, released,
    /// not-yet-watched episode in order is offered instead (progress 0 =
    /// "not started yet"). Dateless episodes never surface on their own. Movies have no "next",
    /// so a watched movie is dropped. Series with nothing left to watch are
    /// skipped — Home → Upcoming covers the unaired tail. Items the user
    /// explicitly removed are skipped until a newer progress update (a resume)
    /// appears; see [`Shared::continue_hidden`].
    pub(in crate::app) fn rebuild_continue_list(&self) {
        let policy =
            profile_policy::TitlePolicySnapshot::capture(&profiles::ProfileStore::capture());
        // Home is a glanceable landing page, not a second library: keep
        // the grid bounded no matter how many series carry progress.
        const CONTINUE_MAX: usize = 20;
        self.migrate_viewing_activity();
        let groups = self.library_display_groups();
        // Capture typed positions and the latest record per library identity.
        // The history map stays borrowed while indexing; only the selected
        // latest records are copied for the later cache pass.
        let (identities, latest) = {
            let state = self.shared.lock().unwrap();
            let mut latest_refs: HashMap<&str, &EpisodeProgress> = HashMap::new();
            for record in state.progress.values() {
                if latest_refs
                    .get(record.series_id.as_str())
                    .is_none_or(|previous| {
                        continue_playback_order(record) > continue_playback_order(previous)
                    })
                {
                    latest_refs.insert(&record.series_id, record);
                }
            }
            let identities = state
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| {
                    policy
                        .as_ref()
                        .is_ok_and(|policy| policy.allows(&e.type_, &e.id))
                        && e.allows_active_viewing()
                        && latest_refs.contains_key(e.id.as_str())
                        && groups.is_representative(&e.type_, &e.id)
                })
                .map(|(index, entry)| HomeLibraryIdentity {
                    index,
                    type_: entry.type_.clone(),
                    id: entry.id.clone(),
                })
                .collect::<Vec<_>>();
            let latest: HashMap<String, EpisodeProgress> = identities
                .iter()
                .filter_map(|identity| {
                    let record = latest_refs.get(identity.id.as_str())?;
                    Some((identity.id.clone(), (**record).clone()))
                })
                .collect::<HashMap<_, _>>();
            (identities, latest)
        };
        let activity = read_viewing_activity();
        let new_hidden: HashMap<String, Vec<String>> =
            read_json(NEW_EPISODES_HIDDEN_KEY).unwrap_or_default();
        let today = today_days();
        let mut new_episodes: Vec<(i64, ContinueEntry)> = Vec::new();
        let mut list: Vec<ContinueEntry> = Vec::new();
        let mut episode_identities = HashMap::new();
        for identity in identities {
            if !policy
                .as_ref()
                .is_ok_and(|policy| policy.allows(&identity.type_, &identity.id))
            {
                continue;
            }
            // Process each cache independently so a large metadata response
            // never overlaps the next series' Video allocation.
            let episodes = (identity.type_ != "movie")
                .then(|| read_episodes_cache_for(&identity.type_, &identity.id))
                .flatten();
            let state = self.shared.lock().unwrap();
            let Some(entry) = state.entries.get(identity.index).filter(|entry| {
                entry.id == identity.id
                    && entry.type_ == identity.type_
                    && entry.allows_active_viewing()
            }) else {
                continue;
            };
            let Some(p) = latest.get(&identity.id) else {
                continue;
            };
            let episode_slice = episodes.as_deref().unwrap_or_default();
            let bucket = activity_bucket(
                &entry.id,
                episode_slice,
                &state.progress,
                activity.get(&entry.id),
                today,
            );
            if bucket == "Completed" {
                continue;
            }
            let returning =
                entry.type_ != "movie" && bucket == "New episodes" && !genuine_partial_rewatch(p);
            let episode_id = if returning {
                next_episode_to_watch(&entry.id, episode_slice, &state.progress)
                    .map(|v| v.id.clone())
            } else {
                continue_resume_id(
                    &entry.type_,
                    &entry.id,
                    p,
                    episodes.as_deref(),
                    &state.progress,
                )
            };
            let Some(episode_id) = episode_id else {
                continue;
            };
            let proofs = HomeEpisodeProofs::new(&entry.type_, episode_slice);
            let identity = proofs.aliases(&entry.type_, &episode_id);
            if returning {
                let available = new_episode_ids(&entry.id, episode_slice, &state.progress);
                if new_episodes_are_hidden(
                    &new_hidden,
                    &entry.type_,
                    &entry.id,
                    &available,
                    &proofs,
                ) {
                    continue;
                }
            } else if continue_is_hidden(
                &state.continue_hidden,
                &entry.type_,
                &entry.id,
                &identity,
                p.updated_at_secs,
            ) {
                continue;
            }
            episode_identities.insert(
                (entry.type_.clone(), entry.id.clone(), episode_id.clone()),
                identity,
            );
            let card = ContinueEntry {
                series_id: entry.id.clone(),
                type_: entry.type_.clone(),
                episode_id,
                updated_at_secs: p.updated_at_secs,
            };
            if returning {
                let newest = episode_slice
                    .iter()
                    .filter(|v| {
                        episode_has_air_date(v)
                            && episode_is_out(v, today)
                            && !state
                                .progress
                                .get(&progress_map_key(&entry.id, &v.id))
                                .is_some_and(|p| p.watched)
                    })
                    .filter_map(|v| v.released.as_deref().and_then(iso_days))
                    .max()
                    .unwrap_or(0);
                new_episodes.push((newest, card));
            } else {
                list.push(card);
            }
        }
        new_episodes
            .sort_by_key(|(newest, entry)| (std::cmp::Reverse(*newest), entry.series_id.clone()));
        list.sort_by_key(|c| std::cmp::Reverse(c.updated_at_secs));
        // Preserve every stored source/history record. Only duplicate cards for
        // the same proven episode collapse, with the latest playback first.
        let continue_visible = self
            .shared
            .lock()
            .unwrap()
            .cache_settings
            .home_row_enabled(&HomeRowSource::ContinueWatching);
        deduplicate_episode_home_rows(
            &mut list,
            &mut new_episodes,
            &episode_identities,
            continue_visible,
            CONTINUE_MAX,
        );
        let new_episodes = new_episodes.into_iter().map(|(_, entry)| entry).collect();
        let stale_map = {
            let mut state = self.shared.lock().unwrap();
            let mut latest_times = HashMap::new();
            for p in state.progress.values() {
                latest_times
                    .entry(p.series_id.as_str())
                    .and_modify(|at: &mut u64| *at = (*at).max(p.updated_at_secs))
                    .or_insert(p.updated_at_secs);
            }
            let stale: Vec<String> = state
                .continue_hidden
                .iter()
                .filter(|(id, at)| {
                    !is_home_hide_key(id)
                        && latest_times
                            .get(id.as_str())
                            .is_none_or(|updated| *updated > **at)
                })
                .map(|(id, _)| id.clone())
                .collect();
            for id in &stale {
                state.continue_hidden.remove(id);
            }
            state.new_episodes_list = new_episodes;
            state.continue_list = list;
            (!stale.is_empty()).then(|| state.continue_hidden.clone())
        };
        if let Some(map) = stale_map {
            write_continue_hidden(&map);
        }
    }

    /// Build the Home → Continue Watching rows (joined against library
    /// entries for title/poster and the episode cache for the label).
    /// Posters paint instantly when already decoded, otherwise dispatch.
    pub(in crate::app) fn current_continue_rows(&self) -> Vec<ContinueRow> {
        self.current_episode_home_rows(false)
    }

    pub(in crate::app) fn current_new_episode_rows(&self) -> Vec<ContinueRow> {
        self.current_episode_home_rows(true)
    }

    pub(super) fn current_episode_home_rows(&self, new: bool) -> Vec<ContinueRow> {
        let (list, enabled) = {
            let mut state = self.shared.lock().unwrap();
            if new {
                prune_watched_new_episode_rows(&mut state);
            }
            (
                if new {
                    state.new_episodes_list.clone()
                } else {
                    state.continue_list.clone()
                },
                state.cache_settings.home_row_enabled(if new {
                    &HomeRowSource::NewEpisodes
                } else {
                    &HomeRowSource::ContinueWatching
                }),
            )
        };
        if !enabled {
            return Vec::new();
        }
        let mut drafts = Vec::with_capacity(list.len());
        for c in &list {
            let episodes = read_episodes_cache_for(&c.type_, &c.series_id).unwrap_or_default();
            let state = self.shared.lock().unwrap();
            if !state.cache_settings.home_row_enabled(if new {
                &HomeRowSource::NewEpisodes
            } else {
                &HomeRowSource::ContinueWatching
            }) {
                return Vec::new();
            }
            let episode_artwork = state.cache_settings.home_episode_artwork;
            let landscape = state.cache_settings.home_landscape_cards;
            let current = if new {
                &state.new_episodes_list
            } else {
                &state.continue_list
            };
            if !current.iter().any(|item| {
                item.series_id == c.series_id
                    && item.type_ == c.type_
                    && item.episode_id == c.episode_id
            }) {
                continue;
            }
            let Some(e) = state
                .entries
                .iter()
                .find(|e| e.id == c.series_id && e.type_ == c.type_)
            else {
                continue;
            };
            let protected = spoiler::hidden(&state, &c.type_, &c.series_id, &c.episode_id);
            let episode_artwork = episode_artwork
                && spoiler::artwork_allowed(&state, &c.type_, &c.series_id, &c.episode_id);
            let video = episodes.iter().find(|v| v.id == c.episode_id);
            let subtitle = video
                .map(|v| {
                    if protected {
                        episode_se_label(v)
                    } else {
                        format!("{} · {}", episode_badge(v), episode_row_label(v))
                    }
                })
                .unwrap_or_else(|| text::tr("Resume").to_string());
            let record = state
                .progress
                .get(&progress_map_key(&c.series_id, &c.episode_id));
            let fraction = record
                .map(|p| progress_fraction(p.position_secs, p.duration_secs))
                .unwrap_or(0.0);
            let started = record
                .map(|p| (!p.watched && p.position_secs > 0.0) || genuine_partial_rewatch(p))
                .unwrap_or(false);
            let is_watched = |v: &Video| {
                state
                    .progress
                    .get(&progress_map_key(&c.series_id, &v.id))
                    .is_some_and(|p| p.watched)
            };
            let badge = continue_badge(&c.series_id, started, &c.episode_id, &episodes, is_watched);
            let art_url = home_shaped_art_url(
                &e.poster_url,
                &e.background_url,
                video,
                episode_artwork,
                landscape,
            );
            drafts.push(ContinueRowDraft {
                id: c.series_id.clone(),
                type_: c.type_.clone(),
                episode_id: c.episode_id.clone(),
                title: e.name.clone(),
                subtitle,
                episode_title: video
                    .filter(|_| !protected)
                    .map(episode_row_label)
                    .unwrap_or_default(),
                ep_no: video.map(episode_badge).unwrap_or_default(),
                remaining: if new {
                    text::new_episodes(
                        new_episode_ids(&c.series_id, &episodes, &state.progress).len(),
                    )
                } else {
                    continue_remaining(record)
                },
                art_url,
                poster_url: e.poster_url.clone(),
                progress: if new { 0.0 } else { fraction },
                badge: if new {
                    2
                } else if badge == 2 {
                    1
                } else {
                    badge
                },
            });
        }
        drafts
            .into_iter()
            .map(|d| {
                let (poster, is_loaded) = home_card_image(&d.art_url, &d.poster_url);
                ContinueRow {
                    last_time: previously_watched::due(
                        &self.shared.lock().unwrap().progress,
                        &d.type_,
                        &d.id,
                        now_secs(),
                    ),
                    media_type: d.type_.into(),
                    episode_id: d.episode_id.into(),
                    id: d.id.into(),
                    title: d.title.into(),
                    subtitle: d.subtitle.into(),
                    episode_title: d.episode_title.into(),
                    ep_no: d.ep_no.into(),
                    remaining: d.remaining.into(),
                    art_url: d.art_url.into(),
                    poster,
                    is_loaded,
                    progress: d.progress,
                    badge: d.badge,
                }
            })
            .collect()
    }

    /// Main thread: a Continue Watching card was picked — open the series
    /// detail page and jump straight to the resume episode's streams when
    /// its episode list is cached (otherwise the detail page opens
    /// normally and the user picks the episode once meta loads).
    pub(in crate::app) fn continue_picked(&self, index: usize) {
        let Some(c) = self.continue_entry(index) else {
            return;
        };
        self.episode_home_picked(c);
    }

    pub(in crate::app) fn new_episode_picked(&self, index: usize) {
        let entry = self
            .shared
            .lock()
            .unwrap()
            .new_episodes_list
            .get(index)
            .cloned();
        if let Some(entry) = entry {
            self.episode_home_picked(entry);
        }
    }

    fn episode_home_picked(&self, c: ContinueEntry) {
        if self.party_active() {
            let videos = read_episodes_cache_for(&c.type_, &c.series_id).unwrap_or_default();
            let video = videos.iter().find(|v| v.id == c.episode_id);
            let title = self
                .shared
                .lock()
                .unwrap()
                .entries
                .iter()
                .find(|e| e.id == c.series_id && e.type_ == c.type_)
                .map(|e| e.name.clone())
                .unwrap_or_default();
            if !self.party_preflight_media_for_title(
                nova_party::PartyMedia {
                    identity: party_source::canonical_media(
                        nova_playback_api::MediaIdentity {
                            media_type: c.type_.clone(),
                            title_id: c.series_id.clone(),
                            episode_id: c.episode_id.clone(),
                            title,
                            episode: video.map(|v| v.name.clone()).unwrap_or_default(),
                        },
                        &videos,
                    ),
                    season: video.and_then(|v| v.season),
                    episode: video.and_then(|v| v.episode.or(v.number)),
                    duration: 0.0,
                },
                &c.type_,
                &c.series_id,
            ) {
                return;
            }
        }
        if !self.episode_home_enter(&c.type_, &c.series_id) {
            return;
        }
        // Detail reads the cached episode list on a worker; the jump to the
        // resume episode's streams needs it, so it runs once it is shown.
        self.after_cached_episodes(move |bridge| bridge.episode_home_jump(&c));
    }

    /// Main thread: Detail is open on `c`'s title with its cached episode
    /// list (if any); open the resume episode's streams.
    fn episode_home_jump(&self, c: &ContinueEntry) {
        let is_movie = self
            .shared
            .lock()
            .unwrap()
            .modal_item
            .as_ref()
            .is_some_and(|m| m.id == c.series_id && m.type_ == c.type_ && m.type_ == "movie");
        if is_movie && let Some(app) = self.app() {
            self.watch_now();
            app.set_detail_deep_stream(true);
            return;
        }
        // Resolve the resume episode against the cached list (the rows
        // just built come from this same cache, so the index matches).
        let (season, row_idx) = {
            let state = self.shared.lock().unwrap();
            let m = match state.modal_item.as_ref() {
                Some(m) if m.id == c.series_id && m.type_ == c.type_ && !m.seasons.is_empty() => m,
                _ => return,
            };
            let videos = &m.videos;
            let v = match videos.iter().find(|v| v.id == c.episode_id) {
                Some(v) => v,
                None => return,
            };
            let season = v.season.unwrap_or(0);
            if !m.seasons.contains(&season) {
                return;
            }
            match Self::filtered_row_index(videos, season, "", &c.episode_id) {
                Some(i) => (season, i),
                None => return,
            }
        };
        {
            let mut state = self.shared.lock().unwrap();
            if let Some(m) = state.modal_item.as_mut()
                && m.id == c.series_id
            {
                m.season_index = m.seasons.iter().position(|&s| s == season).unwrap_or(0);
            }
        }
        if let Some(app) = self.app() {
            let idx = {
                self.shared
                    .lock()
                    .unwrap()
                    .modal_item
                    .as_ref()
                    .map(|m| m.season_index)
                    .unwrap_or(0)
            };
            app.set_season_combo_idx(idx as i32);
            app.set_detail_kb_ci(0);
            app.set_detail_kb_ep(0);
        }
        self.refresh_episode_rows();
        self.episode_picked(row_idx);
        // Deep-link: the streams view opened without the episode list being
        // visited, so system back must close the modal instead of revealing
        // the skipped list (see `kb_back` in detail.slint). Gate on the
        // streams view actually being active: `episode_picked` no-ops when
        // the episode no longer resolves (e.g. the cache moved on).
        if let Some(app) = self.app() {
            let on_streams = !app.get_modal_episodes() && !app.get_episode_context().is_empty();
            let still_same = self
                .shared
                .lock()
                .unwrap()
                .modal_item
                .as_ref()
                .is_some_and(|m| m.id == c.series_id && m.type_ == c.type_);
            if on_streams && still_same {
                app.set_detail_deep_stream(true);
            }
        }
    }

    pub(in crate::app) fn home_episode_action(
        &self,
        new_row: bool,
        type_: &str,
        id: &str,
        episode: &str,
        action: i32,
    ) {
        let entry = {
            let state = self.shared.lock().unwrap();
            episode_home_action_entry(&state, new_row, type_, id, episode)
        };
        let Some(entry) = entry else { return };
        match action {
            4 => self.open_last_time(&entry.type_, &entry.series_id, &entry.episode_id),
            3 => {
                spoiler::reveal(&entry.type_, &entry.series_id, &entry.episode_id);
                self.refresh_spoiler_presentation();
            }
            0 => self.episode_home_picked(entry),
            1 => {
                self.episode_home_enter(&entry.type_, &entry.series_id);
            }
            2 if new_row => self.remove_new_episode_entry(entry),
            // TV Hold OK on a Continue Watching card: the same undo offer
            // as the touch/desktop card menu.
            2 => {
                let title = self.continue_card_title(&entry.series_id);
                let prior = self.remove_continue_entry(entry);
                if !prior.is_empty() {
                    self.offer_undo(
                        text::undo_continue_removed(&title),
                        super::undo::UndoAction::ContinueRemove { prior },
                    );
                }
            }
            _ => {}
        }
    }

    /// The visible Continue Watching card title for a series (undo text).
    fn continue_card_title(&self, series_id: &str) -> String {
        self.app()
            .and_then(|app| {
                app.get_home_continue()
                    .iter()
                    .find(|row| row.id == series_id)
                    .map(|row| row.title.to_string())
            })
            .unwrap_or_default()
    }

    pub(in crate::app) fn continue_remove(&self, index: usize) {
        if let Some(entry) = self.continue_entry(index) {
            // The visible card's title names the undo offer.
            let title = self
                .app()
                .and_then(|app| app.get_home_continue().row_data(index))
                .map(|row| row.title.to_string())
                .unwrap_or_default();
            let prior = self.remove_continue_entry(entry);
            if !prior.is_empty() {
                self.offer_undo(
                    text::undo_continue_removed(&title),
                    super::undo::UndoAction::ContinueRemove { prior },
                );
            }
        }
    }

    /// Hide the entry; returns each changed hide key with its prior value.
    fn remove_continue_entry(&self, entry: ContinueEntry) -> Vec<(String, Option<u64>)> {
        let episodes = read_episodes_cache_for(&entry.type_, &entry.series_id).unwrap_or_default();
        let proofs = HomeEpisodeProofs::new(&entry.type_, &episodes);
        let (map, prior) = {
            let mut state = self.shared.lock().unwrap();
            let before = state.continue_hidden.clone();
            dismiss_continue(&mut state.continue_hidden, &entry, &proofs, now_secs());
            let prior = state
                .continue_hidden
                .iter()
                .filter(|(key, value)| before.get(*key) != Some(*value))
                .map(|(key, _)| (key.clone(), before.get(key).copied()))
                .collect::<Vec<_>>();
            (state.continue_hidden.clone(), prior)
        };
        write_continue_hidden(&map);
        self.rebuild_continue_list();
        self.apply_home_to_ui();
        prior
    }

    /// Continue Watching row at `index` (cloned), or `None` when the list
    /// changed under an in-flight menu.
    fn continue_entry(&self, index: usize) -> Option<ContinueEntry> {
        self.shared
            .lock()
            .unwrap()
            .continue_list
            .get(index)
            .cloned()
    }

    pub(super) fn episode_home_enter(&self, type_: &str, id: &str) -> bool {
        let entry = self
            .shared
            .lock()
            .unwrap()
            .entries
            .iter()
            .find(|e| e.id == id && e.type_ == type_)
            .cloned();
        if let Some(entry) = entry {
            self.open_library_entry(entry);
            true
        } else {
            false
        }
    }

    pub(in crate::app) fn continue_enter(&self, index: usize) {
        if let Some(entry) = self.continue_entry(index) {
            self.episode_home_enter(&entry.type_, &entry.series_id);
        }
    }

    pub(in crate::app) fn new_episode_enter(&self, index: usize) {
        let entry = self
            .shared
            .lock()
            .unwrap()
            .new_episodes_list
            .get(index)
            .cloned();
        if let Some(entry) = entry {
            self.episode_home_enter(&entry.type_, &entry.series_id);
        }
    }

    pub(in crate::app) fn new_episode_remove(&self, index: usize) {
        let entry = self
            .shared
            .lock()
            .unwrap()
            .new_episodes_list
            .get(index)
            .cloned();
        if let Some(entry) = entry {
            self.remove_new_episode_entry(entry);
        }
    }

    fn remove_new_episode_entry(&self, entry: ContinueEntry) {
        let episodes = read_episodes_cache_for(&entry.type_, &entry.series_id).unwrap_or_default();
        let proofs = HomeEpisodeProofs::new(&entry.type_, &episodes);
        let ids = new_episode_ids(
            &entry.series_id,
            &episodes,
            &self.shared.lock().unwrap().progress,
        );
        let mut hidden: HashMap<String, Vec<String>> =
            read_json(NEW_EPISODES_HIDDEN_KEY).unwrap_or_default();
        dismiss_new_episode_batch(&mut hidden, &entry, ids, &proofs);
        write_json(NEW_EPISODES_HIDDEN_KEY, &hidden);
        self.rebuild_continue_list();
        self.apply_home_to_ui();
    }
}

// Canonical episode IDs and current metadata aliases prove individual episodes,
// never an entire franchise. Movies deliberately have no cross-source collapse.
pub(super) fn episode_home_action_entry(
    state: &Shared,
    new_row: bool,
    type_: &str,
    id: &str,
    episode: &str,
) -> Option<ContinueEntry> {
    let rows = if new_row {
        &state.new_episodes_list
    } else {
        &state.continue_list
    };
    rows.iter()
        .find(|row| row.type_ == type_ && row.series_id == id && row.episode_id == episode)
        .filter(|row| {
            !new_row
                || !state
                    .progress
                    .get(&progress_map_key(&row.series_id, &row.episode_id))
                    .is_some_and(|p| p.watched)
        })
        .cloned()
}

pub(super) struct HomeEpisodeProofs {
    pub(super) aliases: HashMap<String, Vec<String>>,
}

impl HomeEpisodeProofs {
    pub(super) fn new(type_: &str, videos: &[Video]) -> Self {
        if !matches!(type_, "series" | "anime") {
            return Self {
                aliases: HashMap::new(),
            };
        }
        let compact = videos
            .iter()
            .map(|video| {
                let mut result = Video {
                    id: video.id.clone(),
                    ..Default::default()
                };
                result.extra.insert(
                    "novaStreamIds".into(),
                    serde_json::json!(confirmed_episode_stream_ids(video)),
                );
                result
            })
            .collect();
        let index = media_identity::IdentityIndex::new([media_identity::TitleInventory {
            media_type: type_.into(),
            series_id: "home-source".into(),
            videos: compact,
        }]);
        let mut aliases = HashMap::new();
        for group in index.progress_groups {
            let global = group
                .iter()
                .map(|(_, id)| id.clone())
                .filter(|id| media_identity::canonical_episode_namespace(id).is_some())
                .collect::<HashSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            for (_, id) in group {
                aliases.insert(id, global.clone());
            }
        }
        Self { aliases }
    }

    pub(super) fn aliases(&self, type_: &str, id: &str) -> Vec<String> {
        if !matches!(type_, "series" | "anime") {
            return Vec::new();
        }
        self.aliases.get(id).cloned().unwrap_or_else(|| {
            media_identity::canonical_episode_namespace(id)
                .map(|_| vec![id.into()])
                .unwrap_or_default()
        })
    }
}

pub(super) fn home_episode_identity(media_type: &str, id: &str, episodes: &[Video]) -> Vec<String> {
    HomeEpisodeProofs::new(media_type, episodes).aliases(media_type, id)
}

// Existing JSON maps/sync rows retain their value shapes. New keys distinguish
// a typed source title from a proven global episode; legacy raw IDs still read.
pub(super) fn home_title_hide_key(type_: &str, id: &str) -> String {
    watch_history::title_key(type_, id)
}

fn is_home_hide_key(id: &str) -> bool {
    id.starts_with('[')
        && serde_json::from_str::<Vec<String>>(id).is_ok_and(|parts| {
            parts.len() == 2 || (parts.len() == 3 && parts[0] == "episode" && parts[1].is_empty())
        })
}

fn home_episode_hide_key(id: &str) -> String {
    serde_json::to_string(&("episode", "", id)).expect("episode dismissal identity")
}

pub(super) fn continue_is_hidden(
    hidden: &HashMap<String, u64>,
    type_: &str,
    id: &str,
    aliases: &[String],
    updated: u64,
) -> bool {
    hidden
        .get(id)
        .filter(|_| !is_home_hide_key(id))
        .into_iter()
        .chain(hidden.get(&home_title_hide_key(type_, id)))
        .chain(
            aliases
                .iter()
                .filter_map(|alias| hidden.get(&home_episode_hide_key(alias))),
        )
        .any(|at| *at >= updated)
}

pub(super) fn new_episodes_are_hidden(
    hidden: &HashMap<String, Vec<String>>,
    type_: &str,
    id: &str,
    available: &[String],
    proofs: &HomeEpisodeProofs,
) -> bool {
    available.iter().all(|episode| {
        hidden
            .get(id)
            .filter(|_| !is_home_hide_key(id))
            .into_iter()
            .chain(hidden.get(&home_title_hide_key(type_, id)))
            .any(|ids| ids.contains(episode))
            || proofs.aliases(type_, episode).iter().any(|alias| {
                hidden
                    .get(&home_episode_hide_key(alias))
                    .is_some_and(|ids| ids.contains(alias))
            })
    })
}

pub(super) fn dismiss_continue(
    hidden: &mut HashMap<String, u64>,
    entry: &ContinueEntry,
    proofs: &HomeEpisodeProofs,
    now: u64,
) {
    let at = now.max(entry.updated_at_secs);
    for key in std::iter::once(home_title_hide_key(&entry.type_, &entry.series_id)).chain(
        proofs
            .aliases(&entry.type_, &entry.episode_id)
            .iter()
            .map(|alias| home_episode_hide_key(alias)),
    ) {
        hidden
            .entry(key)
            .and_modify(|old| *old = (*old).max(at))
            .or_insert(at);
    }
}

pub(super) fn dismiss_new_episode_batch(
    hidden: &mut HashMap<String, Vec<String>>,
    entry: &ContinueEntry,
    ids: Vec<String>,
    proofs: &HomeEpisodeProofs,
) {
    for alias in ids.iter().flat_map(|id| proofs.aliases(&entry.type_, id)) {
        hidden.insert(home_episode_hide_key(&alias), vec![alias]);
    }
    hidden.insert(home_title_hide_key(&entry.type_, &entry.series_id), ids);
}

pub(in crate::app) fn clear_home_continue_hidden(
    state: &mut Shared,
) -> Option<HashMap<String, u64>> {
    let target = state.playback.as_ref()?;
    let type_ = target
        .history
        .as_ref()
        .map(|history| history.type_.as_str())
        .unwrap_or_default();
    let videos = state
        .modal_item
        .as_ref()
        .filter(|modal| modal.id == target.series_id && modal.type_ == type_)
        .map(|modal| modal.videos.as_slice())
        .unwrap_or_default();
    let aliases = home_episode_identity(type_, &target.episode_id, videos);
    let keys = std::iter::once(target.series_id.clone())
        .chain(std::iter::once(home_title_hide_key(
            type_,
            &target.series_id,
        )))
        .chain(aliases.iter().map(|alias| home_episode_hide_key(alias)))
        .collect::<Vec<_>>();
    let mut changed = false;
    for key in keys {
        changed |= state.continue_hidden.remove(&key).is_some();
    }
    changed.then(|| state.continue_hidden.clone())
}

pub(super) type HomeEpisodeIdentities = HashMap<(String, String, String), Vec<String>>;

pub(super) fn retain_home_episode(
    card: &ContinueEntry,
    identities: &HomeEpisodeIdentities,
    seen: &mut HashSet<String>,
) -> bool {
    let Some(aliases) = identities.get(&(
        card.type_.clone(),
        card.series_id.clone(),
        card.episode_id.clone(),
    )) else {
        return true;
    };
    let duplicate = aliases.iter().any(|alias| seen.contains(alias));
    // A suppressed source may bridge another confirmed catalog namespace.
    seen.extend(aliases.iter().cloned());
    !duplicate
}

pub(super) fn deduplicate_episode_home_rows(
    continuing: &mut Vec<ContinueEntry>,
    new: &mut Vec<(i64, ContinueEntry)>,
    identities: &HomeEpisodeIdentities,
    continue_visible: bool,
    limit: usize,
) {
    let source_aliases = continuing
        .iter()
        .filter(|_| continue_visible)
        .filter_map(|card| {
            identities.get(&(
                card.type_.clone(),
                card.series_id.clone(),
                card.episode_id.clone(),
            ))
        })
        .collect::<Vec<_>>();
    let mut seen = HashSet::new();
    continuing.retain(|card| retain_home_episode(card, identities, &mut seen));
    continuing.truncate(limit);
    // A disabled rail or a card outside its cap cannot stand in for a visible
    // New Episodes card. Still deduplicate each rail independently.
    seen.clear();
    if continue_visible {
        for card in continuing {
            retain_home_episode(card, identities, &mut seen);
        }
        // A suppressed duplicate may carry a second confirmed namespace for
        // a retained card. Preserve that bridge without admitting unrelated
        // episodes from cards beyond the visible cap.
        loop {
            let previous = seen.len();
            for aliases in &source_aliases {
                if aliases.iter().any(|alias| seen.contains(alias)) {
                    seen.extend(aliases.iter().cloned());
                }
            }
            if seen.len() == previous {
                break;
            }
        }
    }
    new.retain(|(_, card)| retain_home_episode(card, identities, &mut seen));
    new.truncate(limit);
}

pub(super) fn continue_remaining(record: Option<&EpisodeProgress>) -> String {
    let Some(record) = record else {
        return String::new();
    };
    if record.watched && !genuine_partial_rewatch(record) {
        return text::tr("Completed").into();
    }
    if record.position_secs > 0.0
        && record.duration_secs > record.position_secs
        && record.position_secs.is_finite()
        && record.duration_secs.is_finite()
    {
        return text::minutes_left(
            ((record.duration_secs - record.position_secs) / 60.0).ceil() as u64,
        );
    }
    String::new()
}

pub(super) fn upcoming_entry_matches_at(
    list: &[UpcomingEntry],
    index: usize,
    expected: &UpcomingEntry,
) -> bool {
    list.get(index).is_some_and(|current| {
        current.series_id == expected.series_id
            && current.type_ == expected.type_
            && current.episode_id == expected.episode_id
            && current.air_days == expected.air_days
    })
}

/// Which badge a Continue Watching card gets: 0 = resume (no badge — the
/// progress rail shows it), 1 = "Next up" (still working through the
/// series: older dated, released episodes unwatched), 2 = "New Episode"
/// (everything else dated and released is already watched, so this one is
/// new). `started` is whether the offered episode has started, unwatched
/// progress; `episode_id` the offered episode; `is_watched` resolves any
/// episode against the progress map.
pub(super) fn continue_badge(
    series_id: &str,
    started: bool,
    episode_id: &str,
    episodes: &[Video],
    is_watched: impl Fn(&Video) -> bool,
) -> i32 {
    if started {
        return 0;
    }
    let policy = nova_config::progress::active_progress_policy(series_id);
    let backlog = episodes.iter().any(|v| {
        v.id != episode_id
            && policy.includes(&v.id, v.season)
            && episode_has_air_date(v)
            && episode_is_out(v, today_days())
            && !is_watched(v)
    });
    if backlog { 1 } else { 2 }
}

/// Which episode/movie id Continue Watching should offer for one library entry:
/// the in-progress one, or — once a series' latest episode is finished — the
/// next dated, released, not-yet-watched episode. Dateless episodes never
/// surface on their own (no schedule to count down to); a manually started
/// one still resumes through the in-progress branch. Movies have no "next",
/// so they only appear while in progress. `None` means nothing left to continue.
pub(crate) fn continue_resume_id(
    type_: &str,
    item_id: &str,
    latest: &EpisodeProgress,
    episodes: Option<&[Video]>,
    progress: &HashMap<String, EpisodeProgress>,
) -> Option<String> {
    if type_ != "movie" {
        let policy = nova_config::progress::active_progress_policy(item_id);
        let video = episodes.and_then(|rows| rows.iter().find(|v| v.id == latest.episode_id));
        if !policy.includes(&latest.episode_id, video.and_then(|v| v.season)) {
            return watch_now_episode(item_id, episodes?, progress).map(|v| v.id.clone());
        }
    }
    // Completion stays sticky in stored progress. Only a captured playback
    // opening can turn that record into a resumable rewatch; a manual mark at
    // an old partial position must still advance to the next episode.
    if genuine_partial_rewatch(latest) {
        return Some(continue_native_resume_id(
            type_,
            item_id,
            &latest.episode_id,
            episodes,
        ));
    }
    if type_ == "movie" {
        return (!latest.watched && latest.position_secs > 0.0).then(|| latest.episode_id.clone());
    }
    if latest.watched {
        next_episode_to_watch(item_id, episodes?, progress).map(|v| v.id.clone())
    } else if latest.position_secs > 0.0 {
        Some(continue_native_resume_id(
            type_,
            item_id,
            &latest.episode_id,
            episodes,
        ))
    } else {
        next_episode_to_watch(item_id, episodes?, progress).map(|v| v.id.clone())
    }
}

pub(super) fn continue_native_resume_id(
    type_: &str,
    item_id: &str,
    episode_id: &str,
    episodes: Option<&[Video]>,
) -> String {
    let Some(episodes) = episodes.filter(|episodes| {
        type_ != "movie" && !episodes.iter().any(|video| video.id == episode_id)
    }) else {
        return episode_id.to_owned();
    };
    // Projected aliases share playback clocks, so the latest-record tie can
    // select an alias absent from the native inventory. Resolve only through
    // the same conflict/ambiguity checks as progress reconciliation. Compact
    // videos avoid cloning descriptions/artwork merely to index identities.
    let videos = episodes
        .iter()
        .map(|video| {
            let mut compact = Video {
                id: video.id.clone(),
                ..Default::default()
            };
            compact.extra.insert(
                "novaStreamIds".into(),
                serde_json::json!(confirmed_episode_stream_ids(video)),
            );
            compact
        })
        .collect();
    let index = media_identity::IdentityIndex::new([media_identity::TitleInventory {
        media_type: type_.to_owned(),
        series_id: item_id.to_owned(),
        videos,
    }]);
    let group = index.progress_groups.iter().find(|group| {
        group
            .iter()
            .any(|(parent, id)| parent == item_id && id == episode_id)
    });
    let Some(group) = group else {
        return episode_id.to_owned();
    };
    let mut natives = episodes.iter().filter(|video| {
        group
            .iter()
            .any(|(parent, id)| parent == item_id && *id == video.id)
    });
    match (natives.next(), natives.next()) {
        (Some(video), None) => video.id.clone(),
        _ => episode_id.to_owned(),
    }
}

pub(super) fn genuine_partial_rewatch(record: &EpisodeProgress) -> bool {
    record.play_count > 0
        && record
            .history
            .as_ref()
            .is_some_and(|history| history.rewatch)
        && record.position_secs.is_finite()
        && record.duration_secs.is_finite()
        && resumable_position(record.position_secs, record.duration_secs, false)
}

pub(super) fn continue_playback_order(record: &EpisodeProgress) -> (u64, &str) {
    (
        record
            .history
            .as_ref()
            .map_or(record.updated_at_secs, |history| history.played_at_secs),
        &record.episode_id,
    )
}

/// Read the Continue Watching hide map (empty when absent/corrupt).
pub(crate) fn read_continue_hidden() -> HashMap<String, u64> {
    read_json::<HashMap<String, u64>>(CONTINUE_HIDDEN_KEY).unwrap_or_default()
}

/// Persist the Continue Watching hide map and, unless remote data is being
/// applied, push it mesh-wide (`continue_hidden` domain). Removed keys become
/// tombstones via `sync_records`.
pub(crate) fn write_continue_hidden(map: &HashMap<String, u64>) {
    write_json(CONTINUE_HIDDEN_KEY, map);
    if !applying() {
        notify_continue_hidden(map);
    }
}

pub(crate) const NEW_EPISODES_HIDDEN_KEY: &str = "new_episodes_hidden:v1";

pub(super) fn new_episode_ids(
    id: &str,
    episodes: &[Video],
    progress: &HashMap<String, EpisodeProgress>,
) -> Vec<String> {
    let policy = nova_config::progress::active_progress_policy(id);
    let mut ids: Vec<_> = episodes
        .iter()
        .filter(|v| {
            policy.includes(&v.id, v.season)
                && episode_has_air_date(v)
                && episode_is_out(v, today_days())
                && !progress
                    .get(&progress_map_key(id, &v.id))
                    .is_some_and(|p| p.watched)
        })
        .map(|v| v.id.clone())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}
