//! The stream list: order, filters, marks and picking one.
use super::*;

impl Bridge {
    /// Main thread: display the stream rows for the still-open modal item
    /// whose current stream request matches `request_id`.
    /// Reserve the number of text lines a stream row will need: its explicit
    /// newline lines plus a conservative estimate of word-wrapped lines, so the
    /// UI can give each card an explicit height that always fits the text.
    pub(in crate::app) fn estimate_stream_lines(text: &str) -> i32 {
        // ~90 latin chars fit one line at the default window width, so a
        // smaller constant over-counts wrapped lines and makes rows too tall.
        const CHARS_PER_LINE: usize = 90;
        let mut total: i32 = 0;
        for line in text.split('\n') {
            let chars = line.chars().count();
            let wraps = if chars == 0 {
                0
            } else {
                chars.div_ceil(CHARS_PER_LINE)
            };
            total += wraps as i32;
        }
        total.max(1)
    }

    /// One addon answered the stream query: merge its rows into the list and
    /// refresh the UI immediately. An empty `new_rows` drops the addon's pill
    /// (it returned nothing).
    pub(super) fn stream_addon_updated(
        &self,
        context: StreamResponseContext,
        new_rows: Vec<StreamUi>,
        complete: bool,
    ) {
        let StreamResponseContext {
            request_id,
            generation,
            addon,
            owner_url,
            cache_hit,
            ..
        } = context;
        let searching = {
            let mut state = self.shared.lock().unwrap();
            if !stream_response_is_current(&state, &request_id, generation) {
                return;
            }
            refresh_stream_owner_order(&mut state);
            let selected_label = state
                .stream_filter
                .checked_sub(1)
                .and_then(|i| state.stream_addons.get(i))
                .cloned();
            if complete {
                state.stream_pending.retain(|owner| owner != &owner_url);
                if cache_hit && !new_rows.is_empty() {
                    state.stream_cached_owners.insert(owner_url.clone());
                } else {
                    state.stream_cached_owners.remove(&owner_url);
                }
            }
            // A snapshot can insert anywhere, reorder, or remove rows without
            // duplicating earlier publications or touching a namesake addon.
            replace_stream_snapshot(&mut state.stream_all, &owner_url, new_rows);
            let label_pending = state
                .stream_pending
                .iter()
                .any(|owner| state.stream_owner_labels.get(owner).unwrap_or(owner) == &addon);
            if complete && !label_pending && !state.stream_all.iter().any(|row| row.addon == addon)
            {
                // Returned nothing: remove its pill and fall back to All if it
                // was the active filter.
                if let Some(pos) = state.stream_addons.iter().position(|a| a == &addon) {
                    state.stream_addons.remove(pos);
                    state.stream_filter = selected_label
                        .as_ref()
                        .and_then(|selected| {
                            state
                                .stream_addons
                                .iter()
                                .position(|label| label == selected)
                        })
                        .map_or(0, |index| index + 1);
                }
            }
            !state.stream_pending.is_empty()
        };

        self.apply_stream_filter();
        if let Some(app) = self.app() {
            app.set_streams_searching(searching);
        }
        self.publish_stream_refresh_gate();
        if !searching {
            self.season_download_list_ready();
            // TV Up Next "Play now" waits for every add-on, then picks.
            self.resolve_play_now();
        }
    }

