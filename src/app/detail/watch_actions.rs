//! Marking watched, and what Watch now plays.
use super::*;

static WATCH_ACTION_BOOT: LazyLock<String> = LazyLock::new(|| {
    format!(
        "{:032x}-{:08x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        std::process::id()
    )
});

static WATCH_ACTION_SEQUENCE: AtomicU64 = AtomicU64::new(1);

static WATCH_ACTION_DEVICE: AtomicU64 = AtomicU64::new(0);

pub(in crate::app) fn initialize_manual_watch_actions(device: u64) {
    WATCH_ACTION_DEVICE.store(device, Ordering::Relaxed);
}

fn next_manual_watch_action() -> String {
    format!(
        "{:016x}-{}-{:016x}",
        WATCH_ACTION_DEVICE.load(Ordering::Relaxed),
        *WATCH_ACTION_BOOT,
        WATCH_ACTION_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    )
}

impl Bridge {
    /// Set one episode's watched flag, creating the entry when needed.
    /// Marking watched keeps a known position/duration so un-toggling
    /// restores the resume rail; unknown durations stay 0 (the row still
    /// renders ✓ via the watched flag). Marking unwatched clears the
    /// saved position back to fresh.
    pub(in crate::app) fn set_episode_watched_locked(
        map: &mut HashMap<String, EpisodeProgress>,
        series_id: &str,
        episode_id: &str,
        watched: bool,
    ) {
        let key = progress_map_key(series_id, episode_id);
        let now = now_secs();
        if watched {
            let entry = map.entry(key).or_insert_with(|| EpisodeProgress {
                series_id: series_id.to_string(),
                episode_id: episode_id.to_string(),
                ..Default::default()
            });
            entry.series_id = series_id.to_string();
            entry.episode_id = episode_id.to_string();
            entry.watched = true;
            // A second explicit Watch remains an action even if another alias
            // was just unwatched and this row's projection is still true.
            entry.manual_watch_action = Some(next_manual_watch_action());
            if let Some(history) = entry.history.as_mut() {
                history.rewatch = false;
            }
            // A fresh watch intent supersedes any earlier unwatch, so the
            // mesh merge can't mistake the stale unwatch for current intent.
            entry.unwatched_at_secs = 0;
            entry.updated_at_secs = now;
        } else {
            // The other provider's Watch can still be awaiting projection.
            // Explicit Unwatch must establish its own register even if this
            // provider has no materialized row yet.
            let entry = map.entry(key).or_insert_with(|| EpisodeProgress {
                series_id: series_id.to_string(),
                episode_id: episode_id.to_string(),
                ..Default::default()
            });
            entry.watched = false;
            entry.manual_watch_action = Some(next_manual_watch_action());
            entry.position_secs = 0.0;
            // Explicit unwatch intent: newer than the other side's state it
            // wins the mesh merge even against a stale `watched`.
            entry.unwatched_at_secs = now;
            entry.updated_at_secs = now;
        }
    }

    /// Main thread: quick-toggle one episode's watched flag (`✓` overlay,
    /// `W` key). `index` is into the filtered rows.
    pub(in crate::app) fn episode_toggle_watched(&self, index: usize) {
        let Some((series_id, episode_id, _)) = self.resolve_filtered_episode(index) else {
            return;
        };
        let Some(_reservation) = persistence::reserve(1) else {
            return;
        };
        let now_watched = {
            let mut state = self.shared.lock().unwrap();
            let now_watched = !state
                .progress
                .get(&progress_map_key(&series_id, &episode_id))
                .is_some_and(|p| p.watched);
            Self::set_episode_watched_locked(
                &mut state.progress,
                &series_id,
                &episode_id,
                now_watched,
            );
            now_watched
        };
        if now_watched {
            self.auto_delete_watched_downloads(&series_id, &[episode_id]);
        }
        self.persist_and_refresh_progress();
    }

