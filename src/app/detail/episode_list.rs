//! The episode list: seasons, pages and rows.
use super::*;

impl Bridge {
    /// Main thread: switch the modal to the season/episode picker.
    /// Build the episode-row model for the modal item's currently selected
    /// season, filling decoded thumbnails from the process-wide poster cache.
    /// Parse an ISO 8601 date string and return a human-friendly date.
    /// When `relative` is true, returns relative strings ("3 days ago");
    /// when false, always returns an absolute date ("Mar 15, 2024").
    pub(in crate::app) fn format_human_date(iso: &str, relative: bool) -> Option<String> {
        let (year, month, day) = iso_date(iso)?;

        let abs = || text::absolute_date(day as u32, month as u32, year);

        if !relative {
            return Some(abs());
        }

        let days = iso_days(iso)?;

        // Relative labels follow the device's civil day (as the Calendar
        // does); release-availability checks keep the UTC `today_days`.
        let today = calendar::calendar_today_days();

        // Relative wording (plural forms included) is language-specific —
        // see `text::relative_days`.
        Some(text::relative_days(today - days))
    }

    /// Grid-card synopsis: the episode overview truncated to `max_chars` at
    /// a word boundary (empty when the addon sent no overview). Grid cards
    /// already show the release date on its own line, so the date is left
    /// out here.
    pub(in crate::app) fn truncate_synopsis(text: &str, max_chars: usize) -> String {
        // Collapse all interior whitespace (newlines, tabs, runs of
        // spaces): addon overviews often contain paragraph breaks, and a
        // grid card reserves a preferred height per explicit line break
        // even when it paints a single elided line — leaving tall blank
        // areas on those cards.
        let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.chars().count() <= max_chars {
            return collapsed;
        }
        let cut: String = collapsed.chars().take(max_chars).collect();
        match cut.rfind([' ', '\n', '\t']) {
            Some(i) => format!("{}…", cut[..i].trim_end()),
            None => format!("{cut}…"),
        }
    }

    /// Bound the episode overview before the UI wraps and elides it inside
    /// the card's two-line synopsis viewport. Resume progress is not added:
    /// the card's meta line ("· 62%") and progress rail already carry it.
    pub(in crate::app) fn episode_details(overview: Option<&str>) -> String {
        const EPISODE_SYNOPSIS_CHARS: usize = 150;
        overview
            .map(|o| Self::truncate_synopsis(o, EPISODE_SYNOPSIS_CHARS))
            .unwrap_or_default()
    }

    /// Whether a series is finished, from the meta `status` field
    /// (Cinemeta sends "Ended"/"Continuing"; other addons vary).
    /// Unknown or missing status counts as unfinished: a refresh run
    /// is cheap, while treating an ongoing show as ended would serve
    /// stale episode data and posters indefinitely.
    pub(in crate::app) fn series_finished(status: Option<&str>) -> bool {
        status.is_some_and(|s| s.eq_ignore_ascii_case("ended"))
    }

    /// Watched/progress pair for one episode, shared by row rendering and
    /// thumbnail queueing so both agree on what "started" means.
    pub(in crate::app) fn episode_watch_state(
        map: &HashMap<String, EpisodeProgress>,
        series_id: &str,
        episode_id: &str,
    ) -> (bool, f32) {
        match map.get(&progress_map_key(series_id, episode_id)) {
            Some(p) if p.watched => (
                true,
                // A manual watched mark has no playback position. Keep its
                // checkmark without inventing a completed playback rail.
                if p.position_secs > 0.0 { 1.0 } else { 0.0 },
            ),
            Some(p) => (false, progress_fraction(p.position_secs, p.duration_secs)),
            None => (false, 0.0),
        }
    }

    /// Whether an episode row may show its thumbnail under the
    /// `show_unwatched_thumbs` setting: hidden only for fresh episodes with
    /// no watch flag and no playback position.
    pub(in crate::app) fn episode_thumb_visible(
        show_unwatched: bool,
        watched: bool,
        progress: f32,
    ) -> bool {
        show_unwatched || watched || progress > 0.0
    }

    pub(in crate::app) fn current_episode_page(&self) -> (usize, usize, Vec<EpisodeRow>) {
        self.episode_page_rows(None)
    }

    /// The first cards of the season `offset` steps from the current one,
    /// for the pages beside a season swipe: unfiltered, from its first page,
    /// bounded to one screenful. Empty when there is no season that way.
    pub(in crate::app) fn neighbour_season_rows(&self, offset: isize) -> Vec<EpisodeRow> {
        self.episode_page_rows(Some(offset)).2
    }