    /// Build the displayed stream list from `stream_all`, narrowed by the
    /// active per-addon filter: the pinned download rows for this request
    /// first, then the filtered addon rows, plus the status hint.
    pub(super) fn compute_stream_view(&self) -> (Vec<StreamUi>, StreamMarks, String) {
        let local = self.local_rows_for_modal();
        let (
            filtered,
            filter,
            addon_count,
            total,
            pending_count,
            addon_label,
            request_id,
            media_type,
            media_id,
            series_id,
        ) = {
            let mut state = self.shared.lock().unwrap();
            local_streams::show_pill(&mut state, local.len());
            refresh_stream_owner_order(&mut state);
            let request_id = state
                .modal_item
                .as_ref()
                .map(|m| m.request_id.clone())
                .unwrap_or_default();
            let filter = state.stream_filter;
            let selected = filter
                .checked_sub(1)
                .and_then(|i| state.stream_addons.get(i))
                .cloned();
            let mut allowed = StreamUi::allowed_sources(profiles::ProfileStore::capture());
            let mut filtered: Vec<StreamUi> = state
                .stream_all
                .iter()
                .filter(|s| allowed(s))
                .filter(|s| filter == 0 || selected.as_deref().is_some_and(|a| a == s.addon))
                .cloned()
                .collect();
            // Establish a stable tie order independent of response timing.
            // Universal rules rank the combined list across owners below.
            if !state.stream_owner_order.is_empty() {
                sort_streams_by_owner(&mut filtered, &state.stream_owner_order);
            } else if filter == 0 {
                sort_streams_by_addon(&mut filtered, &state.stream_addons);
            }
            (
                filtered,
                filter,
                state
                    .stream_addons
                    .iter()
                    .filter(|label| *label != local_streams::PILL)
                    .count(),
                state.stream_all.len(),
                state.stream_pending.len(),
                selected,
                request_id,
                state
                    .modal_item
                    .as_ref()
                    .map(|m| m.type_.clone())
                    .unwrap_or_default(),
                state
                    .modal_item
                    .as_ref()
                    .map(|m| m.id.clone())
                    .unwrap_or_default(),
                state
                    .modal_item
                    .as_ref()
                    .and_then(|m| stream_series_scope(&m.type_, &m.id)),
            )
        };

        let own_files = addon_label.as_deref() == Some(local_streams::PILL);
        let mut hint = if own_files {
            String::new()
        } else if pending_count > 0 {
            text::searching_streams(pending_count)
        } else if total == 0 && !local.is_empty() {
            String::new()
        } else if total == 0 {
            text::tr("No streams found.").to_string()
        } else if filter == 0 {
            text::streams_found(total, addon_count)
        } else {
            match addon_label.as_deref() {
                Some(label) => text::streams_found_from(filtered.len(), label),
                None => text::streams_found_single(filtered.len()),
            }
        };
        let warnings = self
            .shared
            .lock()
            .unwrap()
            .stream_warnings
            .values()
            .flat_map(|rows| rows.iter())
            .map(|(source, message)| {
                if source.is_empty() {
                    text::tr(message).to_owned()
                } else {
                    format!("{source}: {}", text::tr(message))
                }
            })
            .collect::<Vec<_>>();
        if !warnings.is_empty() {
            hint.push('\n');
            hint.push_str(&warnings.join("\n"));
        }
        let mut filtered = filtered;
        if !active_torrent_settings().enabled {
            filtered.retain(|stream| !matches!(stream.source, StreamSource::Torrent { .. }));
        }
        let rules = self.effective_stream_filter_rules();
        let hidden = stream_filters::apply_stream_rules(&mut filtered, &rules);
        if let Some(app) = self.app() {
            app.global::<crate::StreamFiltersBridge>()
                .set_hidden_count(hidden.min(i32::MAX as usize) as i32);
            // TV Streams' panel: the rules behind this ranking, one line.
            let line = text::stream_rules_line(&rules);
            let bridge = app.global::<crate::DetailBridge>();
            if bridge.get_stream_rules_line().as_str() != line {
                bridge.set_stream_rules_line(line.into());
            }
        }
        if hidden > 0 {
            if filtered.is_empty() && pending_count == 0 {
                hint = text::tr(
                    "No addon streams match your rules. Change them in Settings → Player.",
                )
                .to_owned();
            } else {
                hint.push('\n');
                hint.push_str(&text::stream_rules_hidden(hidden));
            }
        }
        let mut displayed: Vec<StreamUi> = local;
        if filter != 0 && !own_files {
            displayed.clear();
        }
        displayed.extend(
            self.downloads
                .jobs_for_request(&request_id)
                .into_iter()
                .filter(|job| {
                    !own_files && job.media_type == media_type && job.media_id == media_id
                })
                .map(|job| {
                    let path = job.artifact_path.clone().unwrap_or_default();
                    StreamUi {
                        id: format!("download:{}", job.id),
                        choice_id: Some(stream_choice_identity(
                            "",
                            &media_type,
                            &request_id,
                            &addons::Stream {
                                url: Some(format!("nova-download:{}", job.id)),
                                ..Default::default()
                            },
                        )),
                        owner_url: String::new(),
                        display: job.display.clone(),
                        card: downloaded_stream_card(&job),
                        source: StreamSource::Downloaded {
                            job_id: job.id.clone(),
                            path,
                        },
                        addon: job.addon.clone(),
                        download: Some(job),
                    }
                }),
        );
        displayed.extend(filtered);
        if self.shared.lock().unwrap().season_download.is_some() {
            // Planning offers downloadable files only. Browser handoffs and
            // existing jobs must never look like selectable episode sources.
            displayed.retain(season_downloads::downloadable);
        }
        let last_used = self.last_stream.identity(nova_config::now_secs());
        let has_exact = last_used.as_deref().is_some_and(|id| {
            displayed.iter().any(|row| {
                stream_recommendation_usable(row) && row.choice_id.as_deref() == Some(id)
            })
        });
        // Kept beyond the pick: the Best match card's reason line names
        // which remembered facts this row matched.
        let preference = if has_exact {
            None
        } else {
            series_id.as_deref().and_then(|id| {
                self.last_stream
                    .series_preference(id, nova_config::now_secs())
            })
        };
        let recommended_id = preference
            .as_ref()
            .and_then(|preference| recommended_stream(&displayed, last_used.as_deref(), preference))
            .and_then(|index| displayed[index].choice_id.clone());
        promote_last_stream(
            &mut displayed,
            last_used
                .as_deref()
                .filter(|_| has_exact)
                .or(recommended_id.as_deref()),
        );
        // Apply the complete user order after remembered-family promotion,
        // across every addon. Only true comparator ties retain that promotion.
        stream_filters::rank_stream_rules(&mut displayed, &rules);
        // A watch party pick outranks the remembered source and the user's
        // ordering rules: everyone should play the same file, so it leads
        // the remote rows instead of sitting wherever the rules put it.
        let party_index = self.party_recommended_index(&displayed).map(|index| {
            let first_remote = displayed
                .iter()
                .position(|row| !row.is_on_device())
                .unwrap_or(index)
                .min(index);
            let row = displayed.remove(index);
            displayed.insert(first_remote, row);
            first_remote
        });
        // Each badge marks one row at most: the first match in list order,
        // even if several rows share a choice identity.
        let last_used_index = last_used.as_deref().and_then(|id| {
            displayed.iter().position(|row| {
                stream_recommendation_usable(row) && row.choice_id.as_deref() == Some(id)
            })
        });
        let recommended_index = recommended_id.as_deref().and_then(|id| {
            displayed
                .iter()
                .position(|row| !row.is_on_device() && row.choice_id.as_deref() == Some(id))
        });
        let original_language = self.modal_original_language();
        let marks = StreamMarks {
            last_used_index,
            party_index,
            recommended_index,
            preference,
            original_language,
        };
        (displayed, marks, hint)
    }

