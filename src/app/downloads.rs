use super::*;

#[cfg(test)]
use crate::app::profiles::thread;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use crate::download::{
    CancellationToken, DownloadIntroTimings, DownloadJob, DownloadManifest, DownloadOutcome,
    DownloadPhase, DownloadProgress, DownloadSource as JobSource, artifact_filename, format_bytes,
    format_percent, part_path, sanitize_filename,
};
use crate::torrent::TorrentStats;
use nova_config::DownloadSettings;

mod actions;
mod admission;
mod labels;
mod manifest;
mod removal;
mod workers;

pub(super) use actions::stream_source_downloadable;
use actions::*;
use admission::*;
pub(super) use manifest::persisted_torrent_owners;
use manifest::*;
pub(crate) use manifest::{read_download_settings, write_download_settings};

const RESOLVER_DOWNLOAD_PREFIX: &str = "nova-resolver:";
const RESOLVER_RESELECT: &str =
    "Reload streams and select Download again to refresh this download.";

type ResolverCancellation = Arc<dyn Fn() -> bool + Send + Sync>;
type ResolveDownload = dyn Fn(
        &str,
        Duration,
        ResolverCancellation,
    ) -> Result<nova_providers::ResolvedProviderStream, nova_providers::ProviderResolveError>
    + Send
    + Sync;
