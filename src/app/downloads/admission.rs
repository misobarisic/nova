//! Whether a download may write: free space, budgets and Smart download owners.
use super::*;

/// Refresh actual physical bytes before admission/restart. Torrent bundles are
/// charged by directory once, including boundary pieces and sibling files.
#[derive(Default)]
pub(super) struct AccountingChanges {
    pub(super) numeric: bool,
    pub(super) completed: bool,
    pub(super) presentation: bool,
    pub(super) transfers: Vec<TransferUpdate>,
}

pub(super) fn refresh_physical_accounting(jobs: &mut [DownloadJob]) -> AccountingChanges {
    refresh_physical_accounting_with(jobs, crate::torrent::physical_bytes)
}

pub(super) fn refresh_physical_accounting_with(
    jobs: &mut [DownloadJob],
    mut physical_bytes: impl FnMut(&Path) -> u64,
) -> AccountingChanges {
    // Paths already belong to the manifest. Share one observation per distinct
    // path only within this pass; later admissions must observe the disk again.
    // Do not canonicalize here or collapse aliases with different path identity.
    let mut measured: HashMap<&Path, u64> = HashMap::new();
    let mut changes = AccountingChanges::default();
    for job in jobs {
        if job.offline.manual_keep {
            continue;
        }
        let previous = job.bytes_downloaded;
        let directory = job
            .torrent_directory
            .as_deref()
            .or_else(|| job.artifact_path.as_deref().and_then(Path::parent));
        if let Some(directory) = directory {
            job.bytes_downloaded = *measured
                .entry(directory)
                .or_insert_with(|| physical_bytes(directory));
        } else if job.artifact_path.is_some() {
            // A path without a parent previously reset the accounting to zero.
            job.bytes_downloaded = 0;
        }
        if previous != job.bytes_downloaded {
            changes.numeric = true;
            if job.phase == DownloadPhase::Completed {
                changes.completed = true;
                // Known totals fix the completed row size. Bundle accounting
                // growth then changes the safety ledger, not presentation.
                changes.presentation |= job.total_bytes.is_none();
            } else {
                changes.transfers.push(TransferUpdate::capture(job));
            }
        }
    }
    changes
}

pub(super) fn projected_write_bytes(physical: u64, logical_next: u64, incoming: u64) -> u64 {
    // Replacement HLS segments coexist with old assets and partials. Logical
    // presentation progress alone cannot describe their peak allocation.
    let allocation = incoming.saturating_add(4095) / 4096 * 4096;
    logical_next
        .max(physical.saturating_add(allocation))
        .saturating_add(8192)
}

/// Free and total bytes of the disk that holds the downloads.
#[cfg(not(test))]
fn download_capacity(root: &Path) -> Option<(u64, u64)> {
    crate::download::filesystem_capacity(root)
}

/// Tests get a roomy disk, so a full development machine cannot fail them.
#[cfg(test)]
fn download_capacity(root: &Path) -> Option<(u64, u64)> {
    use crate::download::offline::GIB;
    crate::download::filesystem_capacity(root).map(|_| (100 * GIB, 200 * GIB))
}

impl DownloadCoordinator {
    pub(in crate::app) fn available_bytes(&self) -> Option<u64> {
        crate::download::available_bytes(&self.inner.root)
    }

    #[cfg(target_os = "android")]
    pub(in crate::app) fn pause_background_smart(&self) {
        let mut state = self.inner.state();
        for job in &mut state.manifest.jobs {
            if job.offline.automatic()
                && matches!(
                    job.phase,
                    DownloadPhase::Queued | DownloadPhase::Resolving | DownloadPhase::Downloading
                )
            {
                job.phase = DownloadPhase::Paused;
                job.offline.pause_reason = Some(crate::download::offline::PauseReason::Background);
            }
        }
        if let Some(active) = &state.active
            && state
                .manifest
                .jobs
                .iter()
                .any(|job| job.id == active.id && job.offline.automatic())
        {
            active.cancel.cancel();
            active.torrent_cancel.store(true, Ordering::Release);
        }
        persist_manifest(&state.manifest);
        self.bump_revision(&mut state);
    }