    /// Push the stream rows to the UI (rows + hint).
    ///
    /// Progress ticks call this several times a second while a download runs.
    /// Replacing the whole `VecModel` each time destroys every row delegate —
    /// including the per-row hold timer that opens the action sheet on
    /// Android — so a hold can never reach its threshold and the sheet never
    /// appears. When the row identity/order is unchanged (the common
    /// progress-only case) update the existing rows in place via
    /// `set_row_data`, which preserves the delegates and their timers. New
    /// addon batches insert/remove by stable ID so retained rows also keep
    /// their reveal state instead of fading out again with every response.
    pub(in crate::app) fn apply_stream_filter(&self) {
        self.apply_stream_filter_with_focus(true);
    }

    fn apply_stream_filter_with_focus(&self, preserve_focus: bool) {
        if self.remote_output_selected() {
            return;
        }
        let Some(app) = self.app() else {
            return;
        };
        // Touch/pointer browsing has no selected keyboard row. Following the
        // stored cursor would skip higher-priority results as they arrive and
        // move to the old row's new page, despite correctly sorted All rows.
        let preserve_focus = preserve_focus && app.get_kb_active();
        let previous_focus = app.get_detail_kb_s().max(0) as usize;
        let focused_id = if preserve_focus {
            self.shared
                .lock()
                .unwrap()
                .streams
                .get(previous_focus)
                .map(|row| row.id.clone())
        } else {
            None
        };
        let (displayed, marks, hint) = self.compute_stream_view();
        // Reorder pills alongside All's rows, preserving the selected addon
        // by identity. Avoid rebuilding unchanged models on progress ticks.
        let (addons, loading, counts, filter) = {
            let state = self.shared.lock().unwrap();
            let addons: Vec<SharedString> = state
                .stream_addons
                .iter()
                .map(|label| local_streams::pill_text(label).into())
                .collect();
            let loading: Vec<bool> = state
                .stream_addons
                .iter()
                .map(|label| {
                    state
                        .stream_pending
                        .iter()
                        .any(|owner| state.stream_owner_labels.get(owner).unwrap_or(owner) == label)
                })
                .collect();
            // TV filter chips carry counts (tv.html): every resolved row per
            // addon before the addon filter narrows the list; index 0 is All.
            let own = state.local_folders.view.shown;
            let mut counts = vec![(state.stream_all.len() + own).min(i32::MAX as usize) as i32];
            counts.extend(state.stream_addons.iter().map(|label| {
                if label == local_streams::PILL {
                    return own.min(i32::MAX as usize) as i32;
                }
                state
                    .stream_all
                    .iter()
                    .filter(|stream| &stream.addon == label)
                    .count()
                    .min(i32::MAX as usize) as i32
            }));
            (addons, loading, counts, state.stream_filter)
        };
        let bridge = app.global::<crate::DetailBridge>();
        if !bridge
            .get_stream_addon_counts()
            .iter()
            .eq(counts.iter().copied())
        {
            bridge.set_stream_addon_counts(Rc::new(VecModel::from(counts)).into());
        }
        if !app.get_stream_addons().iter().eq(addons.iter().cloned()) {
            app.set_stream_addons(Rc::new(VecModel::from(addons)).into());
        }
        if !app.get_stream_loading().iter().eq(loading.iter().copied()) {
            app.set_stream_loading(Rc::new(VecModel::from(loading)).into());
        }
        app.set_stream_filter(filter as i32);
        let focused_index = focused_id
            .as_ref()
            .and_then(|id| displayed.iter().position(|row| &row.id == id))
            // A replacement can remove the focused row. Keep Enter usable by
            // falling back to the nearest remaining index, including its page.
            .or_else(|| {
                preserve_focus.then(|| previous_focus.min(displayed.len().saturating_sub(1)))
            });
        if app.get_stream_action_open()
            && !displayed
                .iter()
                .any(|row| row.id == app.get_stream_action_id().as_str())
        {
            app.set_stream_action_open(false);
        }
        let (page, page_count, page_start, total, page_rows) = {
            let mut state = self.shared.lock().unwrap();
            let page_count = displayed.len().div_ceil(STREAM_PAGE_SIZE).max(1);
            if let Some(index) = focused_index {
                state.stream_page = index / STREAM_PAGE_SIZE;
            }
            state.stream_page = state.stream_page.min(page_count - 1);
            let page = state.stream_page;
            let start = page * STREAM_PAGE_SIZE;
            let end = (start + STREAM_PAGE_SIZE).min(displayed.len());
            let page_rows = displayed[start..end]
                .iter()
                .enumerate()
                .map(|(at, row)| {
                    let mut row = marks.row(start + at, row);
                    row.reveal_new = state.stream_revealed_ids.insert(row.id.to_string());
                    row
                })
                .collect::<Vec<_>>();
            let total = displayed.len();
            state.streams = displayed;
            state.stream_hint = None;
            (page, page_count, start, total, page_rows)
        };
        app.set_stream_page(page as i32);
        app.set_stream_page_count(page_count as i32);
        app.set_stream_page_start(page_start as i32);
        app.set_stream_total(total as i32);
        if let Some(index) = focused_index {
            app.set_detail_kb_s(index as i32);
        }
        let model = app.get_streams();
        let existing = model.as_any().downcast_ref::<VecModel<StreamRow>>();
        if let Some(model) = existing {
            update_stream_rows(model, &page_rows, app.get_stream_selector_open());
        } else {
            app.set_streams(Rc::new(VecModel::from(page_rows)).into());
        }
        app.set_streams_hint(SharedString::from(hint));
    }