    fn episode_page_rows(&self, offset: Option<isize>) -> (usize, usize, Vec<EpisodeRow>) {
        /// Enough cards to fill a tall screen at the widest grid.
        const NEIGHBOUR_ROWS: usize = 12;
        struct RowSeed {
            progress_excluded: bool,
            id: SharedString,
            artwork_identity: SharedString,
            text: SharedString,
            details: String,
            thumb_url: Option<String>,
            show_thumb: bool,
            watched: bool,
            progress: f32,
            ep_no: SharedString,
            date: SharedString,
            runtime: SharedString,
        }
        let (total, page, seeds) = {
            let state = self.shared.lock().unwrap();
            let Some(m) = state.modal_item.as_ref() else {
                return (0, 0, Vec::new());
            };
            let visible_seasons = catalog_detail::seasons(&state, m);
            if visible_seasons.is_empty() {
                return (0, 0, Vec::new());
            }
            let date_relative = state.cache_settings.date_relative;
            let show_unwatched = state.cache_settings.show_unwatched_thumbs;
            let progress_policy = state.cache_settings.progress_policy(&m.id);
            let current = m.season_index.min(visible_seasons.len() - 1);
            let season = match offset {
                None => visible_seasons[current],
                Some(d) => match current
                    .checked_add_signed(d)
                    .and_then(|i| visible_seasons.get(i))
                {
                    Some(season) => *season,
                    None => return (0, 0, Vec::new()),
                },
            };
            // The card filter box narrows the same season list the picker
            // shows (episode_picked resolves through this same filter).
            // Swipes are off while it is open, so neighbours never use it.
            let filter = if offset.is_some() {
                String::new()
            } else {
                self.app()
                    .map(|a| a.get_episode_filter().to_string())
                    .unwrap_or_default()
            };
            let episodes: Vec<_> = catalog_detail::episodes(&state, m, season)
                .into_iter()
                .filter(|v| spoiler::matches_filter(&state, m, v, &filter))
                .collect();
            let total = episodes.len();
            let page = if offset.is_some() {
                0
            } else {
                m.episode_page.min(page_count(total).saturating_sub(1))
            };
            // Do not construct images or display strings for other pages.
            let seeds: Vec<RowSeed> = episodes
                .into_iter()
                .skip(page * EPISODE_PAGE_SIZE)
                .take(if offset.is_some() {
                    NEIGHBOUR_ROWS
                } else {
                    EPISODE_PAGE_SIZE
                })
                .map(|v| {
                    let (watched, progress) =
                        Self::episode_watch_state(&state.progress, &m.id, &v.id);
                    let protected = spoiler::hidden(&state, &m.type_, &m.id, &v.id);
                    let label = if protected {
                        episode_se_label(v)
                    } else {
                        episode_row_label(v)
                    };
                    // No checkmark prefix: watched state already shows on the
                    // artwork disc overlay.
                    let text = SharedString::from(label);
                    // The artwork card keeps release metadata separate from
                    // its two-line synopsis. Bound the supplied overview before
                    // Slint elides it at the current card width.
                    let details = Self::episode_details(if protected {
                        None
                    } else {
                        v.overview.as_deref()
                    });
                    let date = v
                        .released
                        .as_deref()
                        .and_then(|d| {
                            Self::format_human_date(d, date_relative)
                                .or_else(|| Some(d.trim().to_string()))
                        })
                        .unwrap_or_default();
                    let show_thumb = !protected
                        && Self::episode_thumb_visible(show_unwatched, watched, progress);
                    RowSeed {
                        progress_excluded: !progress_policy.includes(&v.id, v.season),
                        id: v.id.as_str().into(),
                        artwork_identity: detail_artwork_identity(
                            m,
                            "episode",
                            &v.id,
                            show_thumb.then_some(v.thumbnail.as_deref()).flatten(),
                        )
                        .into(),
                        text,
                        details,
                        thumb_url: v.thumbnail.clone(),
                        show_thumb,
                        watched,
                        progress,
                        ep_no: SharedString::from(episode_badge(v)),
                        date: SharedString::from(date),
                        // The SDK's optional Video runtime is preserved in
                        // Video.extra; never substitute a series-wide average.
                        runtime: SharedString::from(
                            v.extra
                                .get("runtime")
                                .and_then(serde_json::Value::as_str)
                                .map(str::trim)
                                .unwrap_or_default(),
                        ),
                    }
                })
                .collect();
            (total, page, seeds)
        };
        let rows = seeds
            .into_iter()
            .map(|seed| {
                let reserved_lines = Self::estimate_stream_lines(&seed.text)
                    + if seed.details.is_empty() {
                        0
                    } else {
                        Self::estimate_stream_lines(&seed.details)
                    };
                let lines = reserved_lines.max(1);
                // Episode rows use the configured thumbnail recipe, matching
                // the pump's cache key even when Original is selected.
                // Hidden by the `show_unwatched_thumbs` setting for fresh
                // episodes (placeholder instead).
                let (thumb, has_thumb) = if !seed.show_thumb {
                    (Image::default(), false)
                } else {
                    match &seed.thumb_url {
                        Some(url) => {
                            match decoded_cache_get(&image_cache_key(
                                url,
                                ImageUse::EpisodeThumbnail,
                            )) {
                                Some(buf) => (Image::from_rgba8(buf), true),
                                None => (Image::default(), false),
                            }
                        }
                        None => (Image::default(), false),
                    }
                };
                EpisodeRow {
                    progress_excluded: seed.progress_excluded,
                    id: seed.id,
                    displayed_artwork_identity: if has_thumb {
                        seed.artwork_identity.clone()
                    } else {
                        SharedString::default()
                    },
                    artwork_identity: seed.artwork_identity,
                    text: seed.text,
                    details: SharedString::from(&seed.details),
                    lines,
                    thumb,
                    has_thumb,
                    watched: seed.watched,
                    progress: seed.progress,
                    ep_no: seed.ep_no,
                    date: seed.date,
                    runtime: seed.runtime,
                }
            })
            .collect();
        (total, page, rows)
    }

