//! Removing downloads and their files, including after watching.
use super::*;

impl DownloadCoordinator {
    pub(crate) fn remove(&self, id: &str) {
        if let Some(job) = self.job(id) {
            smart_offline::suppress_removed_job(&job);
        }
        self.remove_many(&HashSet::from([id.to_owned()]));
    }

    /// Page action 1 cancels an incomplete transfer; action 3 explicitly
    /// confirms deletion of a completed file. Check and claim atomically so
    /// a timer/worker completion cannot change what the user authorized.
    pub(in crate::app) fn remove_from_page(&self, id: &str, completed: bool) -> bool {
        let pending = {
            let mut state = self.inner.state();
            let Some(job) = state.manifest.jobs.iter().find(|job| job.id == id) else {
                return false;
            };
            if (job.phase == DownloadPhase::Completed) != completed {
                return false;
            }
            self.claim_removals(&mut state, &HashSet::from([id.to_owned()]))
        };
        let Some(pending) = pending else { return false };
        for job in &pending.jobs {
            smart_offline::suppress_removed_job(job);
        }
        self.finish_removals(pending);
        true
    }

    /// Separate the short in-memory authority claim from persistence/file IO.
    pub(super) fn claim_removals(
        &self,
        state: &mut DownloadState,
        ids: &HashSet<String>,
    ) -> Option<PendingRemoval> {
        if ids.is_empty() {
            return None;
        }
        let mut removed = Vec::new();
        let jobs = std::mem::take(&mut state.manifest.jobs);
        for mut job in jobs {
            if ids.contains(&job.id)
                && !job
                    .artifact_path
                    .as_ref()
                    .is_some_and(|path| super::casting::path_leased(path))
            {
                job.intro_request = None;
                job.intro_timings = None;
                state.resolvers.remove(&job.id);
                removed.push(job);
            } else {
                state.manifest.jobs.push(job);
            }
        }
        if removed.is_empty() {
            return None;
        }
        let transfer_engine = state
            .active
            .as_ref()
            .filter(|active| ids.contains(&active.id))
            .and_then(|active| {
                active.remove.store(true, Ordering::Release);
                active.cancel.cancel();
                active.torrent_cancel.store(true, Ordering::Release);
                active
                    .torrent_engine
                    .clone()
                    .map(|engine| (active.id.clone(), engine))
            });
        self.bump_revision(state);
        Some(PendingRemoval {
            jobs: removed,
            transfer_engine,
        })
    }

    fn remove_many(&self, ids: &HashSet<String>) -> bool {
        let pending = {
            let mut state = self.inner.state();
            self.claim_removals(&mut state, ids)
        };
        let Some(pending) = pending else { return false };
        self.finish_removals(pending);
        true
    }

    pub(super) fn finish_removals(&self, pending: PendingRemoval) {
        // Serialize the CURRENT manifest under its normal lock. A stale
        // captured snapshot could otherwise overwrite a newer enqueue/progress.
        self.persist();
        let PendingRemoval {
            jobs: removed,
            transfer_engine,
        } = pending;
        for removed in removed {
            if matches!(removed.source, JobSource::Torrent { .. }) {
                let remaining = self.torrent_owners();
                let engine = transfer_engine
                    .as_ref()
                    .filter(|(id, _)| *id == removed.id)
                    .map(|(_, engine)| engine.clone())
                    .or_else(crate::torrent::engine);
                let result = if let Some(engine) = engine {
                    for owner in &remaining {
                        engine.retain_download(owner.clone());
                    }
                    engine.remove_retained(&removed.id).map(|_| ())
                } else if let Some(owner) = torrent_owner(&removed, &self.inner.root) {
                    crate::torrent::remove_download_files(&owner, &remaining)
                } else {
                    Ok(())
                };
                if let Err(error) = result {
                    let mut state = self.inner.state();
                    let mut restored = removed;
                    restored.error = Some(error);
                    if !matches!(restored.phase, DownloadPhase::Completed) {
                        restored.phase = DownloadPhase::Failed;
                    }
                    state.manifest.jobs.push(restored);
                    persist_manifest(&state.manifest);
                    self.bump_revision(&mut state);
                }
            } else if !self
                .inner
                .state()
                .active
                .as_ref()
                .is_some_and(|active| active.id == removed.id)
            {
                // A live HTTP worker owns deferred cleanup after cancellation.
                self.remove_artifacts(&removed);
            }
        }
        self.schedule_next();
    }