    pub(in crate::app) fn attach_smart_owner(
        &self,
        id: &str,
        owner: crate::download::offline::Owner,
    ) {
        let mut state = self.inner.state();
        if let Some(job) = state.manifest.jobs.iter_mut().find(|j| j.id == id)
            && job.offline.owners.insert(owner)
        {
            persist_manifest(&state.manifest);
            self.bump_revision(&mut state);
        }
    }
    pub(in crate::app) fn keep_removed_policy(
        &self,
        owner: &crate::download::offline::Owner,
        keep: bool,
        playing: Option<&str>,
    ) {
        let mut state = self.inner.state();
        let remove = detach_policy_jobs(&mut state, owner, keep, playing);
        let pending = self.claim_removals(&mut state, &remove);
        persist_manifest(&state.manifest);
        self.bump_revision(&mut state);
        drop(state);
        if let Some(pending) = pending {
            self.finish_removals(pending);
        }
    }

    pub(in crate::app) fn smart_admit(
        &self,
        request: NewDownload,
        resolver: Option<ResolverDownload>,
        owner: crate::download::offline::Owner,
        estimate: Option<u64>,
    ) -> Result<String, crate::download::offline::PauseReason> {
        use crate::download::offline::{JobOwnership, Ledger, PauseReason};
        let _device = smart_offline::device_guard();
        // Revalidate after slow source lookup, then serialize physical admission.
        if !smart_offline::owner_wants(
            &owner,
            &request.media_type,
            &request.media_id,
            &request.request_id,
            &request.source_owner,
        ) || !smart_offline::source_revision_matches(&owner, &request.source_revision)
        {
            return Err(PauseReason::Disabled);
        }
        let device = smart_offline::read_device().map_err(|_| PauseReason::Disabled)?;
        if smart_offline::owner_suppressed(&device, &owner, &request.request_id) {
            return Err(PauseReason::Disabled);
        }
        if let Some(reason) = device.environmental_pause(smart_offline::environment()) {
            return Err(reason);
        }
        // See `headless_deferred`.
        if resolver.is_some() && !self.inner.foreground.load(Ordering::Acquire) {
            return Err(PauseReason::Background);
        }
        let mut state = self.inner.state();
        if state.active.as_ref().is_some_and(|active| {
            state.manifest.jobs.iter().any(|job| {
                job.id == active.id
                    && job.media_type == request.media_type
                    && job.media_id == request.media_id
                    && job.request_id == request.request_id
                    && job.phase == DownloadPhase::Failed
            })
        }) {
            // A cancelled worker still owns its old source and files until
            // finish releases the slot. Do not refresh underneath that worker.
            return Err(PauseReason::Background);
        }
        if let Some(previous) = state
            .manifest
            .jobs
            .iter()
            .find(|job| {
                job.media_type == request.media_type
                    && job.media_id == request.media_id
                    && job.request_id == request.request_id
                    && job.offline.automatic()
                    && job.phase == DownloadPhase::Failed
                    && job.offline.retry_at.is_some_and(|at| at <= now_secs())
                    && job.source != request.source
                    && (matches!(job.source, JobSource::Torrent { .. })
                        || matches!(request.source, JobSource::Torrent { .. }))
            })
            .cloned()
        {
            estimate.ok_or(PauseReason::NeedsSource)?;
            // A different bundle cannot inherit the old torrent directory or
            // artifact accounting. Use normal shared-owner cleanup before
            // admitting its replacement, and revalidate after releasing locks.
            let pending = self
                .claim_removals(&mut state, &HashSet::from([previous.id.clone()]))
                .ok_or(PauseReason::NeedsSource)?;
            drop(state);
            drop(_device);
            self.finish_removals(pending);
            if self.job(&previous.id).is_some() {
                return Err(PauseReason::NeedsSource);
            }
            let id = self.smart_admit(request, resolver, owner, estimate)?;
            for owner in previous.offline.owners {
                self.attach_smart_owner(&id, owner);
            }
            return Ok(id);
        }
        let changes = refresh_physical_accounting(&mut state.manifest.jobs);
        self.publish_accounting(&mut state, changes);
        let ledger = Ledger::from_jobs(&state.manifest.jobs);
        let estimate_cap = estimate
            .and_then(|n| n.checked_add(n / 20))
            .and_then(|n| n.checked_add(16 * 1024 * 1024));
        if let Some(job) = state.manifest.jobs.iter_mut().find(|job| {
            job.media_type == request.media_type
                && job.media_id == request.media_id
                && job.request_id == request.request_id
        }) {
            let id = job.id.clone();
            if job.phase == DownloadPhase::Failed
                && job.offline.retry_at.is_some_and(|at| at <= now_secs())
            {
                let cap = estimate_cap.ok_or(PauseReason::NeedsSource)?;
                if ledger.automatic_bytes.saturating_add(ledger.outstanding)
                    > device.allowance_bytes
                {
                    return Err(PauseReason::Budget);
                }
                if cap > job.offline.reserved_bytes {
                    let (free, capacity) =
                        download_capacity(&self.inner.root).ok_or(PauseReason::FreeSpace)?;
                    let extra = ledger.admit(
                        Some(cap - job.offline.reserved_bytes),
                        &device,
                        free,
                        capacity,
                    )?;
                    job.offline.reserved_bytes = job.offline.reserved_bytes.saturating_add(extra);
                }
                job.offline.owners.insert(owner);
                job.source = request.source;
                job.offline.source_revision = request.source_revision;
                job.offline.source_owner = request.source_owner;
                job.offline.pause_reason = None;
                job.phase = DownloadPhase::Queued;
                if let Some(resolver) = resolver {
                    state.resolvers.insert(id.clone(), resolver);
                }
            } else {
                job.offline.owners.insert(owner);
            }
            persist_manifest(&state.manifest);
            self.bump_revision(&mut state);
            drop(state);
            self.schedule_next();
            return Ok(id);
        }
        if state.manifest.jobs.iter().any(|job| {
            job.source == request.source
                && (job.media_type != request.media_type
                    || job.media_id != request.media_id
                    || job.request_id != request.request_id)
        }) {
            return Err(PauseReason::NeedsSource);
        }
        let device = smart_offline::read_device().map_err(|_| PauseReason::Disabled)?;
        if let Some(reason) = device.environmental_pause(smart_offline::environment()) {
            return Err(reason);
        }
        let (free, capacity) = download_capacity(&self.inner.root).ok_or(PauseReason::FreeSpace)?;
        let changes = refresh_physical_accounting(&mut state.manifest.jobs);
        self.publish_accounting(&mut state, changes);
        let mut reserved = Ledger::from_jobs(&state.manifest.jobs).admit(
            estimate.map(|n| n.saturating_add(16 * 1024 * 1024)),
            &device,
            free,
            capacity,
        )?;
        let torrent_directory = match &request.source {
            JobSource::Torrent { info_hash, .. } => Some(crate::torrent::download_directory(
                info_hash,
                &self.inner.root.join("torrents"),
                None,
            )),
            _ => None,
        };
        if let Some(directory) = &torrent_directory {
            let previous = state
                .manifest
                .jobs
                .iter()
                .filter(|j| j.torrent_directory.as_ref() == Some(directory))
                .map(|j| j.offline.reserved_bytes)
                .max()
                .unwrap_or(0);
            reserved = reserved.saturating_add(previous);
            for sibling in &mut state.manifest.jobs {
                if sibling.torrent_directory.as_ref() == Some(directory)
                    && !sibling.offline.manual_keep
                {
                    sibling.offline.reserved_bytes = reserved;
                }
            }
        }
        let id = format!(
            "download-{:016x}",
            self.inner.next_id.fetch_add(1, Ordering::Relaxed)
        );
        let mut job = DownloadJob::new(id.clone(), request.source);
        job.media_type = request.media_type;
        job.media_id = request.media_id;
        job.request_id = request.request_id;
        job.title = request.title;
        job.year = (!request.year.is_empty()).then_some(request.year);
        job.display = request.display;
        job.addon = request.addon;
        job.offline = JobOwnership {
            manual_keep: false,
            manual_origin: false,
            owners: std::collections::BTreeSet::from([owner]),
            reserved_bytes: reserved,
            source_owner: request.source_owner,
            source_revision: request.source_revision,
            ..Default::default()
        };
        job.torrent_directory = torrent_directory;
        job.intro_request =
            intro_skip::download_request(&job.media_type, &job.media_id, &job.request_id);
        job.file_name = Some(job_file_name(&job));
        if job.source.is_http() {
            job.artifact_path = Some(self.inner.root.join("http").join(&job.id).join(
                artifact_filename(&job.id, job.file_name.as_deref().unwrap_or_default()),
            ));
        }
        if let Some(resolver) = resolver {
            state.resolvers.insert(id.clone(), resolver);
        }
        state.manifest.jobs.push(job);
        persist_manifest(&state.manifest);
        self.bump_revision(&mut state);
        drop(state);
        self.schedule_next();
        Ok(id)
    }