    /// Render the current filtered page, preserving correctly identified live
    /// images even when their pixels have been evicted from the shared cache.
    pub(in crate::app) fn apply_episode_rows(&self) {
        self.refresh_progress_scope_ui();
        self.refresh_catalog_detail_season_names();
        let Some(app) = self.app() else {
            return;
        };
        self.refresh_watch_action();
        self.refresh_home_watch_action();
        let (total, page, mut rows) = self.current_episode_page();
        if let Some(m) = self.shared.lock().unwrap().modal_item.as_mut() {
            m.episode_page = page;
        }
        let old = app.get_episode_rows();
        for row in &mut rows {
            if let Some(previous) = old.iter().find(|previous| previous.id == row.id) {
                retain_episode_row_artwork(row, &previous);
            }
        }
        let start = page * EPISODE_PAGE_SIZE;
        app.set_episode_rows(Rc::new(VecModel::from(rows)).into());
        app.set_episode_page(page as i32);
        app.set_episode_page_count(page_count(total) as i32);
        app.set_episode_page_start(start as i32);
        app.set_episode_total(total as i32);
        app.set_episode_rows_prev(Rc::new(VecModel::from(self.neighbour_season_rows(-1))).into());
        app.set_episode_rows_next(Rc::new(VecModel::from(self.neighbour_season_rows(1))).into());
        // Late detail enrichment can supply the mappings needed by an open
        // move review. Recompute its counts instead of leaving an initial 0.
        if app.get_library_duplicates_open() && app.get_library_duplicate_selection() >= 0 {
            self.library_duplicate_action(app.get_library_duplicate_selection());
        }
    }