    /// Main thread: episode context-menu action. `index` is into the
    /// filtered rows; `action`: 1 mark watched, 2 mark unwatched,
    /// 3 mark this + all previous (season order) watched, 4 clear resume
    /// position (keeps an existing watched flag).
    pub(in crate::app) fn episode_watch_action(&self, index: usize, action: i32) {
        if action == 6 {
            self.toggle_episode_progress_scope(index);
            return;
        }
        let Some((series_id, episode_id, ordered)) = self.resolve_filtered_episode(index) else {
            return;
        };
        if action == 5 {
            let type_ = self
                .shared
                .lock()
                .unwrap()
                .modal_item
                .as_ref()
                .map(|m| m.type_.clone());
            if let Some(type_) = type_ {
                spoiler::reveal(&type_, &series_id, &episode_id);
                self.refresh_spoiler_presentation();
            }
            return;
        }
        let Some(_reservation) = persistence::reserve(1) else {
            return;
        };
        let mut watched_ids: Vec<String> = Vec::new();
        {
            let mut state = self.shared.lock().unwrap();
            state.detail_opening_season = None;
            match action {
                1 => {
                    Self::set_episode_watched_locked(
                        &mut state.progress,
                        &series_id,
                        &episode_id,
                        true,
                    );
                    watched_ids.push(episode_id.clone());
                }
                2 => Self::set_episode_watched_locked(
                    &mut state.progress,
                    &series_id,
                    &episode_id,
                    false,
                ),
                3 => {
                    // Mark this + all previous watched, skipping unaired
                    // episodes (known future air date).
                    let today = today_days();
                    let upto = ordered.iter().position(|id| id == &episode_id);
                    let ids: Vec<String> = match upto {
                        Some(pos) => {
                            let videos = state
                                .modal_item
                                .as_ref()
                                .map(|m| m.videos.clone())
                                .unwrap_or_default();
                            ordered
                                .iter()
                                .take(pos + 1)
                                .filter(|id| {
                                    videos
                                        .iter()
                                        .find(|v| &v.id == *id)
                                        .map(|v| episode_is_out(v, today))
                                        .unwrap_or(true)
                                })
                                .cloned()
                                .collect()
                        }
                        None => vec![episode_id.clone()],
                    };
                    for id in &ids {
                        Self::set_episode_watched_locked(&mut state.progress, &series_id, id, true);
                    }
                    watched_ids.extend(ids);
                }
                4 => {
                    let key = progress_map_key(&series_id, &episode_id);
                    if let Some(entry) = state.progress.get_mut(&key) {
                        entry.position_secs = 0.0;
                        entry.updated_at_secs = now_secs();
                    }
                }
                _ => return,
            }
        }
        if !watched_ids.is_empty() {
            self.auto_delete_watched_downloads(&series_id, &watched_ids);
        }
        self.persist_and_refresh_progress();
    }

    /// Main thread: season context-menu action. `index` is into the season
    /// wall (unfiltered); `action`: 0 toggle whole season (unwatch when
    /// fully watched, else watch all), 1 mark watched, 2 mark unwatched.
    /// Watching only ever touches released episodes — unaired ones stay
    /// untouched (they surface on Home → Upcoming instead).
    pub(in crate::app) fn season_watch_action(&self, index: usize, action: i32) {
        if action == 3 {
            self.toggle_season_progress_scope(index);
            return;
        }
        let today = today_days();
        let (series_id, episode_ids, watched_flags): (String, Vec<String>, Vec<bool>) = {
            let state = self.shared.lock().unwrap();
            let Some(m) = state.modal_item.as_ref() else {
                return;
            };
            let visible_seasons = catalog_detail::seasons(&state, m);
            let Some(&season) = visible_seasons.get(index) else {
                return;
            };
            // Bulk actions skip unaired episodes (known future air date).
            let eps: Vec<&Video> = catalog_detail::episodes(&state, m, season)
                .into_iter()
                .filter(|v| episode_is_out(v, today))
                .collect();
            let ids = eps.iter().map(|v| v.id.clone()).collect::<Vec<_>>();
            let flags = eps
                .iter()
                .map(|v| {
                    state
                        .progress
                        .get(&progress_map_key(&m.id, &v.id))
                        .is_some_and(|p| p.watched)
                })
                .collect::<Vec<_>>();
            (m.id.clone(), ids, flags)
        };
        if episode_ids.is_empty() {
            return;
        }
        let target = match action {
            1 => true,
            2 => false,
            // Toggle: unwatch when fully watched, else watch everything
            // released (unaired episodes were filtered above).
            0 => !watched_flags.iter().all(|&w| w),
            _ => return,
        };
        let Some(_reservation) = persistence::reserve(1) else {
            return;
        };
        {
            let mut state = self.shared.lock().unwrap();
            for id in &episode_ids {
                Self::set_episode_watched_locked(&mut state.progress, &series_id, id, target);
            }
        }
        if target {
            self.auto_delete_watched_downloads(&series_id, &episode_ids);
        }
        self.persist_and_refresh_progress();
    }

    /// Keep the advertised episode identical to the primary action's target,
    /// independent of the selected season, text filter or episode page.
    pub(in crate::app) fn refresh_watch_action(&self) {
        self.publish_catalog_detail_scope();
        // Opening a title only needs its own flags, not offscreen queue rows
        // or the complete Calendar subscription/schedule projection.
        self.refresh_detail_queue_state();
        self.refresh_detail_reminder_state();
        self.refresh_watch_action_label();
    }