#[derive(Clone)]
pub(super) struct ResolverDownload {
    token: String,
    resolve: Arc<ResolveDownload>,
    /// Only provider configuration changes invalidate an already queued
    /// download. Navigation may continue while the captured episode transfers.
    is_current: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl ResolverDownload {
    pub(super) fn for_offline(
        token: String,
        resolve: impl Fn(
            &str,
            Duration,
            ResolverCancellation,
        ) -> Result<
            nova_providers::ResolvedProviderStream,
            nova_providers::ProviderResolveError,
        > + Send
        + Sync
        + 'static,
        is_current: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self {
            token,
            resolve: Arc::new(resolve),
            is_current,
        }
    }
}

fn is_resolver_download(job: &DownloadJob) -> bool {
    job.source
        .url()
        .is_some_and(|url| url.starts_with(RESOLVER_DOWNLOAD_PREFIX))
}

/// Resolver-backed transfers restart from byte 0 on every resume (their
/// resolved URLs are private and short-lived) and the resolver lives only in
/// the process that looked it up. A headless Android window lasts 90 s, so it
/// could only discard partial work each time: these wait for the app.
fn headless_deferred(foreground: bool, job: &DownloadJob) -> bool {
    !foreground && job.offline.automatic() && is_resolver_download(job)
}

/// UI identities carry a request generation to reject stale clicks. Download
/// identities must survive a reload; the provider's hash already incorporates
/// its owner, request and result. Accept only that internal identity format.
fn resolver_download_source(stream_id: &str) -> Option<JobSource> {
    let (generation, identity) = stream_id.split_once(':')?;
    generation.parse::<u64>().ok()?;
    let hash = identity.strip_prefix("stream-")?;
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(JobSource::http(format!(
        "{RESOLVER_DOWNLOAD_PREFIX}{identity}"
    )))
}

const DOWNLOADS_KEY: &str = "downloads:v1";
const DOWNLOAD_SETTINGS_KEY: &str = "download_settings";
const DOWNLOAD_CORRUPT_PREFIX: &str = "downloads:v1.corrupt.";
/// A torrent that reports neither progress nor a non-zero rate for this long
/// is treated as stalled and failed, so it cannot pin the single download
/// slot (and every queued job behind it) forever.
const TORRENT_STALL_SECS: u64 = 10 * 60;

#[derive(Clone)]
pub(crate) struct DownloadCoordinator {
    inner: Arc<DownloadInner>,
}

pub(super) struct NewDownload {
    pub(super) media_type: String,
    pub(super) media_id: String,
    pub(super) request_id: String,
    pub(super) title: String,
    pub(super) year: String,
    pub(super) display: String,
    pub(super) addon: String,
    pub(super) source: JobSource,
    pub(super) source_owner: String,
    pub(super) source_revision: String,
}

struct PendingRemoval {
    jobs: Vec<DownloadJob>,
    transfer_engine: Option<(String, Arc<crate::torrent::TorrentEngine>)>,
}

struct ArtifactObservation {
    kind: String,
    title: String,
    episode: String,
    path: Option<PathBuf>,
    usable: bool,
}

impl ArtifactObservation {
    fn same_artifact(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.title == other.title
            && self.episode == other.episode
            && self.path == other.path
    }
}

/// The existing semantic signal is also the page's structural authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DownloadRevisions {
    pub structure: u64,
    pub progress: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TransferUpdate {
    pub id: String,
    pub phase: DownloadPhase,
    pub bytes_downloaded: u64,
    pub total_bytes: Option<u64>,
    pub bytes_per_second: u64,
    pub resource_progress: Option<(u64, u64)>,
}
impl TransferUpdate {
    fn capture(job: &DownloadJob) -> Self {
        Self {
            id: job.id.clone(),
            phase: job.phase,
            bytes_downloaded: job.bytes_downloaded,
            total_bytes: job.total_bytes,
            bytes_per_second: job.bytes_per_second,
            resource_progress: job.resource_progress,
        }
    }
    pub(super) fn apply(&self, job: &mut DownloadJob) {
        job.bytes_downloaded = self.bytes_downloaded;
        job.total_bytes = self.total_bytes;
        job.bytes_per_second = self.bytes_per_second;
        job.resource_progress = self.resource_progress;
    }
    pub(super) fn status_text(&self) -> String {
        debug_assert_eq!(self.phase, DownloadPhase::Downloading);
        DownloadCoordinator::status_text(&DownloadJob {
            phase: self.phase,
            bytes_downloaded: self.bytes_downloaded,
            total_bytes: self.total_bytes,
            bytes_per_second: self.bytes_per_second,
            resource_progress: self.resource_progress,
            ..Default::default()
        })
    }
    pub(super) fn progress_fraction(&self) -> f32 {
        DownloadCoordinator::progress_fraction(&DownloadJob {
            bytes_downloaded: self.bytes_downloaded,
            total_bytes: self.total_bytes,
            resource_progress: self.resource_progress,
            ..Default::default()
        })
    }
}
pub(super) struct DownloadProjectionSnapshot {
    pub revisions: DownloadRevisions,
    pub jobs: Option<Vec<DownloadJob>>,
    pub transfers: Vec<TransferUpdate>,
}

struct DownloadInner {
    root: PathBuf,
    state: Mutex<DownloadState>,
    next_id: AtomicU64,
    revision: AtomicU64,
    semantic_revision: AtomicU64,
    observed_artifacts: Mutex<HashMap<String, ArtifactObservation>>,
    #[cfg(test)]
    planner_invalidations: AtomicU64,
    foreground: AtomicBool,
}

impl DownloadInner {
    /// Lock the state, ignoring poisoning. A panic in one worker must not
    /// wedge every later download operation behind a poisoned mutex.
    fn state(&self) -> std::sync::MutexGuard<'_, DownloadState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

struct DownloadState {
    manifest: DownloadManifest,
    active: Option<ActiveDownload>,
    last_persist: Instant,
    resolvers: HashMap<String, ResolverDownload>,
    transfer_structure: u64,
    transfer_updates: HashMap<String, (u64, TransferUpdate)>,
}

#[derive(Clone)]
struct ActiveDownload {
    id: String,
    torrent_engine: Option<Arc<crate::torrent::TorrentEngine>>,
    cancel: CancellationToken,
    torrent_cancel: Arc<AtomicBool>,
    remove: Arc<AtomicBool>,
    /// Set by the worker's drop guard when its thread ends (normal return or
    /// panic unwind). If it is set while `state.active` still names the same
    /// job, the worker died without finalizing: the tick reaps it so the
    /// queue cannot stay stuck behind a dead transfer.
    finished: Arc<AtomicBool>,
}

/// Drop guard marking a worker as ended, including on panic unwind.
struct WorkerDone(Arc<AtomicBool>);

impl Drop for WorkerDone {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn same_download_identity(job: &DownloadJob, snapshot: &DownloadJob) -> bool {
    job.id == snapshot.id
        && job.created_at == snapshot.created_at
        && job.source == snapshot.source
        && job.intro_request == snapshot.intro_request
        && job.artifact_path == snapshot.artifact_path
        && job.media_type == snapshot.media_type
        && job.media_id == snapshot.media_id
        && job.request_id == snapshot.request_id
}

fn completed_snapshot_matches(job: &DownloadJob, snapshot: &DownloadJob) -> bool {
    job.phase == DownloadPhase::Completed
        && snapshot.phase == DownloadPhase::Completed
        && same_download_identity(job, snapshot)
}

fn detach_policy_jobs(
    state: &mut DownloadState,
    owner: &crate::download::offline::Owner,
    keep: bool,
    playing: Option<&str>,
) -> HashSet<String> {
    let mut remove = HashSet::new();
    for job in &mut state.manifest.jobs {
        if job.offline.owners.remove(owner)
            && job.offline.owners.is_empty()
            && !job.offline.manual_keep
        {
            if keep && job.phase == DownloadPhase::Completed {
                job.offline.manual_keep = true;
            } else if playing != Some(job.id.as_str()) {
                remove.insert(job.id.clone());
            }
        }
    }
    remove
}

impl DownloadCoordinator {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self::new_mode(root, true)
    }
    #[cfg(target_os = "android")]
    pub(super) fn new_headless(root: PathBuf) -> Self {
        Self::new_mode(root, false)
    }
    #[cfg(target_os = "android")]
    pub(super) fn foreground_attached(&self) -> bool {
        self.inner.foreground.load(Ordering::Acquire)
    }
    fn new_mode(root: PathBuf, foreground: bool) -> Self {
        if let Err(error) = std::fs::create_dir_all(&root) {
            eprintln!("nova downloads: cannot create {}: {error}", root.display());
        }
        let root = std::fs::canonicalize(&root).unwrap_or(root);
        static COORDINATORS: std::sync::OnceLock<
            Mutex<HashMap<PathBuf, std::sync::Weak<DownloadInner>>>,
        > = std::sync::OnceLock::new();
        let mut registry = COORDINATORS.get_or_init(Mutex::default).lock().unwrap();
        if let Some(inner) = registry.get(&root).and_then(std::sync::Weak::upgrade) {
            if foreground {
                inner.foreground.store(true, Ordering::Release);
            }
            return Self { inner };
        }

        let manifest = load_manifest(&root);
        log_corrupt_manifest_backups();
        // A removed row can still own asynchronous file/torrent cleanup after
        // leaving the manifest. Continue above every restored generated ID so
        // a new job never takes that cleanup's identity or artifact directory.
        let next_id = manifest
            .jobs
            .iter()
            .filter_map(|job| {
                job.id
                    .strip_prefix("download-")
                    .filter(|suffix| suffix.len() == 16)
                    .and_then(|suffix| u64::from_str_radix(suffix, 16).ok())
            })
            .max()
            .map_or(1, |id| id.saturating_add(1));
        let coordinator = Self {
            inner: Arc::new(DownloadInner {
                root,
                state: Mutex::new(DownloadState {
                    manifest,
                    active: None,
                    last_persist: Instant::now(),
                    resolvers: HashMap::new(),
                    transfer_structure: 0,
                    transfer_updates: HashMap::new(),
                }),
                next_id: AtomicU64::new(next_id),
                revision: AtomicU64::new(0),
                semantic_revision: AtomicU64::new(0),
                observed_artifacts: Mutex::new(HashMap::new()),
                #[cfg(test)]
                planner_invalidations: AtomicU64::new(0),
                foreground: AtomicBool::new(foreground),
            }),
        };
        registry.insert(
            coordinator.inner.root.clone(),
            Arc::downgrade(&coordinator.inner),
        );
        coordinator.persist();
        coordinator
    }