    pub(super) fn smart_byte_admission(&self, id: &str, next: u64) -> bool {
        self.smart_write_admission(id, next, 0)
    }

    pub(super) fn smart_write_admission(&self, id: &str, next: u64, incoming: u64) -> bool {
        self.write_admission(id, next, incoming, true)
    }

    /// Per-chunk admission for an automatic transfer. The reservation check is
    /// cheap and runs on every chunk; ownership, policy, directory sizes and
    /// free space are re-read at most once a second or every 8 MiB, since
    /// they cost storage reads, JSON parsing and directory walks under the
    /// coordinator lock the UI also takes.
    pub(super) fn throttled_write_admission(
        &self,
        id: &str,
        next: u64,
        incoming: u64,
        last_full: &Mutex<Option<(Instant, u64)>>,
    ) -> bool {
        const FULL_EVERY: Duration = Duration::from_secs(1);
        const FULL_EVERY_BYTES: u64 = 8 * 1024 * 1024;
        let full = {
            let mut last = last_full.lock().unwrap_or_else(|e| e.into_inner());
            let due = last.is_none_or(|(at, bytes)| {
                at.elapsed() >= FULL_EVERY || next.saturating_sub(bytes) >= FULL_EVERY_BYTES
            });
            if due {
                *last = Some((Instant::now(), next));
            }
            due
        };
        self.write_admission(id, next, incoming, full)
    }