    /// Repaint a manual progress edit without rebuilding delegates, reading
    /// offscreen metadata or queuing artwork. Visible rows are bounded by the
    /// episode pager; season fractions need only one pass through modal videos.
    pub(in crate::app) fn refresh_detail_progress_ui(&self) {
        let Some(app) = self.app() else { return };
        let episodes = app.get_episode_rows();
        let seasons = app.get_season_cards();
        let (episode_updates, season_updates, completed) = {
            let state = self.shared.lock().unwrap();
            let Some(modal) = state.modal_item.as_ref() else {
                return;
            };
            let videos: HashMap<_, _> = modal
                .videos
                .iter()
                .map(|video| (video.id.as_str(), video))
                .collect();
            let mut episode_updates = Vec::new();
            for (index, mut row) in episodes.iter().enumerate() {
                let Some(video) = videos.get(row.id.as_str()) else {
                    continue;
                };
                let old = row.clone();
                let (watched, progress) =
                    Self::episode_watch_state(&state.progress, &modal.id, &video.id);
                row.watched = watched;
                row.progress = progress;
                let protected = spoiler::hidden(&state, &modal.type_, &modal.id, &video.id);
                row.text = if protected {
                    episode_se_label(video)
                } else {
                    episode_row_label(video)
                }
                .into();
                row.details = Self::episode_details(if protected {
                    None
                } else {
                    video.overview.as_deref()
                })
                .into();
                row.lines = (Self::estimate_stream_lines(&row.text)
                    + if row.details.is_empty() {
                        0
                    } else {
                        Self::estimate_stream_lines(&row.details)
                    })
                .max(1);
                let visible = !protected
                    && Self::episode_thumb_visible(
                        state.cache_settings.show_unwatched_thumbs,
                        watched,
                        progress,
                    );
                row.artwork_identity = detail_artwork_identity(
                    modal,
                    "episode",
                    &video.id,
                    visible.then_some(video.thumbnail.as_deref()).flatten(),
                )
                .into();
                if !visible || row.artwork_identity.is_empty() {
                    row.thumb = Image::default();
                    row.has_thumb = false;
                    row.displayed_artwork_identity = SharedString::default();
                } else if !row.has_thumb || row.displayed_artwork_identity != row.artwork_identity {
                    // Only the decoded memory LRU is consulted. A newly visible
                    // uncached thumbnail remains the existing placeholder.
                    let pixels = video.thumbnail.as_deref().and_then(|url| {
                        decoded_cache_get(&image_cache_key(url, ImageUse::EpisodeThumbnail))
                    });
                    row.has_thumb = pixels.is_some();
                    row.thumb = pixels.map(Image::from_rgba8).unwrap_or_default();
                    row.displayed_artwork_identity = if row.has_thumb {
                        row.artwork_identity.clone()
                    } else {
                        SharedString::default()
                    };
                }
                if old.text != row.text
                    || old.watched != row.watched
                    || old.progress != row.progress
                    || old.details != row.details
                    || old.lines != row.lines
                    || old.artwork_identity != row.artwork_identity
                    || old.displayed_artwork_identity != row.displayed_artwork_identity
                    || old.has_thumb != row.has_thumb
                    || old.thumb != row.thumb
                {
                    episode_updates.push((index, row));
                }
            }
            let mut fractions: HashMap<u32, (usize, usize)> = HashMap::new();
            let visible_videos = catalog_detail::visible_native_videos(&state, modal);
            let virtual_season = state
                .catalog_detail
                .active()
                .then(|| catalog_detail::seasons(&state, modal).first().copied())
                .flatten();
            for video in visible_videos.iter() {
                let Some(season) = virtual_season.or(video.season) else {
                    continue;
                };
                let tally = fractions.entry(season).or_default();
                tally.0 += 1;
                tally.1 += usize::from(
                    state
                        .progress
                        .get(&progress_map_key(&modal.id, &video.id))
                        .is_some_and(|progress| progress.watched),
                );
            }
            let mut season_updates = Vec::new();
            for (index, mut row) in seasons.iter().enumerate() {
                let (total, watched) = row
                    .id
                    .parse::<u32>()
                    .ok()
                    .and_then(|season| fractions.get(&season).copied())
                    .unwrap_or_default();
                let complete = total > 0 && watched == total;
                let fraction = if total > 0 {
                    watched as f32 / total as f32
                } else {
                    0.0
                };
                if row.watched != complete || row.progress != fraction {
                    row.watched = complete;
                    row.progress = fraction;
                    season_updates.push((index, row));
                }
            }
            let completed = library_title_completed(
                &modal.type_,
                &modal.id,
                &modal.videos,
                &state.progress,
                today_days(),
            );
            (episode_updates, season_updates, completed)
        };
        // Model notifications may evaluate bindings; release Shared first.
        for (index, row) in episode_updates {
            episodes.set_row_data(index, row);
        }
        for (index, row) in season_updates {
            seasons.set_row_data(index, row);
        }
        app.set_detail_library_watched(completed);
        // Activity metadata is prepared off-thread. Hide the stale Wait/Resume
        // action until the current projection publishes its replacement.
        app.set_detail_library_activity_action(0);
        self.refresh_watch_action_label();
    }