    pub(crate) fn jobs(&self) -> Vec<DownloadJob> {
        self.inner.state().manifest.jobs.clone()
    }

    /// A playback worker can reuse only the completed artifact it inspected.
    pub(crate) fn cached_intro(&self, snapshot: &DownloadJob) -> Option<DownloadIntroTimings> {
        let timings = {
            let state = self.inner.state();
            let job = state
                .manifest
                .jobs
                .iter()
                .find(|job| completed_snapshot_matches(job, snapshot))?;
            job.intro_timings.clone()?
        };
        timings
            .matches_path(snapshot.artifact_path.as_deref()?)
            .then_some(timings)
    }

    /// Online playback may upgrade an older download, but neither removal nor
    /// ID reuse may be undone by the response arriving afterward.
    pub(crate) fn retain_intro(
        &self,
        snapshot: &DownloadJob,
        timings: DownloadIntroTimings,
    ) -> bool {
        let Some(path) = snapshot.artifact_path.as_deref() else {
            return false;
        };
        if !timings.matches_path(path) {
            return false;
        }
        let mut state = self.inner.state();
        let Some(job) = state
            .manifest
            .jobs
            .iter_mut()
            .find(|job| completed_snapshot_matches(job, snapshot))
        else {
            return false;
        };
        if !timings.matches_path(path) {
            return false;
        }
        if job.intro_timings.as_ref() == Some(&timings) {
            return true;
        }
        job.intro_timings = Some(timings);
        job.updated_at = crate::download::unix_timestamp();
        persist_manifest(&state.manifest);
        self.bump_revision(&mut state);
        true
    }

    pub(crate) fn torrent_owners(&self) -> Vec<crate::torrent::RetainedDownload> {
        torrent_owners(&self.inner.state().manifest, &self.inner.root)
    }

    pub(crate) fn start(&self) {
        self.schedule_next();
    }

