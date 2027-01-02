//! Download actions and rows in the window.
use super::*;

/// Whether a stream can be saved for offline playback (the row's download
/// button and the action menu's Download entry).
pub(in crate::app) fn stream_source_downloadable(source: &StreamSource) -> bool {
    match source {
        StreamSource::Url(url) => crate::download::validate_download_url(url).is_ok(),
        StreamSource::UrlWithOptions { url, .. } => {
            crate::download::validate_download_url(url).is_ok()
        }
        StreamSource::Torrent { .. } | StreamSource::Resolver { .. } => true,
        StreamSource::Unsupported
        | StreamSource::ExternalUrl(_)
        | StreamSource::Downloaded { .. }
        | StreamSource::Local { .. } => false,
    }
}

impl Bridge {
    pub(in crate::app) fn open_stream_action(&self, stream_id: &str) {
        let Some(app) = self.app() else { return };
        let stream = self
            .shared
            .lock()
            .unwrap()
            .streams
            .iter()
            .find(|stream| stream.id == stream_id)
            .cloned();
        let Some(stream) = stream else { return };
        if self.shared.lock().unwrap().season_download.is_some() {
            app.set_stream_action_id(stream.id.clone().into());
            app.set_stream_action_title(text::tr("Select a stream for download").into());
            app.set_stream_action_items(
                Rc::new(VecModel::from(vec![SheetItem {
                    label: text::tr("Select stream").into(),
                    enabled: !stream.is_on_device(),
                }]))
                .into(),
            );
            set_stream_action_rows(&app, &[STREAM_ICON_DOWNLOAD], &[]);
            app.set_stream_action_open(true);
            return;
        }
        // Icons and destructive flags ride alongside the items for the popup
        // menu's rows.
        let mut icons: Vec<&'static str> = Vec::new();
        let mut danger: Vec<bool> = Vec::new();
        let (title, items) = match &stream.download {
            Some(job) => {
                let mut items = vec![SheetItem {
                    label: SharedString::from(DownloadCoordinator::action_label(job)),
                    enabled: true,
                }];
                icons.push(match job.phase {
                    DownloadPhase::Queued
                    | DownloadPhase::Resolving
                    | DownloadPhase::Downloading => STREAM_ICON_PAUSE,
                    DownloadPhase::Failed => STREAM_ICON_RETRY,
                    DownloadPhase::Paused | DownloadPhase::Completed => STREAM_ICON_PLAY,
                });
                if job.phase == DownloadPhase::Failed {
                    items.push(SheetItem {
                        label: text::tr("Choose another stream").into(),
                        enabled: true,
                    });
                    icons.push(STREAM_ICON_SWAP);
                }
                items.push(SheetItem {
                    label: SharedString::from(text::tr("Remove download")),
                    enabled: true,
                });
                danger.resize(icons.len(), false);
                icons.push(STREAM_ICON_REMOVE);
                danger.push(true);
                if job.phase == DownloadPhase::Completed {
                    icons.push(STREAM_ICON_PIN);
                    items.push(SheetItem {
                        label: text::tr(if job.offline.pinned {
                            "Unpin downloaded file"
                        } else {
                            "Keep downloaded file"
                        })
                        .into(),
                        enabled: true,
                    });
                }
                (
                    SharedString::from(format!("{} · {}", first_line(&job.display), job.addon)),
                    items,
                )
            }
            None if matches!(stream.source, StreamSource::Local { .. }) => {
                let mut items = vec![SheetItem {
                    label: text::tr("Play stream").into(),
                    enabled: true,
                }];
                icons.push(STREAM_ICON_PLAY);
                for label in self.local_row_actions() {
                    items.push(SheetItem {
                        label: text::tr(label).into(),
                        enabled: true,
                    });
                    icons.push(local_streams::action_icon(label));
                }
                (first_line(&stream.display).into(), items)
            }
            None => {
                let downloadable = stream_source_downloadable(&stream.source);
                let external = matches!(stream.source, StreamSource::ExternalUrl(_));
                let mut items = vec![SheetItem {
                    label: SharedString::from(text::tr(if external {
                        "Open in browser"
                    } else {
                        "Play stream"
                    })),
                    enabled: true,
                }];
                icons.push(if external {
                    STREAM_ICON_EXTERNAL
                } else {
                    STREAM_ICON_PLAY
                });
                if downloadable {
                    items.push(SheetItem {
                        label: SharedString::from(text::tr("Download")),
                        enabled: true,
                    });
                    icons.push(STREAM_ICON_DOWNLOAD);
                    let owner = profiles::ProfileStore::capture();
                    if self
                        .shared
                        .lock()
                        .unwrap()
                        .modal_item
                        .as_ref()
                        .is_some_and(|m| smart_offline::enabled_title(&owner, &m.type_, &m.id))
                    {
                        items.push(SheetItem {
                            label: SharedString::from(text::tr(
                                "Use this source for smart downloads",
                            )),
                            enabled: true,
                        });
                        icons.push(STREAM_ICON_SMART);
                    }
                }
                (SharedString::from(first_line(&stream.display)), items)
            }
        };
        app.set_stream_action_id(SharedString::from(stream_id));
        app.set_stream_action_title(title);
        app.set_stream_action_items(Rc::new(VecModel::from(items)).into());
        set_stream_action_rows(&app, &icons, &danger);
        app.set_stream_action_open(true);
    }

