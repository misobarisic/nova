//! The saved manifest and the files it names: loading, repair and writing.
use super::*;

/// Canonical form of `path` for the downloads-root containment check.
///
/// Android exposes the same directory as `/data/user/0/<pkg>/files` and
/// `/data/data/<pkg>/files`; a lexical `starts_with` across those spellings
/// silently skipped deletion, leaving the file on disk after the row was gone.
/// The file may already be absent (a `.part` sibling, or a retried delete), so
/// fall back to canonicalizing the parent and rejoining the file name.
pub(super) fn canonical_for_root(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Ok(parent) = std::fs::canonicalize(parent)
    {
        return parent.join(name);
    }
    path.to_path_buf()
}

// A 240-byte display filename fits alone but its 17-byte resume suffix does
// not. Keep legacy destinations only when every sibling can fit too.
fn legacy_http_filename(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.chars().any(|character| {
            character.is_control()
                || matches!(
                    character,
                    '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*'
                )
        })
        && !name.ends_with([' ', '.'])
        && !crate::download::is_reserved_filename(name)
}

pub(super) fn http_job_destination(root: &Path, job: &DownloadJob) -> PathBuf {
    let directory = root.join("http").join(&job.id);
    if let Some(path) = &job.artifact_path
        && path
            .parent()
            .is_some_and(|parent| canonical_for_root(parent) == canonical_for_root(&directory))
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                legacy_http_filename(name)
                    && (name.len() <= 238
                        || (job.phase == DownloadPhase::Completed && path.is_file()))
            })
    {
        return path.clone();
    }
    if let Some(name) = job.file_name.as_deref()
        && legacy_http_filename(name)
        && name.len() <= 238
    {
        return directory.join(name);
    }
    directory.join(artifact_filename(
        &job.id,
        job.file_name.as_deref().unwrap_or(&job.display),
    ))
}

pub(super) fn resume_sidecar(path: &Path) -> PathBuf {
    let mut name = part_path(path).into_os_string();
    name.push(".resume.json");
    PathBuf::from(name)
}

/// Create a sibling without replacing an existing transfer. Some Android
/// external filesystems cannot hard-link; copy into a create_new file there.
pub(super) fn copy_file_no_replace(from: &Path, to: &Path) -> std::io::Result<bool> {
    let mut source = std::fs::File::open(from)?;
    let mut target = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(error) => return Err(error),
    };
    if let Err(error) = std::io::copy(&mut source, &mut target).and_then(|_| target.sync_all()) {
        drop(target);
        let _ = std::fs::remove_file(to);
        return Err(error);
    }
    Ok(true)
}

fn link_or_copy_no_replace(from: &Path, to: &Path) -> std::io::Result<bool> {
    match std::fs::hard_link(from, to) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(_) => copy_file_no_replace(from, to),
    }
}

/// Move an oversized legacy partial into the new short name on its worker.
/// Keep the original body and validator until both siblings are ready. If a
/// competing transfer already owns either new path, preserve its whole pair.
pub(super) fn migrate_legacy_http_partial(
    job: &DownloadJob,
    destination: &Path,
) -> std::io::Result<()> {
    let Some(directory) = destination.parent() else {
        return Ok(());
    };
    let legacy = job
        .artifact_path
        .as_ref()
        .filter(|path| {
            path.parent()
                .is_some_and(|parent| canonical_for_root(parent) == canonical_for_root(directory))
        })
        .cloned()
        .or_else(|| {
            job.file_name
                .as_deref()
                .filter(|name| legacy_http_filename(name))
                .map(|name| directory.join(name))
        });
    let Some(legacy) = legacy.filter(|legacy| legacy != destination) else {
        return Ok(());
    };
    let old_part = part_path(&legacy);
    let new_part = part_path(destination);
    let old_sidecar = resume_sidecar(&legacy);
    let new_sidecar = resume_sidecar(destination);
    let regular_file = |path: &Path| {
        std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
    };
    if !regular_file(&old_part) || new_part.exists() || new_sidecar.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(directory)?;
    if !link_or_copy_no_replace(&old_part, &new_part)? {
        return Ok(());
    }
    if regular_file(&old_sidecar) {
        match link_or_copy_no_replace(&old_sidecar, &new_sidecar) {
            Ok(true) => {}
            Ok(false) => {
                let _ = std::fs::remove_file(&new_part);
                return Ok(());
            }
            Err(error) => {
                let _ = std::fs::remove_file(&new_part);
                return Err(error);
            }
        }
        std::fs::remove_file(old_sidecar)?;
    }
    std::fs::remove_file(old_part)?;
    Ok(())
}