    fn cancel_stale_resolvers(&self) {
        let pending: Vec<_> = {
            let state = self.inner.state();
            state
                .manifest
                .jobs
                .iter()
                .filter(|job| {
                    matches!(
                        job.phase,
                        DownloadPhase::Queued
                            | DownloadPhase::Resolving
                            | DownloadPhase::Downloading
                    )
                })
                .filter_map(|job| {
                    state
                        .resolvers
                        .get(&job.id)
                        .map(|resolver| (job.id.clone(), resolver.clone()))
                })
                .collect()
        };
        // Owner guards inspect retained provider/backend state; never hold the
        // coordinator lock while checking ownership or durable membership.
        for (id, resolver) in pending {
            if (resolver.is_current)() {
                continue;
            }
            let mut state = self.inner.state();
            if let Some(active) = state.active.as_ref().filter(|active| active.id == id) {
                active.cancel.cancel();
            }
            if let Some(job) = state.manifest.jobs.iter_mut().find(|job| job.id == id) {
                job.phase = DownloadPhase::Failed;
                job.error = Some(RESOLVER_RESELECT.into());
                job.bytes_per_second = 0;
                persist_manifest(&state.manifest);
                self.bump_revision(&mut state);
            }
        }
    }

    pub(crate) fn revision(&self) -> u64 {
        self.inner.revision.load(Ordering::Acquire)
    }

    /// Planning and search inputs, excluding byte/rate-only progress. Every
    /// structural, authority, ownership or phase mutation advances this signal.
    pub(crate) fn semantic_revision(&self) -> u64 {
        self.inner.semantic_revision.load(Ordering::Acquire)
    }

    /// Capture revisions and plain data under the same coordinator lock. Byte
    /// ticks visit only changed numeric transfer records and never clone completed jobs.
    pub(super) fn projection_snapshot(
        &self,
        structure: Option<u64>,
        progress: u64,
    ) -> DownloadProjectionSnapshot {
        let state = self.inner.state();
        let revisions = DownloadRevisions {
            structure: self.semantic_revision(),
            progress: self.revision(),
        };
        let full = structure != Some(revisions.structure);
        let jobs = full.then(|| state.manifest.jobs.clone());
        let transfers = if !full && state.transfer_structure == revisions.structure {
            state
                .transfer_updates
                .values()
                .filter(|(revision, _)| *revision > progress)
                .map(|(_, update)| update.clone())
                .collect()
        } else {
            Vec::new()
        };
        DownloadProjectionSnapshot {
            revisions,
            jobs,
            transfers,
        }
    }

    /// Stream rows only need numeric deltas; structural callers perform their
    /// existing authority/eligibility rebuild instead of cloning unused jobs.
    pub(super) fn transfer_snapshot(&self, progress: u64) -> DownloadProjectionSnapshot {
        let state = self.inner.state();
        let revisions = DownloadRevisions {
            structure: self.semantic_revision(),
            progress: self.revision(),
        };
        let transfers = if state.transfer_structure == revisions.structure {
            state
                .transfer_updates
                .values()
                .filter(|(revision, _)| *revision > progress)
                .map(|(_, update)| update.clone())
                .collect()
        } else {
            Vec::new()
        };
        DownloadProjectionSnapshot {
            revisions,
            jobs: None,
            transfers,
        }
    }

    #[cfg(test)]
    pub(super) fn ui_progress_for_test(&self, id: &str, progress: DownloadProgress) {
        {
            let mut state = self.inner.state();
            if state
                .active
                .as_ref()
                .is_none_or(|active| active.id != id || active.cancel.is_cancelled())
            {
                state.active = Some(ActiveDownload {
                    id: id.into(),
                    torrent_engine: None,
                    cancel: CancellationToken::new(),
                    torrent_cancel: Arc::new(AtomicBool::new(false)),
                    remove: Arc::new(AtomicBool::new(false)),
                    finished: Arc::new(AtomicBool::new(false)),
                });
            }
        }
        self.update_progress(id, progress);
    }

    #[cfg(test)]
    pub(super) fn ui_finish_for_test(&self, id: &str, path: PathBuf, bytes: u64) {
        self.finish(
            id.into(),
            Ok(DownloadOutcome {
                file_name: path.file_name().unwrap().to_string_lossy().into(),
                path,
                part_path: PathBuf::new(),
                bytes_downloaded: bytes,
                total_bytes: Some(bytes),
                bytes_per_second: 0,
                etag: None,
                last_modified: None,
            }),
        );
    }