    pub(in crate::app) fn stream_action_selected(&self, stream_id: &str, action: i32) {
        let stream = self
            .shared
            .lock()
            .unwrap()
            .streams
            .iter()
            .find(|stream| stream.id == stream_id)
            .cloned();
        let Some(stream) = stream else { return };
        if self.season_download_pick_row(stream.clone()) {
            return;
        }
        if let Some(job) = stream.download {
            match action {
                0 => match job.phase {
                    DownloadPhase::Completed => {
                        self.play_download(&job.id);
                    }
                    DownloadPhase::Paused | DownloadPhase::Failed => self.downloads.resume(&job.id),
                    _ => self.downloads.pause(&job.id),
                },
                1 if job.phase == DownloadPhase::Failed => {
                    self.reselect_failed_download(job.clone())
                }
                2 if job.phase == DownloadPhase::Completed => {
                    if self.require_profile_management() {
                        self.downloads.pin_completed(&job.id, !job.offline.pinned);
                    }
                }
                1 | 2 => self.downloads.remove(&job.id),
                _ => {}
            }
            self.apply_stream_filter();
            return;
        }
        if action == 0 {
            if let Some(index) = self
                .shared
                .lock()
                .unwrap()
                .streams
                .iter()
                .position(|candidate| candidate.id == stream_id)
            {
                self.stream_picked(index);
            }
        } else if let StreamSource::Local { file_id } = &stream.source {
            self.local_row_action(file_id, action);
        } else if action == 1 {
            self.download_stream(&stream);
        } else if action == 2 {
            self.smart_source_selected(&stream);
        }
    }

    pub(in crate::app) fn download_stream(&self, stream: &StreamUi) {
        let owner = profiles::ProfileStore::capture();
        if !profile_policy::allows_addon(&owner, &stream.owner_url)
            || self
                .shared
                .lock()
                .unwrap()
                .modal_item
                .as_ref()
                .is_none_or(|m| !profile_policy::allows_title(&owner, &m.type_, &m.id))
        {
            return;
        }
        if self.season_download_pick_row(stream.clone()) {
            return;
        }
        if matches!(
            stream.source,
            StreamSource::Unsupported | StreamSource::ExternalUrl(_) | StreamSource::Local { .. }
        ) {
            self.set_stream_hint(Some(StreamHint::Fixed(
                "This stream cannot be downloaded here.",
            )));
            return;
        }
        let url = match &stream.source {
            StreamSource::Url(url) | StreamSource::UrlWithOptions { url, .. } => Some(url),
            _ => None,
        };
        if url.is_some_and(|url| crate::download::validate_download_url(url).is_err()) {
            self.set_stream_hint(Some(StreamHint::Fixed(
                "This stream cannot be downloaded here.",
            )));
            return;
        }
        if matches!(stream.source, StreamSource::Torrent { .. })
            && (!active_torrent_settings().enabled || crate::torrent::engine().is_none())
        {
            self.set_stream_hint(Some(StreamHint::Fixed(
                "P2P downloads are disabled or unavailable.",
            )));
            return;
        }
        let (media_type, media_id, request_id, title, year) = {
            let state = self.shared.lock().unwrap();
            let modal = state.modal_item.as_ref();
            (
                modal.map(|m| m.type_.clone()).unwrap_or_default(),
                modal.map(|m| m.id.clone()).unwrap_or_default(),
                modal.map(|m| m.request_id.clone()).unwrap_or_default(),
                modal.map(|m| m.name.clone()).unwrap_or_default(),
                modal.map(|m| m.year.clone()).unwrap_or_default(),
            )
        };
        let Some((source, resolver)) = self.prepare_download_source(stream) else {
            return;
        };
        let request = NewDownload {
            media_type,
            media_id,
            request_id,
            title,
            year,
            display: stream.display.clone(),
            addon: stream.addon.clone(),
            source_owner: stream.owner_url.clone(),
            source_revision: String::new(),
            source,
        };
        if let Some(resolver) = resolver {
            self.downloads
                .enqueue_with_resolver(request, Some(resolver));
        } else {
            self.downloads.enqueue(request);
        }
        self.apply_stream_filter();
    }