    /// Move the visible stream list to an absolute (zero-based) page.
    pub(in crate::app) fn stream_page_picked(&self, page: usize) {
        if self.remote_pick_page(page) {
            return;
        }
        {
            let mut state = self.shared.lock().unwrap();
            state.stream_page = page;
        }
        self.apply_stream_filter_with_focus(false);
    }

    /// A filter pill was tapped (0 = All, else 1-based addon index).
    pub(in crate::app) fn stream_filter_picked(&self, index: usize) {
        if self.remote_pick_filter(index) {
            return;
        }
        {
            let mut state = self.shared.lock().unwrap();
            if index <= state.stream_addons.len() {
                state.stream_filter = index;
                state.stream_page = 0;
            } else {
                return;
            }
        }
        self.apply_stream_filter_with_focus(false);
        if let Some(app) = self.app() {
            app.set_stream_filter(index as i32);
            app.set_detail_kb_s(0);
        }
    }

    /// Clear the stream list and its addon-filter state (state + UI).
    pub(in crate::app) fn clear_streams(&self) {
        self.remote_disconnect();
        self.cancel_pending_for_navigation();
        {
            let mut state = self.shared.lock().unwrap();
            state.stream_generation = state.stream_generation.wrapping_add(1);
            state.stream_revealed_ids.clear();
            state.stream_owner_labels.clear();
            state.stream_owner_order.clear();
            state.stream_cached_owners.clear();
            state.streams.clear();
            state.stream_all.clear();
            state.stream_addons.clear();
            state.stream_pending.clear();
            state.stream_warnings.clear();
            state.stream_filter = 0;
            state.stream_page = 0;
        }
        if let Some(app) = self.app() {
            app.set_streams(Rc::new(VecModel::<StreamRow>::from(vec![])).into());
            app.set_stream_addons(Rc::new(VecModel::<SharedString>::from(vec![])).into());
            app.set_stream_loading(Rc::new(VecModel::<bool>::from(vec![])).into());
            app.global::<crate::DetailBridge>()
                .set_stream_addon_counts(Rc::new(VecModel::<i32>::from(vec![])).into());
            app.set_streams_searching(false);
            app.set_stream_filter(0);
            app.set_stream_page(0);
            app.set_stream_page_count(1);
            app.set_stream_page_start(0);
            app.set_stream_total(0);
            app.set_stream_action_open(false);
        }
        self.publish_stream_refresh_gate();
    }