    /// Observe external artifact usability on the caller's existing worker.
    /// File access is off-lock; authority/identity are rechecked before an
    /// observation can advance the shared semantic revision. Manifest phases
    /// and serialized jobs remain unchanged.
    pub(crate) fn observe_completed_artifacts(
        &self,
        owner: &profiles::ProfileStore,
        current: impl Fn() -> bool,
    ) -> bool {
        if !current() {
            return false;
        }
        let jobs: Vec<_> = self
            .jobs()
            .into_iter()
            .filter(|job| job.phase == DownloadPhase::Completed)
            .collect();
        let mut observations = Vec::new();
        for job in jobs {
            if !current() {
                return false;
            }
            if !smart_offline::allows_download(owner, &job) {
                continue;
            }
            let usable = job.artifact_path.as_ref().is_some_and(|path| {
                path.metadata()
                    .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
                    && std::fs::File::open(path).is_ok()
            });
            observations.push((job, usable));
        }
        if !current() {
            return false;
        }
        {
            let mut state = self.inner.state();
            if !current() {
                return false;
            }
            let mut observed = self.inner.observed_artifacts.lock().unwrap();
            observed.retain(|id, _| {
                state
                    .manifest
                    .jobs
                    .iter()
                    .any(|job| job.id == *id && job.phase == DownloadPhase::Completed)
            });
            let mut changed = false;
            for (snapshot, usable) in observations {
                let Some(job) = state.manifest.jobs.iter().find(|job| {
                    job.id == snapshot.id
                        && job.phase == DownloadPhase::Completed
                        && same_download_identity(job, &snapshot)
                        && job.offline == snapshot.offline
                        && job.artifact_path == snapshot.artifact_path
                }) else {
                    continue;
                };
                let observation = ArtifactObservation {
                    kind: job.media_type.clone(),
                    title: job.media_id.clone(),
                    episode: job.request_id.clone(),
                    path: job.artifact_path.clone(),
                    usable,
                };
                changed |= observed
                    .get(&job.id)
                    .is_some_and(|old| old.same_artifact(&observation) && old.usable != usable);
                observed.insert(job.id.clone(), observation);
            }
            // Keep the existing paired revision publication inside the same
            // authority lock used by coherent page/transfer snapshots.
            if changed {
                self.bump_revision(&mut state);
            }
            changed
        }
    }

    pub(crate) fn jobs_for_request(&self, request_id: &str) -> Vec<DownloadJob> {
        let mut jobs: Vec<_> = self
            .inner
            .state()
            .manifest
            .jobs
            .iter()
            .filter(|job| job.request_id == request_id)
            .cloned()
            .collect();
        jobs.sort_by(|a, b| {
            let rank = |job: &DownloadJob| match job.phase {
                DownloadPhase::Resolving | DownloadPhase::Downloading => 0,
                DownloadPhase::Queued => 1,
                DownloadPhase::Paused => 2,
                DownloadPhase::Failed => 3,
                DownloadPhase::Completed => 4,
            };
            rank(a)
                .cmp(&rank(b))
                .then_with(|| b.created_at.cmp(&a.created_at))
        });
        jobs
    }

    /// Automatic playback requires the exact title as well as its episode ID;
    /// provider episode identifiers are not globally unique across titles.
    pub(crate) fn jobs_for_media(
        &self,
        media_type: &str,
        title_id: &str,
        request_id: &str,
    ) -> Vec<DownloadJob> {
        let mut jobs: Vec<_> = self
            .inner
            .state()
            .manifest
            .jobs
            .iter()
            .filter(|job| {
                job.phase == DownloadPhase::Completed
                    && job.media_type == media_type
                    && job.media_id == title_id
                    && job.request_id == request_id
            })
            .cloned()
            .collect();
        jobs.sort_by_key(|job| std::cmp::Reverse(job.created_at));
        jobs
    }

    pub(crate) fn job(&self, id: &str) -> Option<DownloadJob> {
        self.inner
            .state()
            .manifest
            .jobs
            .iter()
            .find(|job| job.id == id)
            .cloned()
    }

    /// Every completed episode download, sorted by series title then
    /// season/episode, for Settings → Downloads → Downloaded episodes.
    /// Re-adopted artifacts (empty `media_type`, recovered from disk when the
    /// manifest was lost) are included so they stay reachable.
    pub(crate) fn completed_episode_jobs(&self) -> Vec<DownloadJob> {
        let mut jobs: Vec<DownloadJob> = self
            .inner
            .state()
            .manifest
            .jobs
            .iter()
            .filter(|job| {
                job.phase == DownloadPhase::Completed
                    && (episodic_download(job) || job.media_type.is_empty())
            })
            .cloned()
            .collect();
        jobs.sort_by(|a, b| {
            a.title
                .to_lowercase()
                .cmp(&b.title.to_lowercase())
                .then_with(|| episode_sort_key(&a.request_id).cmp(&episode_sort_key(&b.request_id)))
                .then_with(|| b.created_at.cmp(&a.created_at))
        });
        jobs
    }

    fn enqueue(&self, request: NewDownload) -> String {
        self.enqueue_with_resolver(request, None)
    }

    pub(super) fn enqueue_with_resolver(
        &self,
        request: NewDownload,
        resolver: Option<ResolverDownload>,
    ) -> String {
        self.enqueue_owned(
            request,
            resolver,
            crate::download::offline::JobOwnership::default(),
        )
    }