    pub(in crate::app) fn prepare_download_source(
        &self,
        stream: &StreamUi,
    ) -> Option<(JobSource, Option<ResolverDownload>)> {
        let resolver = match &stream.source {
            StreamSource::Resolver {
                provider_url,
                token,
                settings_generation,
                addon_generation,
            } => {
                let valid_selection = self.shared.lock().unwrap().installed.iter().any(|addon| {
                    addon.url == *provider_url
                        && addon.enabled
                        && addon.available
                        && addon.generation == *addon_generation
                });
                let capability = valid_selection
                    .then(|| {
                        nova_providers::capture_resolver_capability(
                            provider_url,
                            *settings_generation,
                        )
                    })
                    .transpose();
                let Ok(Some(capability)) = capability else {
                    self.set_stream_hint(Some(StreamHint::Fixed(
                        "This stream selection is out of date. Reload streams.",
                    )));
                    return None;
                };
                let authority = capability.clone();
                Some(ResolverDownload {
                    token: token.clone(),
                    is_current: Arc::new(move || authority.is_current()),
                    resolve: Arc::new(move |token, timeout, cancelled| {
                        capability.resolve_with_lease(token, timeout, cancelled)
                    }),
                })
            }
            _ => None,
        };
        let source = match &stream.source {
            StreamSource::Url(url) => JobSource::http(url.clone()),
            StreamSource::UrlWithOptions { url, headers, .. } => {
                JobSource::http_with_headers(url.clone(), headers.clone())
            }
            StreamSource::Torrent {
                info_hash,
                file_idx,
            } => JobSource::torrent(info_hash.clone(), *file_idx),
            StreamSource::Resolver { .. } => {
                let Some(source) = resolver_download_source(&stream.id) else {
                    self.set_stream_hint(Some(StreamHint::Fixed(
                        "This stream selection is out of date. Reload streams.",
                    )));
                    return None;
                };
                source
            }
            StreamSource::Unsupported | StreamSource::ExternalUrl(_) => return None,
            StreamSource::Downloaded { .. } | StreamSource::Local { .. } => return None,
        };
        Some((source, resolver))
    }

    pub(in crate::app) fn enqueue_season_download(
        &self,
        stream: &StreamUi,
        identity: (&str, &str, &str, &str, &str),
        prepared: (JobSource, Option<ResolverDownload>),
    ) -> String {
        let (media_type, media_id, request_id, title, year) = identity;
        self.downloads.enqueue_with_resolver(
            NewDownload {
                media_type: media_type.into(),
                media_id: media_id.into(),
                request_id: request_id.into(),
                title: title.into(),
                year: year.into(),
                display: stream.display.clone(),
                addon: stream.addon.clone(),
                source_owner: stream.owner_url.clone(),
                source_revision: String::new(),
                source: prepared.0,
            },
            prepared.1,
        )
    }

    pub(in crate::app) fn download_settings_to_ui(&self) {
        let settings = self.shared.lock().unwrap().download_settings.clone();
        if let Some(app) = self.app() {
            app.set_download_auto_delete_watched(settings.auto_delete_watched);
        }
    }