    fn write_admission(&self, id: &str, next: u64, incoming: u64, full: bool) -> bool {
        use crate::download::offline::{GIB, Ledger, PauseReason};
        let mut state = self.inner.state();
        let Some(index) = state.manifest.jobs.iter().position(|j| j.id == id) else {
            return false;
        };
        if full {
            let changes = refresh_physical_accounting(&mut state.manifest.jobs);
            self.publish_accounting(&mut state, changes);
        }
        let job = &state.manifest.jobs[index];
        if job.offline.manual_keep {
            return true;
        }
        let next = projected_write_bytes(job.bytes_downloaded, next, incoming);
        let mut reason = None;
        if next > job.offline.reserved_bytes {
            reason = Some(PauseReason::Budget);
        }
        if full {
            if reason.is_none() {
                reason = smart_offline::job_pause(job);
            }
            if let (Ok(device), Some((free, capacity))) = (
                smart_offline::read_device(),
                download_capacity(&self.inner.root),
            ) {
                let ledger = Ledger::from_jobs(&state.manifest.jobs);
                if ledger
                    .automatic_bytes
                    .saturating_sub(job.bytes_downloaded)
                    .saturating_add(next)
                    > device.allowance_bytes
                {
                    reason = Some(PauseReason::Budget);
                }
                if free.saturating_sub(next.saturating_sub(job.bytes_downloaded))
                    < GIB.max(capacity / 20)
                {
                    reason = Some(PauseReason::FreeSpace);
                }
            } else {
                reason = Some(PauseReason::FreeSpace);
            }
        }
        if let Some(reason) = reason {
            let job = &mut state.manifest.jobs[index];
            job.phase = DownloadPhase::Paused;
            job.offline.pause_reason = Some(reason);
            persist_manifest(&state.manifest);
            self.bump_revision(&mut state);
            return false;
        }
        true
    }