    fn enqueue_owned(
        &self,
        request: NewDownload,
        resolver: Option<ResolverDownload>,
        mut ownership: crate::download::offline::JobOwnership,
    ) -> String {
        let NewDownload {
            media_type,
            media_id,
            request_id,
            title,
            year,
            display,
            addon,
            source,
            source_owner,
            source_revision,
        } = request;
        let intro_request = intro_skip::download_request(&media_type, &media_id, &request_id);
        let id = {
            let mut state = self.inner.state();
            if let Some(index) = state.manifest.jobs.iter().position(|job| {
                job.media_type == media_type
                    && job.media_id == media_id
                    && job.request_id == request_id
                    && job.source == source
            }) {
                let previous_ownership = state.manifest.jobs[index].offline.clone();
                let resolver_changed = resolver.is_some();
                if let Some(resolver) = resolver {
                    let id = state.manifest.jobs[index].id.clone();
                    state.resolvers.insert(id, resolver);
                }
                if ownership.manual_keep {
                    state.manifest.jobs[index].offline.manual_keep = true;
                    state.manifest.jobs[index].offline.manual_origin = true;
                }
                state.manifest.jobs[index]
                    .offline
                    .owners
                    .append(&mut ownership.owners);
                persist_manifest(&state.manifest);
                // Already have a job for this exact stream. Re-tapping
                // "Download" on a failed job re-arms the same row (no
                // duplicate pinned entry, and an HTTP `.part` resumes) so a
                // stream that timed out can be retried instead of silently
                // returning a stuck id. Live/paused jobs keep their own
                // pinned-row actions.
                if state.manifest.jobs[index].phase == DownloadPhase::Failed {
                    let job = &mut state.manifest.jobs[index];
                    job.phase = DownloadPhase::Queued;
                    job.error = None;
                    job.updated_at = crate::download::unix_timestamp();
                    if matches!(job.source, JobSource::Torrent { .. }) {
                        job.bytes_downloaded = 0;
                        job.total_bytes = None;
                        job.bytes_per_second = 0;
                    }
                    let id = job.id.clone();
                    persist_manifest(&state.manifest);
                    self.bump_revision(&mut state);
                    drop(state);
                    self.schedule_next();
                    return id;
                }
                // Even an existing job may have been left `Queued` with no
                // active worker (e.g. a dead worker was reaped). Kick the
                // queue so re-tapping Download always means "start it".
                let id = state.manifest.jobs[index].id.clone();
                if resolver_changed || state.manifest.jobs[index].offline != previous_ownership {
                    self.bump_revision(&mut state);
                }
                drop(state);
                self.schedule_next();
                return id;
            }
            let id = loop {
                let candidate = format!(
                    "download-{:016x}",
                    self.inner.next_id.fetch_add(1, Ordering::Relaxed)
                );
                if !state.manifest.jobs.iter().any(|job| job.id == candidate) {
                    break candidate;
                }
            };
            let mut job = DownloadJob::new(id.clone(), source);
            ownership.source_owner = source_owner;
            ownership.source_revision = source_revision;
            job.offline = ownership;
            job.intro_request = intro_request;
            job.media_type = media_type;
            job.media_id = media_id;
            job.request_id = request_id;
            job.title = title;
            job.year = (!year.is_empty()).then_some(year);
            job.display = display;
            job.addon = addon;
            job.file_name = Some(job_file_name(&job));
            if job.source.is_http() {
                // Preserve the readable label separately from the disk path.
                // Persist the chosen path before the first transfer so restart
                // never re-derives it from a subsequently refreshed UI title.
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
            id
        };
        self.schedule_next();
        id
    }

    fn pin_completed(&self, id: &str, pinned: bool) {
        let mut state = self.inner.state();
        if let Some(job) = state
            .manifest
            .jobs
            .iter_mut()
            .find(|job| job.id == id && job.phase == DownloadPhase::Completed)
        {
            job.offline.pinned = pinned;
            job.offline.manual_keep = job.offline.manual_origin || pinned;
            persist_manifest(&state.manifest);
            self.bump_revision(&mut state);
        }
    }

    pub(crate) fn pause(&self, id: &str) {
        let mut state = self.inner.state();
        let Some(job) = state.manifest.jobs.iter_mut().find(|job| job.id == id) else {
            return;
        };
        if matches!(job.phase, DownloadPhase::Completed | DownloadPhase::Failed) {
            return;
        }
        job.phase = DownloadPhase::Paused;
        job.offline.pause_reason = Some(crate::download::offline::PauseReason::User);
        job.error = None;
        job.updated_at = crate::download::unix_timestamp();
        if state.active.as_ref().is_some_and(|active| active.id == id) {
            let active = state.active.as_ref().unwrap();
            active.cancel.cancel();
            active.torrent_cancel.store(true, Ordering::Release);
        }
        persist_manifest(&state.manifest);
        self.bump_revision(&mut state);
    }

    pub(crate) fn resume(&self, id: &str) {
        {
            let mut state = self.inner.state();
            let Some(job) = state.manifest.jobs.iter_mut().find(|job| job.id == id) else {
                return;
            };
            if job.phase != DownloadPhase::Paused && job.phase != DownloadPhase::Failed {
                return;
            }
            if job.offline.automatic()
                && (job.phase == DownloadPhase::Failed
                    || is_resolver_download(job)
                    || smart_offline::job_source_pause(job).is_some())
            {
                job.phase = DownloadPhase::Failed;
                job.offline.retry_at = Some(now_secs());
                job.offline.retry_attempt = 0;
                job.offline.pause_reason = None;
                job.error = None;
                persist_manifest(&state.manifest);
                self.bump_revision(&mut state);
                return;
            }
            job.phase = DownloadPhase::Queued;
            job.offline.pause_reason = None;
            job.offline.retry_attempt = 0;
            job.offline.retry_at = None;
            job.error = None;
            job.updated_at = crate::download::unix_timestamp();
            if matches!(job.source, JobSource::Torrent { .. }) {
                job.bytes_downloaded = 0;
                job.total_bytes = None;
                job.bytes_per_second = 0;
            }
            persist_manifest(&state.manifest);
            self.bump_revision(&mut state);
        }
        self.schedule_next();
    }

    fn job_unlocked(&self, state: &DownloadState, id: &str) -> Option<DownloadJob> {
        state.manifest.jobs.iter().find(|job| job.id == id).cloned()
    }

    fn http_destination(&self, job: &DownloadJob) -> PathBuf {
        http_job_destination(&self.inner.root, job)
    }

    fn bump_revision(&self, state: &mut DownloadState) {
        #[cfg(test)]
        self.inner
            .planner_invalidations
            .fetch_add(1, Ordering::AcqRel);
        smart_offline::trigger();
        self.publish_structure(state);
    }

    // Presentation facts can change without changing offline-planner inputs.
    // Keep the same structural receipt, but do not schedule planner work.
    fn publish_structure(&self, state: &mut DownloadState) {
        let structure = self.inner.semantic_revision.fetch_add(1, Ordering::AcqRel) + 1;
        state.transfer_structure = structure;
        state.transfer_updates.clear();
        self.inner.revision.fetch_add(1, Ordering::AcqRel);
    }

    fn publish_transfer_updates(
        &self,
        state: &mut DownloadState,
        updates: impl IntoIterator<Item = TransferUpdate>,
    ) {
        let revision = self.inner.revision.fetch_add(1, Ordering::AcqRel) + 1;
        debug_assert_eq!(state.transfer_structure, self.semantic_revision());
        for update in updates {
            state
                .transfer_updates
                .insert(update.id.clone(), (revision, update));
        }
    }

    fn publish_accounting(&self, state: &mut DownloadState, changes: AccountingChanges) {
        if !changes.numeric {
            return;
        }
        if changes.presentation {
            self.publish_structure(state);
        } else if !changes.transfers.is_empty() {
            self.publish_transfer_updates(state, changes.transfers);
        }
    }

    fn publish_progress(
        &self,
        state: &mut DownloadState,
        update: TransferUpdate,
        phase_changed: bool,
    ) {
        if phase_changed {
            self.bump_revision(state);
        } else {
            self.publish_transfer_updates(state, std::iter::once(update));
        }
    }

    fn persist(&self) {
        let state = self.inner.state();
        persist_manifest(&state.manifest);
    }
}

impl DownloadCoordinator {}

impl Bridge {}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod physical_accounting_tests {
    use super::*;