    /// Run only on the UI authority thread. Both locks are nonblocking; no
    /// watched/playback/profile action can interleave between check and claim,
    /// and an IO-owning coordinator worker can never stall the UI here.
    pub(super) fn try_claim_watched_removals(
        &self,
        shared: &profile_session::SessionState,
        series_id: &str,
        episode_ids: &[String],
    ) -> Result<Option<PendingRemoval>, ()> {
        let mut downloads = match self.inner.state.try_lock() {
            Ok(state) => state,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Err(()),
        };
        // Resolve the captured UI profile at the operation boundary, including
        // its epoch/session identity; never retain a raw old Shared allocation.
        let state = shared.try_lock().map_err(|_| ())?;
        let (episodes, playing) = watched_download_cleanup_targets(&state, series_id, episode_ids);
        let ids =
            watched_download_removal_ids(&downloads, series_id, &episodes, playing.as_deref());
        Ok(self.claim_removals(&mut downloads, &ids))
    }

    /// The Downloads page's "Delete watched": claims the confirmed downloads
    /// that are still watched and not playing, under the same two locks.
    pub(super) fn try_claim_confirmed_watched(
        &self,
        shared: &profile_session::SessionState,
        confirmed: &HashSet<String>,
    ) -> Result<Option<PendingRemoval>, ()> {
        let mut downloads = match self.inner.state.try_lock() {
            Ok(state) => state,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Err(()),
        };
        let state = shared.try_lock().map_err(|_| ())?;
        let ids = downloads
            .manifest
            .jobs
            .iter()
            .filter(|job| confirmed.contains(&job.id))
            .filter(|job| downloads_page::usage::watched_and_idle(&state, job))
            .map(|job| job.id.clone())
            .collect();
        Ok(self.claim_removals(&mut downloads, &ids))
    }

    #[cfg(test)]
    pub(super) fn remove_for_watched_episode(
        &self,
        series_id: &str,
        episode_id: &str,
        playing_episode: bool,
    ) -> bool {
        self.remove_for_watched_episodes(
            series_id,
            &HashSet::from([episode_id.to_owned()]),
            playing_episode.then_some(episode_id),
        )
    }

    #[cfg(test)]
    pub(super) fn remove_for_watched_episodes(
        &self,
        series_id: &str,
        episode_ids: &HashSet<String>,
        playing_episode: Option<&str>,
    ) -> bool {
        let pending = {
            let mut state = self.inner.state();
            let ids = watched_download_removal_ids(&state, series_id, episode_ids, playing_episode);
            self.claim_removals(&mut state, &ids)
        };
        let Some(pending) = pending else { return false };
        self.finish_removals(pending);
        true
    }

    pub(super) fn remove_artifacts(&self, job: &DownloadJob) {
        if matches!(job.source, JobSource::Torrent { .. }) {
            return;
        }
        let path = job
            .artifact_path
            .clone()
            .unwrap_or_else(|| self.http_destination(job));
        self.remove_owned_path(&path);
    }

    pub(super) fn remove_artifacts_for_id(&self, id: &str) {
        self.remove_owned_dir(&self.inner.root.join("http").join(id));
    }

    fn remove_owned_path(&self, path: &Path) {
        let root = canonical_for_root(&self.inner.root);
        let parent = path.parent().unwrap_or(path).to_path_buf();
        for target in [path.to_path_buf(), part_path(path), parent] {
            if !canonical_for_root(&target).starts_with(&root) {
                continue;
            }
            if target.is_dir() {
                let _ = std::fs::remove_dir_all(target);
            } else {
                let _ = std::fs::remove_file(target);
            }
        }
    }

    fn remove_owned_dir(&self, path: &Path) {
        let root = canonical_for_root(&self.inner.root);
        if canonical_for_root(path).starts_with(&root) {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}