    /// Rebuild the Settings → Downloads → Downloaded episodes list from the
    /// manifest. Completed episode jobs only; movies and partial transfers
    /// are not listed here.
    pub(in crate::app) fn downloads_list_to_ui(&self) {
        let jobs = self.downloads.completed_episode_jobs();
        let protected_jobs: HashSet<_> = {
            let state = self.shared.lock().unwrap();
            jobs.iter()
                .filter(|job| {
                    spoiler::hidden(&state, &job.media_type, &job.media_id, &job.request_id)
                })
                .map(|job| job.id.clone())
                .collect()
        };
        let mut rows = completed_episode_download_rows(jobs, read_episodes_cache_for, |job| {
            protected_jobs.contains(&job.id)
        });
        // The page groups a show's episodes under its name, starting a group
        // wherever the show changes: keep each show where its first episode
        // is and its episodes together (a stable sort keeps their order).
        let mut first_seen: HashMap<SharedString, usize> = HashMap::new();
        for (index, row) in rows.iter().enumerate() {
            first_seen.entry(row.title.clone()).or_insert(index);
        }
        rows.sort_by_key(|row| first_seen[&row.title]);
        if let Some(app) = self.app() {
            app.set_downloads_rows(Rc::new(VecModel::from(rows)).into());
        }
    }

    /// Remove one downloaded episode (file + manifest entry) from the list.
    pub(in crate::app) fn remove_download(&self, id: &str) {
        if !profile_policy::management_allowed(&profiles::ProfileStore::capture()) {
            return;
        }
        self.downloads.remove(id);
        self.apply_stream_filter();
        self.downloads_list_to_ui();
    }

    pub(in crate::app) fn set_download_auto_delete_watched(&self, enabled: bool) {
        if !profile_policy::management_allowed(&profiles::ProfileStore::capture()) {
            return;
        }
        let settings = DownloadSettings {
            auto_delete_watched: enabled,
        };
        {
            let mut state = self.shared.lock().unwrap();
            state.download_settings = settings.clone();
        }
        write_download_settings(&settings);
        self.download_settings_to_ui();
    }

    pub(in crate::app) fn auto_delete_watched_downloads(
        &self,
        series_id: &str,
        episode_ids: &[String],
    ) {
        if episode_ids.is_empty()
            || !self
                .shared
                .lock()
                .unwrap()
                .download_settings
                .auto_delete_watched
        {
            return;
        }
        let bridge = self.clone();
        let owner = profiles::capture();
        let series_id = series_id.to_owned();
        let episode_ids = episode_ids.to_vec();
        let _ = profiles::invoke_from_event_loop(move || {
            bridge.claim_watched_download_cleanup(owner, series_id, episode_ids);
        });
    }

    pub(in crate::app) fn claim_confirmed_watched(
        &self,
        owner: profiles::Context,
        ids: HashSet<String>,
    ) {
        if ids.is_empty() || !profiles::is_current(&owner) {
            return;
        }
        match self
            .downloads
            .try_claim_confirmed_watched(&self.shared, &ids)
        {
            Err(()) => {
                let bridge = self.clone();
                slint::Timer::single_shot(Duration::from_millis(10), move || {
                    if profiles::is_current(&owner) {
                        profiles::with_context(owner.clone(), || {
                            bridge.claim_confirmed_watched(owner, ids)
                        });
                    }
                });
            }
            Ok(None) => {}
            Ok(Some(pending)) => {
                let bridge = self.clone();
                // Manifest, torrent and file work stays off the UI.
                profiles::thread::Builder::new()
                    .name("delete-watched-downloads".into())
                    .spawn(move || {
                        for job in &pending.jobs {
                            smart_offline::suppress_removed_job(job);
                        }
                        bridge.downloads.finish_removals(pending);
                        let _ = profiles::invoke_from_event_loop(move || {
                            bridge.apply_stream_filter();
                            bridge.downloads_list_to_ui();
                            bridge.refresh_downloads_page();
                        });
                    })
                    .expect("spawn watched download deletion");
            }
        }
    }