    fn job(index: usize, shared: bool, http: bool) -> DownloadJob {
        let directory = PathBuf::from(format!("bundle-{}", if shared { 0 } else { index }));
        let mut job = DownloadJob::new(
            format!("accounting-{index}"),
            JobSource::http("https://fixture.invalid/video"),
        );
        job.offline.manual_keep = false;
        job.bytes_downloaded = 17;
        if http {
            job.artifact_path = Some(directory.join(format!("file-{index}")));
        } else {
            job.torrent_directory = Some(directory);
        }
        job
    }

    #[test]
    fn med03_accounting_scans_once_per_distinct_path_for_one_to_thousand_jobs() {
        for count in [1, 10, 100, 1000] {
            for shared in [false, true] {
                for http in [false, true] {
                    let mut jobs = (0..count)
                        .map(|index| job(index, shared, http))
                        .collect::<Vec<_>>();
                    let before = jobs.clone();
                    let mut visits = HashMap::<PathBuf, usize>::new();
                    refresh_physical_accounting_with(&mut jobs, |path| {
                        *visits.entry(path.to_owned()).or_default() += 1;
                        8192
                    });
                    assert_eq!(visits.len(), if shared { 1 } else { count });
                    assert!(visits.values().all(|count| *count == 1));
                    for (mut old, current) in before.into_iter().zip(&jobs) {
                        old.bytes_downloaded = 8192;
                        assert_eq!(&old, current, "only physical byte accounting may change");
                    }
                }
            }
        }
    }