    pub(in crate::app) fn stream_picked(&self, index: usize) {
        next_episode::cancel_play_now();
        {
            let state = self.shared.lock().unwrap();
            let owner = profiles::ProfileStore::capture();
            if state
                .streams
                .get(index)
                .is_none_or(|s| !s.source_allowed(&owner))
                || state
                    .modal_item
                    .as_ref()
                    .is_some_and(|m| !profile_policy::allows_title(&owner, &m.type_, &m.id))
            {
                return;
            }
        }
        if self.season_download_pick(index) {
            return;
        }
        if self.party_playback_guard().is_err() {
            self.party_retry_stream_pick(index);
            return;
        }
        let browser_url = {
            let state = self.shared.lock().unwrap();
            state.streams.get(index).and_then(|row| match &row.source {
                StreamSource::ExternalUrl(url) => Some(url.clone()),
                _ => None,
            })
        };
        if let Some(url) = browser_url {
            if self.party_active() {
                self.set_stream_hint(Some(StreamHint::Fixed(
                    "This stream requires the in-app player, which is unavailable.",
                )));
                return;
            }
            if self.last_time_replay_selected() {
                self.set_stream_hint(Some(StreamHint::Fixed(
                    "Ending replays require an in-app source.",
                )));
                return;
            }
            if self.shared.lock().unwrap().casting.selected {
                self.set_stream_hint(Some(StreamHint::Fixed(
                    "Browser links cannot be cast. Choose a direct media source.",
                )));
                return;
            }
            if detail_extras::web_url(&url).is_none() || crate::player::open_browser(&url).is_err()
            {
                self.set_stream_hint(Some(StreamHint::Fixed(
                    "Could not open this link in your browser.",
                )));
            }
            return;
        }
        if !self.last_time_replay_selected() && self.remote_stream_selected(index) {
            return;
        }
        let stream = {
            let state = self.shared.lock().unwrap();
            state.streams.get(index).cloned()
        };
        let stream = match stream {
            Some(s) => s,
            None => return,
        };
        if !stream.source.is_on_device()
            && !self
                .effective_stream_filter_rules()
                .accepts(&stream.card.filter_facts)
        {
            self.set_stream_hint(Some(StreamHint::Fixed(
                "This source no longer matches your stream rules.",
            )));
            return;
        }
        if !self
            .shared
            .lock()
            .unwrap()
            .remote_playback
            .can_play_locally()
        {
            return;
        }
        // Capture the chosen source before last-used promotion can reorder
        // pointer rows or later addon replies move the keyboard cursor.
        self.note_selected_playback_stream(&stream);
        if let Some(app) = self.app() {
            app.set_detail_kb_s(index as i32);
        }

        // A failed/unfinished download and an unsupported row are not choices
        // the user can use. Save the original resolver identity before it is
        // exchanged for a temporary playback URL.
        let usable = match &stream.source {
            StreamSource::Unsupported | StreamSource::ExternalUrl(_) => false,
            StreamSource::Downloaded { job_id, path } => {
                path.is_file()
                    && self
                        .downloads
                        .job(job_id)
                        .is_some_and(|job| job.phase == crate::download::DownloadPhase::Completed)
            }
            _ => true,
        };
        let recovering = self
            .shared
            .lock()
            .unwrap()
            .playback_tools
            .pending_retry
            .as_ref()
            .is_some_and(|retry| retry.context.automatic_source_selection);
        if usable
            && !recovering
            && let Some(identity) = &stream.choice_id
        {
            self.last_stream
                .remember(identity.clone(), nova_config::now_secs());
            if !stream.is_on_device() {
                let series_id = self
                    .shared
                    .lock()
                    .unwrap()
                    .modal_item
                    .as_ref()
                    .and_then(|item| stream_series_scope(&item.type_, &item.id));
                if let Some(series_id) = series_id {
                    self.last_stream.remember_series(
                        &series_id,
                        StreamPreference::from_row(&stream),
                        nova_config::now_secs(),
                    );
                }
            }
            // Publish the badge before playback, so this refresh cannot
            // overwrite a subsequent resolver/playback failure hint.
            self.apply_stream_filter();
        }

        self.shared.lock().unwrap().pending_subtitle_hints = if usable {
            stream.card.subtitle_hints.clone()
        } else {
            Vec::new()
        };
        match stream.source.clone() {
            StreamSource::Url(url) => {
                // Android can hand the URL to another video app; desktop
                // always uses the built-in player, including saved preferences.
                if nova_config::active_cache_settings().uses_external_player()
                    && !self.party_active()
                    && !self.recovery_source_selected()
                    && !self.last_time_replay_selected()
                {
                    self.begin_playback_request();
                    let _ = crate::player::open_external(&url);
                } else if !self.open_player(url.clone())
                    && (self.recovery_source_selected()
                        || (!self.party_active()
                            && !self.last_time_replay_selected()
                            && crate::player::open_external(&url).is_err()))
                {
                    self.set_stream_hint(Some(StreamHint::Fixed(
                        "This stream requires the in-app player, which is unavailable.",
                    )));
                }
            }
            StreamSource::UrlWithOptions {
                url,
                headers,
                subtitles,
            } => {
                // Keep source headers and subtitle tracks together in mpv.
                if !self.open_player_with_options(url, headers, subtitles) {
                    self.set_stream_hint(Some(StreamHint::Fixed(
                        "This stream requires the in-app player, which is unavailable.",
                    )));
                }
            }
            StreamSource::Torrent {
                info_hash,
                file_idx,
            } => {
                self.play_torrent(&stream.display, info_hash, file_idx);
            }
            StreamSource::Resolver {
                provider_url,
                token,
                settings_generation,
                addon_generation,
            } => {
                self.play_provider_resolver(
                    provider_url,
                    token,
                    settings_generation,
                    addon_generation,
                );
            }
            StreamSource::ExternalUrl(_) => {} // Handled before any playback effects above.
            StreamSource::Local { file_id } => {
                self.play_local_row(file_id);
            }
            StreamSource::Unsupported => {
                self.set_stream_hint(Some(StreamHint::Fixed(
                    "This stream cannot be played here.",
                )));
            }
            StreamSource::Downloaded { job_id, path } => {
                let job = self.downloads.job(&job_id);
                if job.is_some_and(|job| job.phase == crate::download::DownloadPhase::Completed)
                    && path.is_file()
                {
                    self.play_download(&job_id);
                } else {
                    self.set_stream_hint(Some(StreamHint::Fixed(
                        "This download is not complete yet.",
                    )));
                }
            }
        }
    }