    pub(in crate::app) fn reconcile_smart_owners(
        &self,
        wanted: &HashSet<(crate::download::offline::Owner, String)>,
        playing: Option<&str>,
        cleanup: bool,
    ) {
        use crate::download::offline::PauseReason;
        // One file check per completed job: done before taking the lock the
        // UI tick shares, not while holding it.
        let completed = {
            let state = self.inner.state();
            state
                .manifest
                .jobs
                .iter()
                .filter(|job| job.phase == DownloadPhase::Completed)
                .filter_map(|job| Some((job.id.clone(), job.artifact_path.clone()?)))
                .collect::<Vec<_>>()
        };
        let missing = completed
            .into_iter()
            .filter(|(_, path)| !path.is_file())
            .collect::<HashMap<_, _>>();
        let mut state = self.inner.state();
        let before = state.manifest.clone();
        let mut remove = HashSet::new();
        let foreground = self.inner.foreground.load(Ordering::Acquire);
        for job in &mut state.manifest.jobs {
            if job.phase == DownloadPhase::Completed
                && job
                    .artifact_path
                    .as_ref()
                    .is_none_or(|path| missing.get(&job.id) == Some(path))
            {
                job.phase = DownloadPhase::Failed;
                job.error = Some("Downloaded file is missing.".into());
                if job.offline.automatic() {
                    job.offline.retry_at = Some(now_secs());
                }
            }
            let keep_removed = job
                .offline
                .owners
                .iter()
                .any(smart_offline::removed_rule_keeps_file);
            job.offline
                .owners
                .retain(|owner| wanted.contains(&(owner.clone(), job.request_id.clone())));
            if job.offline.owners.is_empty() && !job.offline.manual_keep {
                if keep_removed && job.phase == DownloadPhase::Completed {
                    job.offline.manual_keep = true;
                    job.offline.pinned = true;
                    continue;
                }
                if job.phase != DownloadPhase::Completed
                    || cleanup && playing != Some(job.id.as_str())
                {
                    remove.insert(job.id.clone());
                }
            } else if job.offline.automatic() {
                let reason = smart_offline::job_pause(job).or_else(|| {
                    headless_deferred(foreground, job).then_some(PauseReason::Background)
                });
                if let Some(reason) = reason {
                    if !matches!(job.phase, DownloadPhase::Completed | DownloadPhase::Failed)
                        && job.offline.pause_reason != Some(PauseReason::User)
                    {
                        job.phase = DownloadPhase::Paused;
                        job.offline.pause_reason = Some(reason);
                    }
                } else if job.phase == DownloadPhase::Paused
                    && job.offline.pause_reason.as_ref().is_some_and(|reason| {
                        !matches!(
                            reason,
                            PauseReason::User
                                | PauseReason::Budget
                                | PauseReason::FreeSpace
                                | PauseReason::NeedsSource
                        )
                    })
                {
                    job.phase = DownloadPhase::Queued;
                    job.offline.pause_reason = None;
                }
            }
        }
        if let Some(active) = &state.active
            && state
                .manifest
                .jobs
                .iter()
                .any(|j| j.id == active.id && j.phase == DownloadPhase::Paused)
        {
            active.cancel.cancel();
            active.torrent_cancel.store(true, Ordering::Release);
        }
        let pending = self.claim_removals(&mut state, &remove);
        if state.manifest != before {
            persist_manifest(&state.manifest);
            self.bump_revision(&mut state);
        }
        drop(state);
        if let Some(pending) = pending {
            self.finish_removals(pending);
        }
        self.schedule_next();
    }
}