    fn claim_watched_download_cleanup(
        &self,
        owner: profiles::Context,
        series_id: String,
        episode_ids: Vec<String>,
    ) {
        if !profiles::is_current(&owner) {
            return;
        }
        match self
            .downloads
            .try_claim_watched_removals(&self.shared, &series_id, &episode_ids)
        {
            Err(()) => {
                let bridge = self.clone();
                slint::Timer::single_shot(Duration::from_millis(10), move || {
                    if profiles::is_current(&owner) {
                        profiles::with_context(owner.clone(), || {
                            bridge.claim_watched_download_cleanup(owner, series_id, episode_ids)
                        });
                    }
                });
            }
            Ok(None) => {}
            Ok(Some(pending)) => {
                let bridge = self.clone();
                profiles::thread::Builder::new()
                    .name("watched-download-cleanup".into())
                    .spawn(move || {
                        // The deletion was authorized atomically on UI; no Shared
                        // lock is held while manifest/torrent/filesystem IO runs.
                        bridge.downloads.finish_removals(pending);
                        let _ =
                            profiles::invoke_from_event_loop(move || bridge.apply_stream_filter());
                    })
                    .expect("spawn watched download cleanup");
            }
        }
    }

    /// Re-render the Android foreground notification after a language change.
    pub(in crate::app) fn refresh_download_background_status(&self) {
        #[cfg(target_os = "android")]
        {
            // An outgoing profile callback must not publish its local policy
            // after another profile has become the selected notification owner.
            if !profiles::is_current(&profiles::capture()) {
                return;
            }
            let busy = self.downloads.has_active_work();
            // This runs on every 250 ms tick: once the service has been told
            // it is idle, skip copying every job and building the watched set
            // again on the thread that draws the video.
            static TOLD_IDLE: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !busy && TOLD_IDLE.swap(true, std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            if busy {
                TOLD_IDLE.store(false, std::sync::atomic::Ordering::Relaxed);
            }
            // Snapshot policy before entering the coordinator lock. Raw source
            // labels may contain episode names even on legacy/no-cache jobs.
            let jobs = self.downloads.jobs();
            let active_profile = profiles::active_context().id;
            let (protection, watched) = {
                let state = self.shared.lock().unwrap();
                let watched = jobs
                    .iter()
                    .filter_map(|job| {
                        let key = progress_map_key(&job.media_id, &job.request_id);
                        state
                            .progress
                            .get(&key)
                            .is_some_and(|progress| progress.watched)
                            .then_some(key)
                    })
                    .collect::<HashSet<_>>();
                (state.cache_settings.spoiler_protection, watched)
            };
            let (title, text) = self.downloads.background_status(|job| {
                // The active job/owners can change after the snapshot. Check
                // ownership on the exact row selected under the coordinator
                // lock; a new episode without watched evidence stays hidden.
                let locally_protected = protection
                    && job.media_type != "movie"
                    && !watched.contains(&progress_map_key(&job.media_id, &job.request_id));
                spoiler::download_notification_hidden(locally_protected, &active_profile, job)
            });
            crate::app::android_bg::set_download_service(busy, &title, &text);
        }
    }

    /// The 250 ms downloads tick. Everything that takes the coordinator lock
    /// (reaping, the notification status, the snapshot) runs on a worker: a
    /// transfer thread holds that lock around file work, and on a slow TV box
    /// the UI thread, which also draws the video, waited for it. Only the
    /// row updates come back to the UI thread. One pass at a time.
    pub(in crate::app) fn refresh_download_rows(&self) {
        #[cfg(test)]
        {
            let (snapshot, changed) = self.download_tick_work();
            self.apply_download_tick(&snapshot, changed);
        }
        #[cfg(not(test))]
        {
            static RUNNING: AtomicBool = AtomicBool::new(false);
            if RUNNING.swap(true, Ordering::AcqRel) {
                return;
            }
            let bridge = self.clone();
            // Runs in the tick's profile context; a reply after a profile
            // switch is dropped by `invoke_from_event_loop`.
            let spawned = profiles::thread::Builder::new()
                .name("nova-downloads-tick".into())
                .spawn(move || {
                    let (snapshot, changed) = bridge.download_tick_work();
                    RUNNING.store(false, Ordering::Release);
                    // Nothing for the rows: stay off the UI thread entirely.
                    if !changed && snapshot.transfers.is_empty() {
                        return;
                    }
                    let _ = profiles::invoke_from_event_loop(move || {
                        bridge.apply_download_tick(&snapshot, changed);
                    });
                });
            if spawned.is_err() {
                RUNNING.store(false, Ordering::Release);
            }
        }
    }

    /// The coordinator-lock half of the tick; any thread.
    fn download_tick_work(&self) -> (DownloadProjectionSnapshot, bool) {
        // Reap a transfer thread that died without finalizing before reading
        // the revision: recovery bumps it, so the UI picks up the Failed row
        // and the next queued job on this same tick.
        self.downloads.cancel_stale_resolvers();
        self.downloads.reap_finished_worker();
        // Keep the Android foreground service in step with the queue. This is
        // deliberately before the revision early-return (the service must stop
        // even when a completion did not change the row set) and is throttled
        // internally to state changes + ~1 Hz.
        self.refresh_download_background_status();
        let previous = self.downloads_seen.load(Ordering::Acquire);
        let snapshot = self.downloads.transfer_snapshot(previous);
        let changed = previous != snapshot.revisions.progress;
        self.downloads_seen
            .store(snapshot.revisions.progress, Ordering::Release);
        (snapshot, changed)
    }

    /// The UI half: stream-list progress and the Settings downloads list.
    fn apply_download_tick(&self, snapshot: &DownloadProjectionSnapshot, changed: bool) {
        self.refresh_stream_transfer_progress(snapshot, changed);
        if !changed {
            return;
        }
        // Only rebuild the settings list while it could be on screen, and
        // only when a job changed phase: it lists completed episodes, which
        // byte progress never changes. This runs on the 250 ms tick, and each
        // rebuild re-read every listed show's episode cache.
        static LISTED_STRUCTURE: AtomicU64 = AtomicU64::new(u64::MAX);
        if self.app().is_some_and(|app| app.get_show_settings())
            && LISTED_STRUCTURE.swap(snapshot.revisions.structure, Ordering::AcqRel)
                != snapshot.revisions.structure
        {
            self.downloads_list_to_ui();
        }
    }
}

// Keep title metadata transient and typed. Hundreds of downloaded episodes
// from one show share one cache read/parse per publication; missing metadata is
// memoized too, and the next publication observes refreshed cache contents.
pub(super) fn completed_episode_download_rows(
    jobs: Vec<DownloadJob>,
    mut read_episodes: impl FnMut(&str, &str) -> Option<Vec<Video>>,
    mut protected: impl FnMut(&DownloadJob) -> bool,
) -> Vec<DownloadRow> {
    let mut labels: HashMap<(String, String), HashMap<String, (String, String)>> = HashMap::new();
    jobs.into_iter()
        .map(|job| {
            // Prefer the real episode label from the cached episode list;
            // fall back to parsing the request id's season/episode tail.
            let title_labels = labels
                .entry((job.media_type.clone(), job.media_id.clone()))
                .or_insert_with(|| {
                    let mut by_id = HashMap::new();
                    for video in read_episodes(&job.media_type, &job.media_id).unwrap_or_default() {
                        // Match the previous first-matching-video behavior.
                        by_id.entry(video.id.clone()).or_insert_with(|| {
                            (episode_context_label(&video), episode_se_label(&video))
                        });
                    }
                    by_id
                });
            let protected = protected(&job);
            let label = title_labels
                .get(&job.request_id)
                .map(|(label, number)| {
                    if protected {
                        number.clone()
                    } else {
                        label.clone()
                    }
                })
                .unwrap_or_else(|| {
                    if protected {
                        spoiler::numbered_download_label(None, &job.request_id)
                    } else {
                        fallback_episode_label(&job.request_id)
                    }
                });
            let display = if protected || job.display.trim().is_empty() {
                String::new()
            } else {
                first_line(&job.display)
            };
            let subtitle = if display.is_empty() {
                label
            } else {
                format!("{label} · {display}")
            };
            let size = format_bytes(job.total_bytes.unwrap_or(job.bytes_downloaded));
            let details = match job.file_name.as_deref() {
                Some(name) if !protected && !name.is_empty() => format!("{name} · {size}"),
                _ => size,
            };
            DownloadRow {
                id: SharedString::from(&job.id),
                title: if protected && job.media_type.is_empty() {
                    text::tr("Recovered files").into()
                } else {
                    SharedString::from(&job.title)
                },
                subtitle: SharedString::from(&subtitle),
                details: SharedString::from(&details),
            }
        })
        .collect()
}

pub(super) fn watched_download_removal_ids(
    state: &DownloadState,
    series_id: &str,
    episode_ids: &HashSet<String>,
    playing_episode: Option<&str>,
) -> HashSet<String> {
    state
        .manifest
        .jobs
        .iter()
        .filter(|job| job.media_id == series_id && episode_ids.contains(&job.request_id))
        .filter(|job| job.offline.owners.is_empty() && !job.offline.pinned)
        // HLS opens later segments throughout playback, so its playing bundle
        // must survive until player-close cleanup authorizes another claim.
        .filter(|job| {
            playing_episode != Some(job.request_id.as_str())
                || !job.artifact_path.as_ref().is_some_and(|path| {
                    path.extension()
                        .is_some_and(|extension| extension == "m3u8")
                })
        })
        .map(|job| job.id.clone())
        .collect()
}

pub(super) fn watched_download_cleanup_targets(
    state: &Shared,
    series_id: &str,
    episode_ids: &[String],
) -> (HashSet<String>, Option<String>) {
    if !state.download_settings.auto_delete_watched {
        return (HashSet::new(), None);
    }
    let episodes = episode_ids
        .iter()
        .filter(|episode_id| {
            state
                .progress
                .get(&progress_map_key(series_id, episode_id))
                .is_some_and(|progress| progress.watched)
        })
        .cloned()
        .collect();
    let playing = state
        .playback
        .as_ref()
        .filter(|target| target.series_id == series_id)
        .map(|target| target.episode_id.clone());
    (episodes, playing)
}

pub(super) fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Stream")
        .to_string()
}