    /// Set a one-off detail hint in semantic form so it can be rerendered after
    /// a language change. Stream-list-derived hints are set by
    /// `apply_stream_filter` instead.
    pub(in crate::app) fn set_stream_hint(&self, hint: Option<StreamHint>) {
        let rendered = hint.as_ref().map(StreamHint::render).unwrap_or_default();
        self.shared.lock().unwrap().stream_hint = hint;
        if let Some(app) = self.app() {
            app.set_streams_hint(SharedString::from(rendered));
        }
    }

    /// Refresh localized labels in an open detail modal while preserving its
    /// decoded artwork and current list delegates wherever the row shape is
    /// unchanged.
    pub(in crate::app) fn refresh_detail_language_text(&self) {
        self.refresh_watch_action();
        let Some(app) = self.app() else { return };
        if !app.get_modal_visible() {
            return;
        }

        let seasons = {
            let state = self.shared.lock().unwrap();
            let Some(modal) = state.modal_item.as_ref() else {
                return;
            };
            catalog_detail::seasons(&state, modal)
        };
        self.publish_catalog_detail_scope();
        app.set_season_names(
            Rc::new(VecModel::from(
                seasons
                    .iter()
                    .map(|&season| SharedString::from(season_label(season)))
                    .collect::<Vec<_>>(),
            ))
            .into(),
        );

        let season_cards = self.current_season_cards();
        let season_model = app.get_season_cards();
        if season_model.row_count() == season_cards.len() {
            for (index, fresh) in season_cards.into_iter().enumerate() {
                if let Some(mut current) = season_model.row_data(index)
                    && current.name != fresh.name
                {
                    current.name = fresh.name;
                    season_model.set_row_data(index, current);
                }
            }
        } else {
            app.set_season_cards(Rc::new(VecModel::from(season_cards)).into());
        }

        let (_, _, page_rows) = self.current_episode_page();
        let episode_model = app.get_episode_rows();
        if episode_model.row_count() == page_rows.len() {
            for (index, fresh) in page_rows.into_iter().enumerate() {
                if let Some(mut current) = episode_model.row_data(index) {
                    let changed = current.text != fresh.text
                        || current.details != fresh.details
                        || current.lines != fresh.lines
                        || current.date != fresh.date;
                    if changed {
                        current.text = fresh.text;
                        current.details = fresh.details;
                        current.lines = fresh.lines;
                        current.date = fresh.date;
                        episode_model.set_row_data(index, current);
                    }
                }
            }
        } else {
            self.apply_episode_rows();
        }

        let (one_off_hint, has_stream_model) = {
            let state = self.shared.lock().unwrap();
            (
                state.stream_hint.clone(),
                !state.stream_pending.is_empty()
                    || !state.stream_all.is_empty()
                    || !state.streams.is_empty(),
            )
        };
        if one_off_hint.is_some() || has_stream_model || !app.get_streams_hint().is_empty() {
            self.apply_stream_filter();
            if let Some(hint) = one_off_hint {
                self.set_stream_hint(Some(hint));
            }
        }
        if app.get_stream_action_open() {
            self.open_stream_action(app.get_stream_action_id().as_str());
        }
    }
}