    /// Main thread: the Episodes tab pager moved to `page` (absolute; clamped
    /// here). Rebuilds the page's rows and queues its thumbnails.
    pub(in crate::app) fn episode_page_picked(&self, page: i32) {
        self.cancel_watch_now();
        let total = {
            let state = self.shared.lock().unwrap();
            state.modal_item.as_ref().map_or(0, |m| {
                let filter = self
                    .app()
                    .map(|a| a.get_episode_filter().to_string())
                    .unwrap_or_default();
                catalog_detail::seasons(&state, m)
                    .get(m.season_index)
                    .map_or(0, |&season| {
                        catalog_detail::episodes(&state, m, season)
                            .into_iter()
                            .filter(|v| spoiler::matches_filter(&state, m, v, &filter))
                            .count()
                    })
            })
        };
        let pages = page_count(total) as i32;
        let page = page.clamp(0, pages.saturating_sub(1));
        let moved = {
            let mut state = self.shared.lock().unwrap();
            match state.modal_item.as_mut() {
                Some(m) if m.episode_page != page as usize => {
                    m.episode_page = page as usize;
                    true
                }
                _ => false,
            }
        };
        if !moved {
            return;
        }
        // A new page starts at its first card.
        if let Some(app) = self.app() {
            app.set_detail_kb_ep(0);
        }
        self.refresh_episode_rows();
    }

    /// Point the Episodes tab at the page holding `index` (a global filtered
    /// index) and return that index's position inside the page. Rebuilds the
    /// rows when the page moved — Home's resume row can pick an episode from
    /// another page.
    pub(super) fn episode_page_for_index(&self, index: usize) -> usize {
        let page = index / EPISODE_PAGE_SIZE;
        let moved = {
            let mut state = self.shared.lock().unwrap();
            match state.modal_item.as_mut() {
                Some(m) if m.episode_page != page => {
                    m.episode_page = page;
                    true
                }
                _ => false,
            }
        };
        if moved {
            self.refresh_episode_rows();
        }
        index % EPISODE_PAGE_SIZE
    }

    /// Back to the first page (season or episode filter changed).
    pub(super) fn reset_episode_page(&self) {
        if let Some(m) = self.shared.lock().unwrap().modal_item.as_mut() {
            m.episode_page = 0;
        }
    }

    /// (Re)build + push the episode rows for the current season and queue
    /// thumbnail downloads. Big seasons construct only this page's rows, and
    /// episode/season requests share the capped download pool.
    pub(in crate::app) fn refresh_episode_rows(&self) {
        // Cancel queued downloads that belonged to a previous list.
        let cancelled: Vec<_> = EPISODE_QUEUE.lock().unwrap().drain(..).collect();
        for job in cancelled {
            Self::release_episode_thumb_job(&job);
        }
        self.apply_episode_rows();
        self.queue_episode_thumbnails();
        // Rebuilding an episode page also cancels queued season-card jobs.
        // Requeue missing picker images after the visible episode work.
        self.dispatch_season_thumbs();
    }

    /// Season picker cards for the open modal, in `seasons` order. Artwork
    /// reads from the same sized decode-cache tier as the episode
    /// thumbnails, so cards and episode rows share pixels with no duplicate
    /// downloads. Unlike episode rows the art always shows (it decorates
    /// the picker like the show backdrop, regardless of watch state).
    pub(in crate::app) fn current_season_cards(&self) -> Vec<SeasonCard> {
        let state = self.shared.lock().unwrap();
        let Some(m) = state.modal_item.as_ref() else {
            return Vec::new();
        };
        catalog_detail::seasons(&state, m)
            .iter()
            .map(|&s| {
                let url = catalog_detail::season_artwork(&state, m, s);
                let artwork_identity =
                    detail_artwork_identity(m, "season", &s.to_string(), url.as_deref());
                let (thumb, has_thumb) = match url.as_deref().and_then(|url| {
                    decoded_cache_get(&image_cache_key(url, ImageUse::EpisodeThumbnail))
                }) {
                    Some(buf) => (Image::from_rgba8(buf), true),
                    None => (Image::default(), false),
                };
                // Watched fraction from the progress map (manual toggles and
                // playback both land here). Every known episode counts,
                // including unaired ones: a season with episodes still to
                // come never reads fully watched.
                let eps = catalog_detail::episodes(&state, m, s);
                let total = eps.len();
                let watched_n = eps
                    .iter()
                    .filter(|v| {
                        state
                            .progress
                            .get(&progress_map_key(&m.id, &v.id))
                            .is_some_and(|p| p.watched)
                    })
                    .count();
                SeasonCard {
                    progress_excluded: state
                        .cache_settings
                        .progress_policy(&m.id)
                        .title
                        .excluded_seasons
                        .contains(&s),
                    id: s.to_string().into(),
                    displayed_artwork_identity: if has_thumb {
                        artwork_identity.as_str().into()
                    } else {
                        SharedString::default()
                    },
                    artwork_identity: artwork_identity.into(),
                    name: SharedString::from(season_label(s)),
                    thumb,
                    has_thumb,
                    watched: total > 0 && watched_n == total,
                    progress: if total > 0 {
                        watched_n as f32 / total as f32
                    } else {
                        0.0
                    },
                    watched_count: watched_n as i32,
                    episode_count: total as i32,
                }
            })
            .collect()
    }