/// `(season, episode)` parsed from the tail of an episode request id
/// (`<item>:<season>:<episode>`). Unparseable ids sort last.
pub(super) fn episode_sort_key(request_id: &str) -> (u32, u32) {
    let mut parts = request_id.rsplitn(3, ':');
    let episode = parts.next().and_then(|s| s.parse::<u32>().ok());
    let season = parts.next().and_then(|s| s.parse::<u32>().ok());
    match (season, episode) {
        (Some(s), Some(e)) => (s, e),
        _ => (u32::MAX, u32::MAX),
    }
}

/// Best-effort "S1 E2" label when the episode list is not cached.
fn fallback_episode_label(request_id: &str) -> String {
    match episode_sort_key(request_id) {
        (u32::MAX, _) => String::new(),
        (season, episode) => format!("S{season} E{episode}"),
    }
}

// Stream action menu row icons: SVG path commands on a 24×24 viewbox, drawn
// by the popup menu beside each action label.
const STREAM_ICON_PLAY: &str = "M8 5v14l11-7z";

const STREAM_ICON_PAUSE: &str = "M8 5v14M16 5v14";

const STREAM_ICON_RETRY: &str = "M20 11a8 8 0 1 0-2.3 5.7M20 4v7h-7";

const STREAM_ICON_SWAP: &str = "M4 7h13l-3-3M20 17H7l3 3";