    #[test]
    fn med03_accounting_is_pass_local_and_preserves_manual_and_missing_path_rules() {
        let mut jobs = vec![job(0, true, false), job(1, true, true)];
        let mut manual = job(2, true, false);
        manual.offline.manual_keep = true;
        let mut absent = job(3, false, false);
        absent.torrent_directory = None;
        let mut no_parent = job(4, false, true);
        no_parent.artifact_path = Some(PathBuf::new());
        jobs.extend([manual.clone(), absent.clone(), no_parent]);
        for physical in [4096, 12288, 0] {
            let mut calls = 0;
            refresh_physical_accounting_with(&mut jobs, |path| {
                calls += 1;
                assert_eq!(path, Path::new("bundle-0"));
                physical
            });
            assert_eq!(calls, 1);
            assert_eq!(jobs[0].bytes_downloaded, physical);
            assert_eq!(jobs[1].bytes_downloaded, physical);
            assert_eq!(jobs[2], manual);
            assert_eq!(jobs[3], absent);
            assert_eq!(jobs[4].bytes_downloaded, 0);
        }
    }

    #[test]
    fn med03_accounting_keeps_torrent_precedence_and_lexical_path_identity() {
        let mut first = job(0, true, false);
        first.artifact_path = Some(PathBuf::from("ignored-http/file"));
        let mut alias = job(1, false, false);
        alias.torrent_directory = Some(PathBuf::from("bundle-0/../bundle-0"));
        let mut jobs = vec![first, alias];
        let mut paths = Vec::new();
        refresh_physical_accounting_with(&mut jobs, |path| {
            paths.push(path.to_owned());
            if path == Path::new("bundle-0") {
                4096
            } else {
                8192
            }
        });
        assert_eq!(
            paths,
            [
                PathBuf::from("bundle-0"),
                PathBuf::from("bundle-0/../bundle-0")
            ]
        );
        assert_eq!(jobs[0].bytes_downloaded, 4096);
        assert_eq!(jobs[1].bytes_downloaded, 8192);
    }

    #[test]
    fn med03_accounting_real_bundle_changes_are_seen_on_the_next_pass() {
        let root = std::env::temp_dir().join(format!("nova-accounting-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("nested")).unwrap();
        fs::write(root.join("nested/asset"), vec![7; 8192]).unwrap();
        let mut jobs = vec![job(0, true, false), job(1, true, true)];
        jobs[0].torrent_directory = Some(root.clone());
        jobs[1].artifact_path = Some(root.join("manifest.m3u8"));
        for change in [false, true] {
            if change {
                fs::write(root.join("replacement.part"), vec![8; 16384]).unwrap();
            }
            let expected = crate::torrent::physical_bytes(&root);
            refresh_physical_accounting(&mut jobs);
            assert!(expected >= 8192);
            assert!(jobs.iter().all(|job| job.bytes_downloaded == expected));
        }
        fs::remove_dir_all(root).unwrap();
        refresh_physical_accounting(&mut jobs);
        assert!(jobs.iter().all(|job| job.bytes_downloaded == 0));
    }
}

/// Whether a downloaded file is one episode of a title, matching streaming,
/// which treats every non-movie title's episodes as episodic (anime and other
/// addon types included, with or without season numbers).
pub(crate) fn episodic_download(job: &DownloadJob) -> bool {
    job.media_type == "series"
        || (job.media_type != "movie"
            && !job.media_type.is_empty()
            && job.request_id != job.media_id)
}

#[cfg(test)]
mod episodic_download_tests {
    use super::*;

    fn job(media_type: &str, media_id: &str, request_id: &str) -> DownloadJob {
        DownloadJob {
            media_type: media_type.into(),
            media_id: media_id.into(),
            request_id: request_id.into(),
            ..DownloadJob::default()
        }
    }

    #[test]
    fn season_less_anime_episodes_are_episodic_like_streaming() {
        assert!(episodic_download(&job("series", "tt1", "tt1:1:1")));
        assert!(episodic_download(&job("anime", "kitsu:7", "kitsu:7:3")));
        assert!(!episodic_download(&job("anime", "kitsu:7", "kitsu:7")));
        assert!(!episodic_download(&job("movie", "tt2", "tt2")));
        assert!(!episodic_download(&job("", "x", "x:1")));
    }
}