/// Stable-sort addon stream rows into installed-addon order (unknown addons
/// last). Arrival order within an addon is preserved, so results appearing
/// addon-by-addon stay grouped as they stream in.
pub(super) fn sort_streams_by_addon(rows: &mut [StreamUi], addon_order: &[String]) {
    rows.sort_by_key(|s| {
        addon_order
            .iter()
            .position(|a| a == &s.addon)
            .unwrap_or(usize::MAX)
    });
}

fn sort_streams_by_owner(rows: &mut [StreamUi], owner_order: &[String]) {
    rows.sort_by_key(|row| {
        owner_order
            .iter()
            .position(|owner| owner == &row.owner_url)
            .unwrap_or(usize::MAX)
    });
}

/// Files on this device remain pinned first. Promote only the first matching remote row;
/// all other rows retain installed-owner order and each owner's own ranking.
pub(super) fn promote_last_stream(rows: &mut Vec<StreamUi>, identity: Option<&str>) {
    let Some(identity) = identity else { return };
    let Some(index) = rows
        .iter()
        .position(|row| !row.is_on_device() && row.choice_id.as_deref() == Some(identity))
    else {
        return;
    };
    let first_remote = rows
        .iter()
        .position(|row| !row.is_on_device())
        .unwrap_or(index);
    if index != first_remote {
        let row = rows.remove(index);
        rows.insert(first_remote, row);
    }
}

pub(super) fn refresh_stream_owner_order(state: &mut Shared) {
    let selected = state
        .stream_filter
        .checked_sub(1)
        .and_then(|i| state.stream_addons.get(i))
        .cloned();
    let installed: HashMap<String, usize> = state
        .installed
        .iter()
        .enumerate()
        .map(|(index, addon)| (addon.url.clone(), index))
        .collect();
    state
        .stream_owner_order
        .sort_by_key(|owner| installed.get(owner).copied().unwrap_or(usize::MAX));
    state.stream_addons.sort_by_key(|label| {
        if label == local_streams::PILL {
            return 0;
        }
        state
            .stream_owner_order
            .iter()
            .position(|owner| state.stream_owner_labels.get(owner) == Some(label))
            .map_or(usize::MAX, |at| at + 1)
    });
    state.stream_filter = selected
        .as_ref()
        .and_then(|selected| {
            state
                .stream_addons
                .iter()
                .position(|label| label == selected)
        })
        .map_or(0, |index| index + 1);
}

/// Full publications replace one transport's rows; labels are presentation,
/// so two addons with the same label must not erase each other's results.
pub(super) fn replace_stream_snapshot(
    rows: &mut Vec<StreamUi>,
    owner: &str,
    snapshot: Vec<StreamUi>,
) {
    rows.retain(|row| row.owner_url != owner);
    let mut ids = HashSet::new();
    rows.extend(
        snapshot
            .into_iter()
            .filter(|row| row.owner_url == owner && ids.insert(row.id.clone())),
    );
}

/// Whether the currently pushed stream-row model has the same shape as `rows`
/// (same length and same row ids in the same order). When true the rows can be
/// updated in place — preserving their Slint delegates and the Android
/// hold-to-open action-sheet timer — instead of replacing the whole model.
pub(crate) fn stream_rows_same_shape<M: Model<Data = StreamRow>>(
    existing: &M,
    rows: &[StreamRow],
) -> bool {
    existing.row_count() == rows.len()
        && rows.iter().enumerate().all(|(index, row)| {
            existing
                .row_data(index)
                .is_some_and(|previous| previous.id == row.id)
        })
}