pub(super) fn job_file_name(job: &DownloadJob) -> String {
    let candidate = sanitize_filename(&job.display);
    if candidate == "download" {
        format!("{}.bin", job.id)
    } else {
        candidate
    }
}

pub(super) fn torrent_owner(
    job: &DownloadJob,
    root: &Path,
) -> Option<crate::torrent::RetainedDownload> {
    let JobSource::Torrent {
        info_hash,
        file_idx,
    } = &job.source
    else {
        return None;
    };
    Some(crate::torrent::RetainedDownload {
        owner_id: job.id.clone(),
        info_hash: info_hash.clone(),
        requested_file_idx: *file_idx,
        directory: crate::torrent::download_directory(
            info_hash,
            &root.join("torrents"),
            job.torrent_directory.as_deref(),
        ),
        file_idx: job.torrent_file_idx,
        complete: job.phase == DownloadPhase::Completed,
    })
}

pub(super) fn torrent_owners(
    manifest: &DownloadManifest,
    root: &Path,
) -> Vec<crate::torrent::RetainedDownload> {
    manifest
        .jobs
        .iter()
        .filter_map(|job| torrent_owner(job, root))
        .collect()
}

pub(in crate::app) fn persisted_torrent_owners() -> Vec<crate::torrent::RetainedDownload> {
    torrent_owners(&load_manifest_raw(), &app_data_dir().join("downloads"))
}

pub(super) fn load_manifest(root: &Path) -> DownloadManifest {
    let mut manifest = load_manifest_raw();
    adopt_orphaned_artifacts(root, &mut manifest);
    normalize_manifest(&mut manifest, root);
    manifest
}

/// Parse the persisted manifest. A corrupt blob is quarantined (like
/// `nova-sync`'s store) instead of silently wiped, so a bad write cannot destroy
/// the completed-download list without a recoverable backup.
fn load_manifest_raw() -> DownloadManifest {
    let Some(raw) = crate::storage::get_str(DOWNLOADS_KEY) else {
        return DownloadManifest::default();
    };
    match DownloadManifest::from_json(&raw) {
        Ok(manifest) if manifest.version == 1 => manifest,
        Ok(manifest) => {
            eprintln!(
                "nova downloads: unsupported manifest version {}",
                manifest.version
            );
            DownloadManifest::default()
        }
        Err(error) => {
            let key = format!(
                "{DOWNLOAD_CORRUPT_PREFIX}{}",
                crate::nova_config::now_secs()
            );
            crate::storage::set_str(&key, &raw);
            crate::storage::remove(DOWNLOADS_KEY);
            eprintln!("nova downloads: quarantined corrupt manifest: {error}");
            DownloadManifest::default()
        }
    }
}

/// Warn when a quarantined manifest backup exists: the live list was reset at
/// some point and can be recovered from the `<key>.corrupt.<ts>` row.
pub(super) fn log_corrupt_manifest_backups() {
    let backups = crate::storage::scan_prefix(DOWNLOAD_CORRUPT_PREFIX);
    if !backups.is_empty() {
        eprintln!(
            "nova downloads: {} quarantined manifest backup(s) found; \
             completed downloads may need recovery",
            backups.len()
        );
    }
}