    /// Push the current season cards to the UI (empty without an open modal).
    pub(in crate::app) fn apply_season_cards(&self) {
        if let Some(app) = self.app() {
            let mut rows = self.current_season_cards();
            let old = app.get_season_cards();
            for row in &mut rows {
                if let Some(previous) = old.iter().find(|previous| previous.id == row.id) {
                    retain_season_artwork(row, &previous);
                }
            }
            app.set_season_cards(Rc::new(VecModel::from(rows)).into());
        }
    }

    pub(in crate::app) fn show_episode_picker(&self, id: String, videos: Vec<Video>) {
        self.observe_catalog_detail_inventory(&id, &videos);
        let seasons = ordered_seasons(&videos);
        if seasons.is_empty() && !self.shared.lock().unwrap().catalog_detail.active() {
            self.refresh_watch_action();
            self.resolve_watch_now();
            self.start_stream_search(id);
            return;
        }
        let (first_population, previous_season) = {
            let mut state = self.shared.lock().unwrap();
            let m = match state.modal_item.as_mut() {
                Some(m) if m.id == id => m,
                _ => return,
            };
            let first_population = m.seasons.is_empty();
            let previous_season = m.seasons.get(m.season_index).copied();
            m.videos = videos;
            m.seasons = seasons;
            if first_population {
                state.detail_opening_season = Some(m.open_token.clone());
            }
            (first_population, previous_season)
        };
        // History aliases are reconciled when metadata/history changes, by
        // the guarded progress worker. A cached opening only reads this title.
        let (season_names, season_idx) = {
            let mut state = self.shared.lock().unwrap();
            let m = state.modal_item.as_ref().unwrap();
            let season = if first_population && !state.catalog_detail.active() {
                up_next_episode(&state, m)
                    .and_then(|video| video.season)
                    .or_else(|| last_watched_episode(&state, m).and_then(|video| video.season))
                    .or_else(|| state.detail_snapshots.get(&id).and_then(|s| s.season))
            } else {
                previous_season
            };
            let scoped = state.catalog_detail.active();
            let m = state.modal_item.as_mut().unwrap();
            m.season_index = season
                .filter(|_| !scoped)
                .and_then(|season| m.seasons.iter().position(|&s| s == season))
                .unwrap_or(0);
            if first_population {
                // Opening selects only the season; playback-return handles
                // selecting a page/episode and requesting a scroll separately.
                m.episode_page = 0;
            }
            let names = m
                .seasons
                .iter()
                .map(|&s| SharedString::from(season_label(s)))
                .collect::<Vec<_>>();
            (names, m.season_index)
        };
        if let Some(app) = self.app() {
            app.set_modal_episodes(true);
            app.set_detail_deep_stream(false);
            self.apply_stream_episode_context(&app, None);
            app.set_season_names(Rc::new(VecModel::from(season_names)).into());
            app.set_season_combo_idx(season_idx as i32);
            self.clear_streams();
            self.set_stream_hint(None);
            // The tab was chosen before mounting. A late response must not
            // overwrite an Overview choice made while episodes were loading.
        }
        self.apply_season_cards();
        self.dispatch_season_thumbs();
        self.refresh_episode_rows();
        // Cached metadata can satisfy Watch Now before the refresh answers.
        self.resolve_watch_now();
    }