    // Manual episode edits only need this modal-local label. Rebuilding the
    // offscreen queue/Home surface belongs to the background projection path.
    pub(super) fn refresh_watch_action_label(&self) {
        let (label, resume_line) = {
            let state = self.shared.lock().unwrap();
            let Some(modal) = state.modal_item.as_ref() else {
                return;
            };
            if !catalog_detail::ready(&state, modal) {
                (text::tr("Choose an episode").into(), String::new())
            } else if modal.type_ == "movie"
                || (!state.catalog_detail.active()
                    && !modal.episodes_loading
                    && modal.seasons.is_empty())
            {
                (
                    watch_action_label(&modal.id, None, &state.progress),
                    String::new(),
                )
            } else {
                let videos = catalog_detail::view_videos(&state, modal);
                (
                    watch_action_label(&modal.id, Some(&videos), &state.progress),
                    tv_resume_line(&modal.id, &videos, &state.progress),
                )
            }
        };
        let up_next = {
            let state = self.shared.lock().unwrap();
            state
                .modal_item
                .as_ref()
                .filter(|modal| catalog_detail::ready(&state, modal))
                .and_then(|modal| up_next_episode(&state, modal))
                .map(|video| video.id)
                .unwrap_or_default()
        };
        if let Some(app) = self.app() {
            app.set_detail_watch_label(label.into());
            app.set_detail_resume_line(resume_line.into());
            app.set_detail_up_next_id(up_next.into());
        }
    }

    /// Movie and episode actions open the same selector; streams remain a
    /// manual choice so quality/addon preferences are respected.
    pub(in crate::app) fn watch_now(&self) {
        if self.party_active() {
            let request_id = {
                let state = self.shared.lock().unwrap();
                state.modal_item.as_ref().map(|modal| {
                    let videos = catalog_detail::view_videos(&state, modal);
                    watch_now_episode(&modal.id, &videos, &state.progress)
                        .map(|video| video.id.clone())
                        .unwrap_or_else(|| modal.id.clone())
                })
            };
            if request_id.is_none_or(|id| !self.party_preflight_modal(&id)) {
                return;
            }
        }
        self.publish_catalog_detail_scope();
        {
            let state = self.shared.lock().unwrap();
            if state
                .modal_item
                .as_ref()
                .is_some_and(|m| !catalog_detail::ready(&state, m))
            {
                return;
            }
        }
        let direct_streams = {
            let mut state = self.shared.lock().unwrap();
            state.detail_opening_season = None;
            let scoped = state.catalog_detail.active();
            let Some(modal) = state.modal_item.as_mut() else {
                return;
            };
            // Some addons can stream a title without providing episodes.
            // Keep that existing fallback reachable through the hero action.
            let direct = modal.type_ == "movie"
                || (!scoped && !modal.episodes_loading && modal.seasons.is_empty());
            modal.pending_watch_now = if direct {
                None
            } else {
                Some(WatchNowOrigin::Detail)
            };
            direct
        };
        let Some(app) = self.app() else {
            return;
        };
        if direct_streams {
            app.set_detail_deep_stream(false);
            app.set_detail_kb_s(0);
            app.set_stream_selector_open(true);
            self.party_prepare_stream_selection();
            if self.party_active() {
                let request_id = self
                    .shared
                    .lock()
                    .unwrap()
                    .modal_item
                    .as_ref()
                    .map(|m| m.request_id.clone());
                if let Some(id) = request_id {
                    self.start_stream_search(id);
                }
            }
            return;
        }
        app.set_detail_tab(3);
        app.set_detail_kb_zone(3);
        self.resolve_watch_now();
    }

    /// Back preserves the origin of selection: manual episodes return to
    /// their list, movies to Overview, and Home shortcuts to the root page.
    pub(in crate::app) fn stream_selector_back(&self) {
        self.player.release_window_transition();
        if self.season_download_is_replacement() {
            self.cancel_season_download();
            if let Some(app) = self.app() {
                app.set_modal_visible(false);
            }
            self.modal_closed();
            return;
        }
        self.remote_disconnect();
        self.cancel_pending_for_navigation();
        let Some(app) = self.app() else {
            return;
        };
        app.invoke_preserve_back_focus();
        if app.get_detail_deep_stream() {
            app.set_modal_visible(false);
            self.modal_closed();
        } else if !app.get_episode_context().is_empty() {
            self.episodes_back();
        } else {
            app.set_stream_selector_open(false);
            // Shown once already: opening it again does not fade them in.
            let streams = app.get_streams();
            for (index, mut row) in streams.iter().enumerate() {
                if std::mem::take(&mut row.reveal_new) {
                    streams.set_row_data(index, row);
                }
            }
            app.set_stream_action_open(false);
            app.set_detail_tab(0);
            app.set_detail_kb_zone(2);
            self.load_detail_similar();
            self.load_detail_age_rating();
        }
    }

