//! The transfer workers: scheduling, HTTP, torrents and how they end.
use super::*;

impl DownloadCoordinator {
    pub(super) fn schedule_next(&self) {
        let (job, active) = {
            let mut state = self.inner.state();
            if let Some(active) = state.active.as_ref() {
                // Not spammy: schedule_next runs on user actions, not the tick.
                let phase = state
                    .manifest
                    .jobs
                    .iter()
                    .find(|job| job.id == active.id)
                    .map(|job| job.phase);
                eprintln!(
                    "nova downloads: schedule_next blocked by active {} ({phase:?})",
                    active.id
                );
                return;
            }
            let Some(job) = state
                .manifest
                .jobs
                .iter()
                .filter(|job| job.phase == DownloadPhase::Queued)
                .filter(|job| {
                    self.inner.foreground.load(Ordering::Acquire) || job.offline.automatic()
                })
                .filter(|job| !job.offline.automatic() || smart_offline::job_pause(job).is_none())
                .filter(|job| {
                    !headless_deferred(self.inner.foreground.load(Ordering::Acquire), job)
                })
                .min_by_key(|job| (!job.offline.manual_keep, job.created_at))
                .cloned()
            else {
                return;
            };
            if matches!(job.source, JobSource::Torrent { .. })
                && crate::torrent::engine().is_none()
                && active_torrent_settings().enabled
            {
                return;
            }
            let active = ActiveDownload {
                id: job.id.clone(),
                torrent_engine: crate::torrent::engine(),
                cancel: CancellationToken::new(),
                torrent_cancel: Arc::new(AtomicBool::new(false)),
                remove: Arc::new(AtomicBool::new(false)),
                finished: Arc::new(AtomicBool::new(false)),
            };
            if let Some(queued) = state
                .manifest
                .jobs
                .iter_mut()
                .find(|queued| queued.id == job.id)
            {
                queued.phase = DownloadPhase::Resolving;
                queued.error = None;
                queued.updated_at = crate::download::unix_timestamp();
            }
            state.active = Some(active.clone());
            persist_manifest(&state.manifest);
            self.bump_revision(&mut state);
            (job, active)
        };

        if job.offline.automatic() {
            let coordinator = self.clone();
            let id = job.id.clone();
            active.cancel.set_write_admission({
                let last_full = Mutex::new(None);
                Arc::new(move |bytes, incoming| {
                    coordinator.throttled_write_admission(&id, bytes, incoming, &last_full)
                })
            });
        }
        let coordinator = self.clone();
        let job_id = job.id.clone();
        let worker_job_id = job_id.clone();
        let source = job.source.clone();
        let done = active.finished.clone();
        let name = match &source {
            JobSource::Http { .. } => "download-http",
            JobSource::Torrent { .. } => "download-torrent",
        };
        let spawned = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                // Marks the worker ended even if the transfer panics; the tick
                // reaps a slot whose worker died before `finish` cleared it.
                let _done = WorkerDone(done);
                let outcome =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match source {
                        JobSource::Http { .. } => coordinator.run_http(job, active),
                        JobSource::Torrent {
                            info_hash,
                            file_idx,
                        } => coordinator.run_torrent(job, info_hash, file_idx, active),
                    }));
                if outcome.is_err() {
                    eprintln!("nova downloads: worker for {worker_job_id} panicked; recovering");
                    coordinator.recover_failed_worker(&worker_job_id);
                }
            });
        if let Err(error) = spawned {
            self.finish(
                job_id,
                Err(format!("could not start download worker: {error}")),
            );
        }
    }

    fn run_http(&self, mut job: DownloadJob, active: ActiveDownload) {
        let private_source = is_resolver_download(&job);
        // Keep the in-memory relay owner through the entire blocking transfer,
        // including stalls; every success/error/cancellation path releases it.
        let mut _relay_lease = None;
        let resolver = self.inner.state().resolvers.get(&job.id).cloned();
        if private_source {
            let resolver = resolver.clone();
            let Some(resolver) = resolver else {
                self.finish(job.id, Err(RESOLVER_RESELECT.into()));
                return;
            };
            let cancel = active.cancel.clone();
            let is_current = resolver.is_current.clone();
            let cancelled: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
                if !is_current() {
                    cancel.cancel();
                }
                cancel.is_cancelled()
            });
            if cancelled() {
                let error = if (resolver.is_current)() {
                    crate::download::DownloadError::Cancelled.to_string()
                } else {
                    RESOLVER_RESELECT.into()
                };
                self.finish(job.id, Err(error));
                return;
            }
            let resolved =
                (resolver.resolve)(&resolver.token, Duration::from_secs(30), cancelled.clone());
            if cancelled() {
                let error = if (resolver.is_current)() {
                    crate::download::DownloadError::Cancelled.to_string()
                } else {
                    RESOLVER_RESELECT.into()
                };
                self.finish(job.id, Err(error));
                return;
            }
            match resolved.map(|resolved| {
                _relay_lease = resolved.relay;
                stream_source(&resolved.stream)
            }) {
                Ok(StreamSource::Url(url)) => job.source = JobSource::http(url),
                Ok(StreamSource::UrlWithOptions { url, headers, .. }) => {
                    job.source = JobSource::http_with_headers(url, headers);
                }
                Err(error) => {
                    self.finish(job.id, Err(error.message));
                    return;
                }
                _ => {
                    self.finish(job.id, Err("Could not resolve this stream. Try another result or check the addon configuration.".into()));
                    return;
                }
            }
        }
        let destination = self.http_destination(&job);
        let result = match migrate_legacy_http_partial(&job, &destination)
            .map_err(crate::download::DownloadError::from)
            .and_then(|()| crate::download::new_http_client())
        {
            Ok(client) => {
                let id = job.id.clone();
                let coordinator = self.clone();
                let mut request = job.http_request(destination).expect("HTTP source");
                request.private_source = private_source;
                let resolver = resolver.clone();
                let cancel = active.cancel.clone();
                crate::download::download_http_with_request_blocking(
                    &client,
                    request,
                    active.cancel.clone(),
                    move |progress| {
                        if resolver
                            .as_ref()
                            .is_some_and(|resolver| !(resolver.is_current)())
                        {
                            cancel.cancel();
                            return;
                        }
                        coordinator.update_progress(&id, progress);
                    },
                )
            }
            Err(error) => Err(error),
        };
        let result = result
            .map(|mut outcome| {
                if private_source {
                    outcome.etag = None;
                    outcome.last_modified = None;
                }
                // The transfer reports its on-disk filename. Keep the source label
                // readable in the UI; HLS may change the extension to a playlist.
                let label = job.file_name.clone().unwrap_or_else(|| job_file_name(&job));
                outcome.file_name = if outcome
                    .path
                    .extension()
                    .is_some_and(|extension| extension == "m3u8")
                {
                    Path::new(&label)
                        .with_extension("m3u8")
                        .to_string_lossy()
                        .into_owned()
                } else {
                    label
                };
                outcome
            })
            .map_err(|error| {
                if private_source && !error.is_cancelled() {
                    "Could not download this stream. Retry or check the addon configuration.".into()
                } else {
                    error.to_string()
                }
            });
        let result = if resolver
            .as_ref()
            .is_some_and(|resolver| !(resolver.is_current)())
        {
            // Do not publish a completed artifact for an invalidated owner.
            if let Ok(outcome) = &result {
                let _ = std::fs::remove_file(&outcome.path);
            }
            Err(RESOLVER_RESELECT.into())
        } else {
            result
        };
        self.finish(job.id, result);
    }

    fn run_torrent(
        &self,
        job: DownloadJob,
        info_hash: String,
        file_idx: Option<u32>,
        active: ActiveDownload,
    ) {
        let Some(engine) = active.torrent_engine.clone() else {
            self.finish(job.id, Err("torrent engine unavailable".into()));
            return;
        };
        let _write_guard = job.offline.automatic().then(|| {
            let coordinator = self.clone();
            let id = job.id.clone();
            let cancel = active.cancel.clone();
            let torrent_cancel = active.torrent_cancel.clone();
            let root = crate::torrent::download_directory(
                &info_hash,
                &self.inner.root.join("torrents"),
                job.torrent_directory.as_deref(),
            );
            crate::torrent::register_write_guard(
                &info_hash,
                root,
                Arc::new(move |next| {
                    let allowed =
                        !cancel.is_cancelled() && coordinator.smart_byte_admission(&id, next);
                    if !allowed {
                        cancel.cancel();
                        torrent_cancel.store(true, Ordering::Release);
                    }
                    allowed
                }),
            )
        });
        let (sender, receiver) = mpsc::channel();
        let id = job.id.clone();
        let coordinator = self.clone();
        // Stall watchdog: a torrent can legitimately run for hours, but one
        // that never finds metadata/peers (or stops making progress) must not
        // pin the one download slot forever. Track the last time *real*
        // progress arrived, not merely that the engine ticked.
        // A counter, not a timestamp: idle time is accumulated below from
        // bounded steps so a suspend does not count as ten minutes of stall.
        let last_activity = Arc::new(AtomicU64::new(0));
        let best_progress = Arc::new(AtomicU64::new(0f64.to_bits()));
        let progress_activity = last_activity.clone();
        let progress_best = best_progress.clone();
        engine.start_download(
            crate::torrent::TorrentDownloadRequest {
                owner_id: job.id.clone(),
                info_hash,
                file_idx,
                requested_name: job.display.clone(),
                output_directory: self.inner.root.join("torrents"),
                cancel: active.torrent_cancel.clone(),
            },
            {
                let coordinator = self.clone();
                let id = job.id.clone();
                move |location| {
                    let mut state = coordinator.inner.state();
                    if let Some(job) = state.manifest.jobs.iter_mut().find(|job| job.id == id) {
                        let changed = job.torrent_directory.as_ref() != Some(&location.directory)
                            || job.torrent_file_idx != Some(location.file_idx);
                        job.torrent_directory = Some(location.directory);
                        job.torrent_file_idx = Some(location.file_idx);
                        persist_manifest(&state.manifest);
                        if changed {
                            coordinator.bump_revision(&mut state);
                        }
                    }
                }
            },
            move |stats| {
                let bits = (stats.progress as f64).max(0.0).to_bits();
                if bits > progress_best.load(Ordering::Relaxed) {
                    progress_best.store(bits, Ordering::Relaxed);
                    progress_activity.fetch_add(1, Ordering::Release);
                } else if stats.down_bps > 0 {
                    progress_activity.fetch_add(1, Ordering::Release);
                }
                coordinator.update_torrent_progress(&id, stats);
            },
            move |result| {
                let _ = sender.send(result);
            },
        );
        let mut seen_activity = 0;
        let mut idle = Duration::ZERO;
        let mut checked_at = Instant::now();
        let result = loop {
            match receiver.recv_timeout(Duration::from_secs(30)) {
                Ok(Ok(ready)) => {
                    break Ok(DownloadOutcome {
                        path: ready.path,
                        part_path: PathBuf::new(),
                        file_name: ready.file_name,
                        bytes_downloaded: ready.file_len,
                        total_bytes: Some(ready.file_len),
                        bytes_per_second: 0,
                        etag: None,
                        last_modified: None,
                    });
                }
                Ok(Err(error)) => break Err(error),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break Err("torrent worker stopped".into());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let activity = last_activity.load(Ordering::Acquire);
                    let now = Instant::now();
                    if activity != seen_activity {
                        seen_activity = activity;
                        idle = Duration::ZERO;
                    } else {
                        // Cap each step: after sleep or a frozen process one
                        // wake-up must not count as the whole gap.
                        idle += now
                            .saturating_duration_since(checked_at)
                            .min(Duration::from_secs(60));
                    }
                    checked_at = now;
                    if idle >= Duration::from_secs(TORRENT_STALL_SECS) {
                        active.torrent_cancel.store(true, Ordering::Release);
                        break Err(format!(
                            "torrent stalled: no progress for {} min",
                            TORRENT_STALL_SECS / 60
                        ));
                    }
                }
            }
        };
        self.finish(job.id, result);
    }

    pub(super) fn update_progress(&self, id: &str, progress: DownloadProgress) {
        let mut state = self.inner.state();
        if !state
            .active
            .as_ref()
            .is_some_and(|active| active.id == id && !active.cancel.is_cancelled())
        {
            return;
        }
        let Some(job) = state.manifest.jobs.iter_mut().find(|job| job.id == id) else {
            return;
        };
        let phase_changed = job.phase != DownloadPhase::Downloading;
        job.apply_progress(&progress);
        let update = TransferUpdate::capture(job);
        if state.last_persist.elapsed() >= Duration::from_secs(2) {
            persist_manifest(&state.manifest);
            state.last_persist = Instant::now();
        }
        self.publish_progress(&mut state, update, phase_changed);
    }

    pub(super) fn update_torrent_progress(&self, id: &str, stats: TorrentStats) {
        let mut state = self.inner.state();
        if !state
            .active
            .as_ref()
            .is_some_and(|active| active.id == id && !active.cancel.is_cancelled())
        {
            return;
        }
        let Some(job) = state.manifest.jobs.iter_mut().find(|job| job.id == id) else {
            return;
        };
        let phase_changed = job.phase != DownloadPhase::Downloading;
        job.phase = DownloadPhase::Downloading;
        job.bytes_per_second = stats.down_bps;
        job.total_bytes = (stats.total_bytes > 0).then_some(stats.total_bytes);
        job.bytes_downloaded = stats.downloaded_bytes;
        job.updated_at = crate::download::unix_timestamp();
        let update = TransferUpdate::capture(job);
        if state.last_persist.elapsed() >= Duration::from_secs(2) {
            persist_manifest(&state.manifest);
            state.last_persist = Instant::now();
        }
        self.publish_progress(&mut state, update, phase_changed);
    }

    pub(super) fn finish(&self, id: String, result: Result<DownloadOutcome, String>) {
        // Keep the transfer's active slot/foreground-service lease throughout
        // bounded timing preparation; network/probing work never holds state.
        let (active_snapshot, job_snapshot) = {
            let state = self.inner.state();
            let Some(active) = state.active.as_ref().filter(|active| active.id == id) else {
                return;
            };
            (active.clone(), self.job_unlocked(&state, &id))
        };
        let intro_timings = result.as_ref().ok().and_then(|outcome| {
            let job = job_snapshot.as_ref()?;
            if active_snapshot.cancel.is_cancelled()
                || active_snapshot.remove.load(Ordering::Acquire)
                || !matches!(
                    job.phase,
                    DownloadPhase::Resolving | DownloadPhase::Downloading
                )
            {
                return None;
            }
            let request = job.intro_request.as_ref()?;
            intro_skip::prepare_download(request, &outcome.path, &active_snapshot.cancel)
                .filter(|timings| timings.matches_path(&outcome.path))
        });
        let (remove, job) = {
            let mut state = self.inner.state();
            let Some(active) = state.active.take() else {
                return;
            };
            if active.id != id || !Arc::ptr_eq(&active.finished, &active_snapshot.finished) {
                state.active = Some(active);
                return;
            }
            let job = state.manifest.jobs.iter_mut().find(|job| {
                job.id == id
                    && job_snapshot
                        .as_ref()
                        .is_some_and(|snapshot| same_download_identity(job, snapshot))
            });
            if let Some(job) = job {
                let unchanged_phase = job_snapshot
                    .as_ref()
                    .is_some_and(|snapshot| job.phase == snapshot.phase);
                let result = if result.is_ok() && (active.cancel.is_cancelled() || !unchanged_phase)
                {
                    Err("cancelled".to_owned())
                } else {
                    result
                };
                if active.remove.load(Ordering::Acquire) {
                    state.manifest.jobs.retain(|job| job.id != id);
                } else if unchanged_phase || active.cancel.is_cancelled() {
                    match result {
                        Ok(outcome) => {
                            job.apply_outcome(&outcome);
                            job.phase = DownloadPhase::Completed;
                            job.intro_timings = intro_timings.filter(|timings| {
                                !active.cancel.is_cancelled()
                                    && !active.remove.load(Ordering::Acquire)
                                    && timings.matches_path(&outcome.path)
                            });
                        }
                        Err(error) => {
                            if error == RESOLVER_RESELECT {
                                // A fresh explicit selection may already have
                                // rearmed this row while the old worker exits.
                                if job.phase != DownloadPhase::Queued
                                    && !(job.phase == DownloadPhase::Failed
                                        && job.offline.retry_at.is_some())
                                {
                                    job.phase = DownloadPhase::Failed;
                                    job.error = Some(error);
                                }
                            } else if active.cancel.is_cancelled() {
                                // Resume can queue the job while the cancelled
                                // worker is still unwinding. Preserve that intent.
                                if job.phase != DownloadPhase::Queued
                                    && !(job.phase == DownloadPhase::Failed
                                        && job.offline.retry_at.is_some())
                                {
                                    job.phase = DownloadPhase::Paused;
                                }
                                job.error = None;
                            } else {
                                job.phase = DownloadPhase::Failed;
                                if job.offline.automatic() {
                                    job.offline.retry(crate::download::unix_timestamp());
                                }
                                job.error = Some(error);
                            }
                        }
                    }
                    job.bytes_per_second = 0;
                    job.updated_at = crate::download::unix_timestamp();
                }
            }
            persist_manifest(&state.manifest);
            self.bump_revision(&mut state);
            // A replacement may reuse the removed ID while this worker
            // finishes. Its files belong to the new row, not this cleanup.
            let remove = active.remove.load(Ordering::Acquire)
                && !state.manifest.jobs.iter().any(|job| job.id == id);
            (remove, job_snapshot)
        };
        if remove {
            if let Some(job) = job {
                self.remove_artifacts(&job);
            }
            self.remove_artifacts_for_id(&id);
        }
        self.schedule_next();
    }

    /// Recover a job whose worker ended without finalizing (a panic mid-
    /// transfer or mid-`finish`): release the active slot when it still names
    /// the job, mark a still-running job `Failed`, and advance the queue.
    /// Idempotent, so both the panic path and the tick reaper can call it.
    fn recover_failed_worker(&self, id: &str) {
        let removed = {
            let mut state = self.inner.state();
            if state.active.as_ref().is_some_and(|active| active.id == id) {
                state.active = None;
            }
            let still_present = state.manifest.jobs.iter().any(|job| job.id == id);
            if still_present
                && let Some(job) = state.manifest.jobs.iter_mut().find(|job| job.id == id)
                && matches!(
                    job.phase,
                    DownloadPhase::Resolving | DownloadPhase::Downloading
                )
            {
                job.phase = DownloadPhase::Failed;
                job.error = Some("Download worker stopped unexpectedly.".into());
                job.bytes_per_second = 0;
                job.updated_at = crate::download::unix_timestamp();
            }
            persist_manifest(&state.manifest);
            self.bump_revision(&mut state);
            !still_present
        };
        // A job removed while active had its artifact cleanup deferred to the
        // worker's exit; that has now happened (panic unwind or finished flag).
        if removed {
            self.remove_artifacts_for_id(id);
        }
        self.schedule_next();
    }

    /// 250 ms UI tick: if the active worker has ended (drop guard set) but the
    /// slot is still held, the worker died without finalizing — recover it so
    /// queued jobs cannot wait forever behind a dead transfer. Also self-heals
    /// a `Queued` job that has no active worker (a scheduling call that was
    /// somehow missed). Returns true when it changed the queue.
    pub(crate) fn reap_finished_worker(&self) -> bool {
        let dead = {
            let state = self.inner.state();
            state
                .active
                .as_ref()
                .filter(|active| active.finished.load(Ordering::Acquire))
                .map(|active| active.id.clone())
        };
        if let Some(id) = dead {
            eprintln!("nova downloads: worker for {id} ended without finalizing; recovering");
            self.recover_failed_worker(&id);
            return true;
        }
        // Self-heal: a queued job with no active worker should always be
        // running. Only kick when genuinely idle, so this cannot log-spam.
        let idle_with_queued = {
            let state = self.inner.state();
            state.active.is_none()
                && state
                    .manifest
                    .jobs
                    .iter()
                    .any(|job| job.phase == DownloadPhase::Queued)
        };
        if idle_with_queued {
            self.schedule_next();
            return true;
        }
        false
    }
}