    /// Reapply an opening's history anchor only while navigation is untouched.
    pub(in crate::app) fn restore_opening_season_after_projection(&self) {
        let index = {
            let mut state = self.shared.lock().unwrap();
            let Some(token) = state.detail_opening_season.take() else {
                return;
            };
            let Some(modal) = state.modal_item.as_ref() else {
                return;
            };
            if !Arc::ptr_eq(&token, &modal.open_token) || state.catalog_detail.active() {
                return;
            }
            let season = last_watched_episode(&state, modal).and_then(|video| video.season);
            let index = season.and_then(|season| modal.seasons.iter().position(|s| *s == season));
            let Some(index) = index.filter(|index| *index != modal.season_index) else {
                return;
            };
            let modal = state.modal_item.as_mut().unwrap();
            modal.season_index = index;
            modal.episode_page = 0;
            index
        };
        if let Some(app) = self.app() {
            app.set_season_combo_idx(index as i32);
            app.set_detail_kb_ep(0);
        }
        self.refresh_episode_rows();
    }

    /// Main thread: switch the episode list to another season.
    pub(in crate::app) fn season_picked(&self, index: usize) {
        self.cancel_season_download();
        self.cancel_watch_now();
        self.reset_episode_page();
        let idx = {
            let mut state = self.shared.lock().unwrap();
            let Some(modal) = state.modal_item.as_ref() else {
                return;
            };
            let total = catalog_detail::seasons(&state, modal).len();
            if total == 0 {
                return;
            }
            let m = state.modal_item.as_mut().unwrap();
            m.season_index = index.min(total - 1);
            m.season_index
        };
        if let Some(app) = self.app() {
            // The season grid highlight follows this (the old dropdown
            // held its own visual selection; the grid is property-driven).
            app.set_season_combo_idx(idx as i32);
            app.set_detail_kb_ci(0);
            app.set_detail_kb_ep(0);
        }
        self.refresh_episode_rows();
    }

    /// Resolve a displayed (filter-narrowed) episode row index to
    /// `(series_id, episode_id, ordered episode ids of the season)`.
    /// Uses the same season + filter as `current_episode_page`, so menu
    /// actions and the quick-toggle always hit the card the user touched.
    pub(in crate::app) fn resolve_filtered_episode(
        &self,
        index: usize,
    ) -> Option<(String, String, Vec<String>)> {
        let state = self.shared.lock().unwrap();
        let m = state.modal_item.as_ref()?;
        let visible_seasons = catalog_detail::seasons(&state, m);
        let season =
            *visible_seasons.get(m.season_index.min(visible_seasons.len().saturating_sub(1)))?;
        let filter = self
            .app()
            .map(|a| a.get_episode_filter().to_string())
            .unwrap_or_default();
        let season_eps = catalog_detail::episodes(&state, m, season);
        let ordered: Vec<String> = season_eps.iter().map(|v| v.id.clone()).collect();
        let video = *season_eps
            .iter()
            .filter(|v| spoiler::matches_filter(&state, m, v, &filter))
            .nth(index)?;
        Some((m.id.clone(), video.id.clone(), ordered))
    }
}

// Include the opening token: reopening the same ID must not accept a delayed
// reply from the previous modal, even when its artwork URL is unchanged.
pub(in crate::app) fn detail_artwork_identity(
    modal: &ModalItem,
    kind: &str,
    id: &str,
    url: Option<&str>,
) -> String {
    let Some(url) = url.filter(|url| !url.trim().is_empty()) else {
        return String::new();
    };
    serde_json::to_string(&(
        Arc::as_ptr(&modal.open_token) as usize,
        &modal.type_,
        &modal.id,
        kind,
        id,
        image_cache_key(url, ImageUse::EpisodeThumbnail),
    ))
    .expect("artwork identity")
}

fn retain_episode_row_artwork(row: &mut EpisodeRow, old: &EpisodeRow) {
    if !row.has_thumb
        && !row.artwork_identity.is_empty()
        && row.id == old.id
        && row.artwork_identity == old.displayed_artwork_identity
        && old.has_thumb
    {
        row.thumb = old.thumb.clone();
        row.has_thumb = true;
        row.displayed_artwork_identity = old.displayed_artwork_identity.clone();
    }
}

fn retain_season_artwork(row: &mut SeasonCard, old: &SeasonCard) {
    if !row.has_thumb
        && !row.artwork_identity.is_empty()
        && row.id == old.id
        && row.artwork_identity == old.displayed_artwork_identity
        && old.has_thumb
    {
        row.thumb = old.thumb.clone();
        row.has_thumb = true;
        row.displayed_artwork_identity = old.displayed_artwork_identity.clone();
    }
}