    pub(super) fn cancel_watch_now(&self) {
        let mut state = self.shared.lock().unwrap();
        state.detail_opening_season = None;
        if let Some(modal) = state.modal_item.as_mut() {
            modal.pending_watch_now = None;
        }
    }

    /// Consume one pending intent once an eligible episode is known. With
    /// no cached candidate, wait for metadata before using the direct-stream
    /// fallback for providers that cannot list episodes.
    pub(super) fn resolve_watch_now(&self) {
        {
            let state = self.shared.lock().unwrap();
            if state
                .modal_item
                .as_ref()
                .is_some_and(|m| !catalog_detail::ready(&state, m))
            {
                return;
            }
        }
        let direct_origin = {
            let mut state = self.shared.lock().unwrap();
            let scoped = state.catalog_detail.active();
            let Some(modal) = state.modal_item.as_mut() else {
                return;
            };
            if !scoped && !modal.episodes_loading && modal.seasons.is_empty() {
                modal.pending_watch_now.take()
            } else {
                None
            }
        };
        if let Some(origin) = direct_origin {
            let request_id = self
                .shared
                .lock()
                .unwrap()
                .modal_item
                .as_ref()
                .map(|m| m.id.clone());
            if request_id.is_none_or(|id| !self.party_preflight_modal(&id)) {
                return;
            }
            if let Some(app) = self.app() {
                app.set_detail_kb_s(0);
                app.set_stream_selector_open(true);
                app.set_detail_deep_stream(matches!(origin, WatchNowOrigin::Featured));
            }
            self.party_bind_picker();
            return;
        }
        let selected = {
            let mut state = self.shared.lock().unwrap();
            let Some(modal) = state.modal_item.as_ref() else {
                return;
            };
            let Some(origin) = modal.pending_watch_now else {
                return;
            };
            let visible_videos = catalog_detail::view_videos(&state, modal);
            let target =
                watch_now_episode(&modal.id, &visible_videos, &state.progress).and_then(|video| {
                    let visible = catalog_detail::seasons(&state, modal);
                    let season_index = if state.catalog_detail.active() {
                        0
                    } else {
                        visible.iter().position(|&s| Some(s) == video.season)?
                    };
                    let row = catalog_detail::episodes(&state, modal, *visible.get(season_index)?)
                        .iter()
                        .position(|v| v.id == video.id)?;
                    Some((season_index, row))
                });
            drop(visible_videos);
            if target.is_none() && modal.episodes_loading {
                return;
            }
            let modal = state.modal_item.as_mut().unwrap();
            modal.pending_watch_now = None;
            target.map(|(season_index, row)| {
                modal.season_index = season_index;
                modal.episode_page = 0;
                (season_index, row, origin)
            })
        };
        let Some((season_index, row, origin)) = selected else {
            self.episodes_back();
            return;
        };
        let Some(app) = self.app() else {
            return;
        };
        app.set_episode_filter(SharedString::default());
        app.set_season_combo_idx(season_index as i32);
        self.refresh_episode_rows();
        self.episode_picked(row);
        if matches!(origin, WatchNowOrigin::Featured)
            && !app.get_modal_episodes()
            && !app.get_episode_context().is_empty()
        {
            app.set_detail_deep_stream(true);
        }
    }
}

/// TV Detail's line under the hero buttons, "S1 E3 · 24 min left": the
/// primary action's episode when it has a partial resume position (the same
/// remaining-time text Home's Continue cards use). Empty otherwise.
fn tv_resume_line(
    series_id: &str,
    videos: &[Video],
    map: &HashMap<String, EpisodeProgress>,
) -> String {
    let Some(video) = watch_now_episode(series_id, videos, map) else {
        return String::new();
    };
    let Some(record) = map.get(&progress_map_key(series_id, &video.id)) else {
        return String::new();
    };
    if record.watched
        || !(record.position_secs > 0.0
            && record.position_secs.is_finite()
            && record.duration_secs.is_finite()
            && record.duration_secs > record.position_secs)
    {
        return String::new();
    }
    let left =
        text::minutes_left(((record.duration_secs - record.position_secs) / 60.0).ceil() as u64);
    let episode = episode_se_label(video);
    if episode.is_empty() {
        left
    } else {
        format!("{episode} · {left}")
    }
}