/// Reconcile the bounded, 25-row page without resetting retained delegates.
/// Addon responses preserve existing relative order; inserting their new rows
/// must not restart earlier rows' entrance fades or Android hold timers.
/// `visible` rows that differ only in `reveal_new` stay as they are: a set row
/// is laid out again, and its delegate has already read that field.
pub(crate) fn update_stream_rows(model: &VecModel<StreamRow>, rows: &[StreamRow], visible: bool) {
    let same_shape = stream_rows_same_shape(model, rows);
    for (index, row) in rows.iter().enumerate() {
        if !same_shape {
            // Remove vanished rows at this slot before looking for a moved
            // identity. That keeps the remaining delegates intact on shrink.
            while model.row_data(index).is_some_and(|current| {
                current.id != row.id && !rows[index..].iter().any(|next| next.id == current.id)
            }) {
                model.remove(index);
            }
            if model
                .row_data(index)
                .is_none_or(|current| current.id != row.id)
            {
                if let Some(previous) = (index + 1..model.row_count())
                    .find(|&previous| model.row_data(previous).is_some_and(|old| old.id == row.id))
                {
                    model.remove(previous);
                }
                model.insert(index, row.clone());
                continue;
            }
        }
        let unchanged = model.row_data(index).is_some_and(|mut current| {
            if visible {
                current.reveal_new = row.reveal_new;
            }
            &current == row
        });
        if !unchanged {
            model.set_row_data(index, row.clone());
        }
    }
    while model.row_count() > rows.len() {
        model.remove(rows.len());
    }
}

/// What one stream list says about its rows. Only the rows of the shown page
/// are made for the screen (`row`); a list can have hundreds.
pub(super) struct StreamMarks {
    pub(super) last_used_index: Option<usize>,
    party_index: Option<usize>,
    recommended_index: Option<usize>,
    pub(super) preference: Option<streams::StreamPreference>,
    pub(super) original_language: Option<String>,
}

impl StreamMarks {
    pub(super) fn row(&self, index: usize, row: &StreamUi) -> StreamRow {
        let details = if matches!(row.source, StreamSource::ExternalUrl(_)) {
            text::tr("Open in browser").to_string()
        } else {
            row.download
                .as_ref()
                .map(DownloadCoordinator::status_text)
                .unwrap_or_default()
        };
        let lines =
            Bridge::estimate_stream_lines(&row.display) + if details.is_empty() { 0 } else { 1 };
        let own = matches!(row.source, StreamSource::Local { .. });
        let facts = if own {
            local_streams::row_facts(&row.card)
        } else {
            super::streams::stream_row_facts(&row.card)
        };
        let (audio, audio_dub, subs) = if own {
            // Its facts line already names the subtitle files.
            let card = local_streams::name_only(&row.card);
            stream_audio::row_chips(&stream_audio::row_audio(
                &card,
                self.original_language.as_deref(),
            ))
        } else {
            stream_audio::row_chips(&stream_audio::row_audio(
                &row.card,
                self.original_language.as_deref(),
            ))
        };
        let last_used = self.last_used_index == Some(index);
        let party_recommended = self.party_index == Some(index);
        // One badge per row, most specific first: a party pick or the
        // exact last-used row is not also labelled Recommended.
        let recommended = self.recommended_index == Some(index) && !party_recommended && !last_used;
        // The same facts that set the row's badge, most specific first.
        let reason = if party_recommended {
            text::tr("Your watch party picked this source")
        } else if last_used {
            text::tr("You played this last time")
        } else if let Some(preference) = self.preference.as_ref().filter(|_| recommended) {
            text::tr(preference.recommendation_reason(row))
        } else {
            ""
        };
        StreamRow {
            id: SharedString::from(&row.id),
            reveal_new: false,
            text: SharedString::from(&row.display),
            title: super::streams::breakable_release_title(&row.card.title).into(),
            metadata: SharedString::from(&row.card.metadata),
            description: SharedString::from(&row.card.description),
            size: SharedString::from(&row.card.size),
            details: SharedString::from(details),
            lines,
            is_download: row.download.is_some(),
            external_link: matches!(row.source, StreamSource::ExternalUrl(_)),
            last_used,
            party_recommended,
            recommended,
            reason: reason.into(),
            download_progress: row
                .download
                .as_ref()
                .map(DownloadCoordinator::progress_fraction)
                .unwrap_or(0.0),
            download_action: row
                .download
                .as_ref()
                .map(DownloadCoordinator::action_kind)
                .unwrap_or(0),
            quality: facts.quality.into(),
            addon: facts.addon.into(),
            meta: facts.meta.into(),
            extra: facts.extra.into(),
            downloadable: !row.is_on_device()
                && super::downloads::stream_source_downloadable(&row.source),
            audio: audio.into(),
            audio_dub,
            subs: subs.into(),
        }
    }
}