/// Bring a loaded/adopted manifest back to a runnable state: interrupted
/// transfers return to `Queued`, and `Completed` jobs whose artifact is gone
/// (or moved) are demoted so the UI does not offer a dead "Play" action.
pub(super) fn normalize_manifest(manifest: &mut DownloadManifest, root: &Path) {
    for job in &mut manifest.jobs {
        // Selection tokens and signed links are deliberately runtime-only.
        // A restart cannot silently re-resolve an old account's request.
        if is_resolver_download(job) && job.phase != DownloadPhase::Completed {
            job.phase = DownloadPhase::Failed;
            job.error = Some(RESOLVER_RESELECT.into());
            if job.offline.automatic() {
                job.offline.retry_at = Some(now_secs());
            }
        }
        if matches!(
            job.phase,
            DownloadPhase::Resolving | DownloadPhase::Downloading
        ) {
            job.phase = DownloadPhase::Queued;
            job.error = None;
        }
        if job.phase == DownloadPhase::Completed && !artifact_is_valid(job, root) {
            eprintln!(
                "nova downloads: completed job {} has no artifact under {}; marking failed",
                job.id,
                root.display()
            );
            job.phase = DownloadPhase::Failed;
            job.error = Some("Downloaded file is missing.".into());
        }
    }
}

/// Whether a completed job's stored artifact still exists under the downloads
/// root. Both sides are canonicalized first: Android can report the same
/// directory as `/data/user/0/<pkg>/files` and `/data/data/<pkg>/files`, and a
/// lexical `starts_with` would wrongly demote every completed job (files
/// intact, Settings list emptied).
pub(super) fn artifact_is_valid(job: &DownloadJob, root: &Path) -> bool {
    let Some(path) = job.artifact_path.as_deref() else {
        return false;
    };
    if !path.is_file() {
        return false;
    }
    if let Some(owner) = torrent_owner(job, root) {
        return crate::torrent::path_is_within(path, &owner.directory);
    }
    let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let canonical_path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    canonical_path.starts_with(&canonical_root)
}

/// Re-adopt completed artifacts found on disk that the manifest does not
/// reference. Safety net for a lost/reset `downloads:v1` row while the media
/// files survive: the files come back into the list as best-effort entries
/// instead of becoming invisible. Metadata is derived from the path, so
/// titles may be generic (the real label lives only in the manifest).
///
/// Only HTTP jobs are re-adopted: they live in a per-job directory
/// (`http/<job id>/<file>`) that maps back to a job id, and only the finished
/// file is present (in-progress transfers are `.part`). Torrent artifacts are
/// deliberately *not* re-adopted: librqbit writes the final filename from the
/// start (sparse), so a partial torrent is indistinguishable from a complete
/// one on disk.
pub(super) fn adopt_orphaned_artifacts(root: &Path, manifest: &mut DownloadManifest) {
    let known: HashSet<PathBuf> = manifest
        .jobs
        .iter()
        .filter_map(|job| job.artifact_path.as_deref())
        .map(|path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()))
        .collect();
    let known_ids: HashSet<String> = manifest.jobs.iter().map(|job| job.id.clone()).collect();
    let mut adopted = 0usize;
    let mut swept = 0usize;

    if let Ok(entries) = std::fs::read_dir(root.join("http")) {
        for entry in entries.flatten() {
            let Some(id) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let Some((path, len)) = directory_artifact(&entry.path()) else {
                // Leftovers of a removed transfer whose worker never got to
                // clean up (the app exited while it was unwinding). Nothing
                // lists them, so reclaim the space here.
                let dir = std::fs::canonicalize(entry.path()).unwrap_or_else(|_| entry.path());
                if !known_ids.contains(id.as_str())
                    && !known.iter().any(|artifact| artifact.starts_with(&dir))
                    && std::fs::remove_dir_all(&dir).is_ok()
                {
                    swept += 1;
                }
                continue;
            };
            let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if known.contains(&canonical) || known_ids.contains(id.as_str()) {
                continue;
            }
            manifest
                .jobs
                .push(adopted_job(id, JobSource::http(String::new()), &path, len));
            adopted += 1;
        }
    }

    if adopted > 0 {
        eprintln!("nova downloads: re-adopted {adopted} completed artifact(s) from disk");
    }
    if swept > 0 {
        eprintln!("nova downloads: removed {swept} abandoned partial download(s)");
    }
}