const STREAM_ICON_REMOVE: &str = "M4 6h16M9 6V3h6v3M6 6l1 15h10l1-15M10 10v7M14 10v7";

const STREAM_ICON_PIN: &str = "M12 17v5M9 3h6l-1 6 4 4v2H6v-2l4-4z";

const STREAM_ICON_EXTERNAL: &str = "M14 4h6v6M20 4l-9 9M18 14v6H4V6h6";

const STREAM_ICON_DOWNLOAD: &str = "M12 3v12M7 10l5 5 5-5M5 16v5h14v-5";

const STREAM_ICON_SMART: &str =
    "M12 3l2.6 5.6 6.1.6-4.6 4.1 1.3 6-5.4-3.1-5.4 3.1 1.3-6-4.6-4.1 6.1-.6z";

/// Publishes the stream action rows' icons and destructive flags by index;
/// a missing flag means an ordinary row.
fn set_stream_action_rows(app: &AppWindow, icons: &[&str], danger: &[bool]) {
    app.set_stream_action_icons(
        Rc::new(VecModel::from(
            icons
                .iter()
                .map(|icon| SharedString::from(*icon))
                .collect::<Vec<_>>(),
        ))
        .into(),
    );
    app.set_stream_action_danger(Rc::new(VecModel::from(danger.to_vec())).into());
}