/// Largest completed artifact directly inside `dir`, if any. Partial bodies
/// and their resume metadata are never adopted as completed media.
fn directory_artifact(dir: &Path) -> Option<(PathBuf, u64)> {
    let mut best: Option<(PathBuf, u64)> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "part")
            || path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().ends_with(".part.resume.json"))
        {
            continue;
        }
        let len = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
        if best.as_ref().is_none_or(|(_, best_len)| len > *best_len) {
            best = Some((path, len));
        }
    }
    best
}

/// Best-effort `Completed` job for a re-adopted artifact. `media_type` is left
/// empty so the row is distinguishable from a real series episode; the
/// Settings list includes these so recovered files are still reachable.
fn adopted_job(id: String, source: JobSource, path: &Path, len: u64) -> DownloadJob {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| id.clone());
    let title = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(&file_name)
        .to_string();
    let mut job = DownloadJob::new(id, source);
    job.phase = DownloadPhase::Completed;
    job.display = file_name.clone();
    job.title = title;
    job.file_name = Some(file_name);
    job.artifact_path = Some(path.to_path_buf());
    job.bytes_downloaded = len;
    job.total_bytes = Some(len);
    job
}

/// Manifest writes waiting for the writer thread, oldest first, and whether
/// it runs. Callers hold the coordinator lock, which the UI tick takes about
/// seven times; the storage write takes the global write lock, which a
/// progress commit holds for its whole commit, so the UI waited on the
/// commit through the download thread. Each entry is the whole manifest:
/// adjacent writes for the same profile collapse to the newest.
pub(super) type ManifestWrites = (
    std::collections::VecDeque<(profiles::Context, String)>,
    bool,
);

static MANIFEST_WRITES: Mutex<ManifestWrites> =
    Mutex::new((std::collections::VecDeque::new(), false));

pub(super) fn persist_manifest(manifest: &DownloadManifest) {
    let raw = match manifest.to_json() {
        Ok(raw) => raw,
        Err(error) => {
            eprintln!("nova downloads: could not serialize manifest: {error}");
            return;
        }
    };
    if cfg!(test) {
        crate::storage::set_str(DOWNLOADS_KEY, &raw);
        return;
    }
    let context = profiles::capture();
    let mut writes = MANIFEST_WRITES.lock().unwrap_or_else(|e| e.into_inner());
    match writes.0.back_mut() {
        Some((owner, pending)) if owner.id == context.id && owner.epoch == context.epoch => {
            *pending = raw;
        }
        _ => writes.0.push_back((context, raw)),
    }
    if std::mem::replace(&mut writes.1, true) {
        return;
    }
    drop(writes);
    let spawned = std::thread::Builder::new()
        .name("nova-manifest-save".into())
        .spawn(write_queued_manifests);
    if spawned.is_err() {
        write_queued_manifests();
    }
}

/// Store every queued manifest, oldest first (one writer keeps the order).
fn write_queued_manifests() {
    loop {
        let next = {
            let mut writes = MANIFEST_WRITES.lock().unwrap_or_else(|e| e.into_inner());
            match writes.0.pop_front() {
                Some(next) => next,
                None => {
                    writes.1 = false;
                    return;
                }
            }
        };
        let (context, raw) = next;
        profiles::with_context(context, || crate::storage::set_str(DOWNLOADS_KEY, &raw));
    }
}

pub(crate) fn read_download_settings() -> DownloadSettings {
    read_json(DOWNLOAD_SETTINGS_KEY).unwrap_or_default()
}

pub(crate) fn write_download_settings(settings: &DownloadSettings) {
    write_json(DOWNLOAD_SETTINGS_KEY, settings);
}
