//! The storage part of the Downloads page: what the downloads take, what is
//! left on the disk, and "Delete watched".
use super::*;
use nova_ui_shared::DownloadsStorageBridge;

/// Bytes on this device by who asked for them. Transfers are kept apart by
/// job, so their progress moves the figures without a new projection.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Storage {
    kept: u64,
    smart: u64,
    unfinished: HashMap<String, u64>,
    /// Finished downloads.
    count: usize,
    /// `None` when the disk does not tell.
    free: Option<u64>,
}

fn size(job: &DownloadJob) -> u64 {
    job.total_bytes.unwrap_or(job.bytes_downloaded)
}

impl Storage {
    pub fn new<'a>(jobs: impl Iterator<Item = &'a DownloadJob>) -> Self {
        let mut storage = Self::default();
        // Two downloads can share one file; it takes its space once.
        let mut files = HashSet::new();
        for job in jobs {
            if job.phase != DownloadPhase::Completed {
                storage
                    .unfinished
                    .insert(job.id.clone(), job.bytes_downloaded);
                continue;
            }
            storage.count += 1;
            if job
                .artifact_path
                .as_ref()
                .is_some_and(|path| !files.insert(path))
            {
                continue;
            }
            let part = if job.offline.automatic() {
                &mut storage.smart
            } else {
                &mut storage.kept
            };
            *part = part.saturating_add(size(job));
        }
        storage
    }

    /// What the disk has left now.
    pub fn set_free(&mut self, free: Option<u64>) {
        self.free = free;
    }

    /// Takes over transfer progress. What was written since left the disk.
    pub fn advance(&mut self, transfers: &[TransferUpdate]) -> bool {
        let mut changed = false;
        for update in transfers {
            let Some(bytes) = self.unfinished.get_mut(&update.id) else {
                continue;
            };
            if *bytes != update.bytes_downloaded {
                let grown = update.bytes_downloaded.saturating_sub(*bytes);
                self.free = self.free.map(|free| free.saturating_sub(grown));
                *bytes = update.bytes_downloaded;
                changed = true;
            }
        }
        changed
    }

    fn unfinished(&self) -> u64 {
        self.unfinished
            .values()
            .fold(0, |sum, bytes| sum.saturating_add(*bytes))
    }

    pub fn show(&self, app: &AppWindow) {
        let bridge = app.global::<DownloadsStorageBridge>();
        let unfinished = self.unfinished();
        let used = self
            .kept
            .saturating_add(self.smart)
            .saturating_add(unfinished);
        let (number, unit) = split_size(used);
        bridge.set_size(number.into());
        bridge.set_unit(unit.into());
        bridge.set_detail(text::downloads_on_device(self.count).into());
        bridge.set_any(used > 0 || self.count > 0);
        // Without the free space the parts divide what is used.
        bridge.set_has_free(self.free.is_some());
        let whole = used.saturating_add(self.free.unwrap_or_default()).max(1);
        let share = |bytes: u64| (bytes as f64 / whole as f64) as f32;
        bridge.set_kept_share(share(self.kept));
        bridge.set_smart_share(share(self.smart));
        bridge.set_unfinished_share(share(unfinished));
        bridge.set_free_share(share(self.free.unwrap_or_default()));
        bridge.set_kept(format_bytes(self.kept).into());
        bridge.set_smart(format_bytes(self.smart).into());
        bridge.set_unfinished(format_bytes(unfinished).into());
        bridge.set_free(format_bytes(self.free.unwrap_or_default()).into());
    }
}

/// `"4.1 GiB"` as number and unit.
fn split_size(bytes: u64) -> (String, String) {
    let text = format_bytes(bytes);
    match text.rsplit_once(' ') {
        Some((number, unit)) => (number.to_owned(), unit.to_owned()),
        None => (text, String::new()),
    }
}

fn total(jobs: &[DownloadJob]) -> u64 {
    jobs.iter()
        .fold(0, |sum, job| sum.saturating_add(size(job)))
}

/// Whether the player holds this download, or its episode in any copy.
fn is_playing(state: &Shared, job: &DownloadJob) -> bool {
    state.playback.as_ref().is_some_and(|target| {
        target
            .intro_download
            .as_ref()
            .is_some_and(|playing| playing.id == job.id)
            || target.series_id == job.media_id && target.episode_id == job.request_id
    })
}

/// Whether "Delete watched" may take this download now.
pub(in crate::app) fn watched_and_idle(state: &Shared, job: &DownloadJob) -> bool {
    job.phase == DownloadPhase::Completed
        && viewing_state(
            state
                .progress
                .get(&progress_map_key(&job.media_id, &job.request_id)),
        )
        .0 == 2
        && !is_playing(state, job)
        && !job
            .artifact_path
            .as_ref()
            .is_some_and(|path| crate::app::casting::path_leased(path))
}

impl Bridge {
    pub(in crate::app) fn setup_downloads_storage(&self) {
        let Some(app) = self.app() else { return };
        let bridge = app.global::<DownloadsStorageBridge>();
        let b = self.clone();
        bridge.on_ask_delete_watched(move || b.ask_delete_watched());
        let b = self.clone();
        bridge.on_delete_watched(move || b.delete_watched());
    }

    /// Says how much the watched downloads in view take, once per projection.
    pub(super) fn show_watched_size(&self, app: &AppWindow, mut watched: Vec<DownloadJob>) {
        {
            let state = self.shared.lock().unwrap();
            watched.retain(|job| watched_and_idle(&state, job));
        }
        let bridge = app.global::<DownloadsStorageBridge>();
        bridge.set_watched_note(if watched.is_empty() {
            SharedString::default()
        } else {
            text::downloads_watched_note(&format_bytes(total(&watched))).into()
        });
        self.shared.lock().unwrap().downloads_page_refresh.watched =
            watched.into_iter().map(|job| job.id).collect();
    }

    /// The watched downloads in view that can go now. Ids come from the page,
    /// jobs from the coordinator: a file Nova did not download has no job.
    fn deletable_watched(&self) -> Vec<DownloadJob> {
        let owner = profiles::ProfileStore::capture();
        let ids = self
            .shared
            .lock()
            .unwrap()
            .downloads_page_refresh
            .watched
            .clone();
        let jobs: Vec<_> = ids
            .iter()
            .filter_map(|id| self.downloads.job(id))
            .filter(|job| smart_offline::allows_download(&owner, job))
            .collect();
        let state = self.shared.lock().unwrap();
        jobs.into_iter()
            .filter(|job| watched_and_idle(&state, job))
            .collect()
    }

    /// Opens the question with exactly the downloads it will delete.
    fn ask_delete_watched(&self) {
        let Some(app) = self.app() else { return };
        let bridge = app.global::<DownloadsStorageBridge>();
        bridge.set_question(SharedString::default());
        if !self.require_profile_management() {
            return;
        }
        let jobs = self.deletable_watched();
        if jobs.is_empty() {
            // Everything left is playing or gone, so there is nothing to offer.
            bridge.set_watched_note(SharedString::default());
            return;
        }
        bridge.set_question(text::downloads_delete_watched_question(jobs.len()).into());
        bridge.set_question_detail(
            text::downloads_delete_watched_detail(&format_bytes(total(&jobs))).into(),
        );
        self.shared.lock().unwrap().downloads_page_refresh.confirmed =
            jobs.into_iter().map(|job| job.id).collect();
    }

    /// Deletes what the question named, as far as it is still watched and not
    /// playing.
    fn delete_watched(&self) {
        if !self.require_profile_management() {
            return;
        }
        let confirmed =
            std::mem::take(&mut self.shared.lock().unwrap().downloads_page_refresh.confirmed);
        let still = self
            .deletable_watched()
            .into_iter()
            .map(|job| job.id)
            .filter(|id| confirmed.contains(id))
            .collect();
        self.claim_confirmed_watched(profiles::capture(), still);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(id: &str, phase: DownloadPhase, bytes: u64, manual: bool) -> DownloadJob {
        let mut job = DownloadJob {
            id: id.into(),
            phase,
            bytes_downloaded: bytes,
            artifact_path: Some(PathBuf::from(format!("/nowhere/{id}"))),
            ..Default::default()
        };
        job.offline.manual_keep = manual;
        if !manual {
            job.offline.owners.insert(crate::download::offline::Owner {
                profile: "p".into(),
                policy: "q".into(),
            });
        }
        job
    }

    #[test]
    fn storage_tells_kept_smart_and_unfinished_apart_and_follows_transfers() {
        let mut twin = job("twin", DownloadPhase::Completed, 100, true);
        twin.artifact_path = Some(PathBuf::from("/nowhere/a"));
        let jobs = [
            job("a", DownloadPhase::Completed, 100, true),
            twin,
            job("b", DownloadPhase::Completed, 30, false),
            job("c", DownloadPhase::Downloading, 7, false),
        ];
        let mut storage = Storage::new(jobs.iter());
        storage.set_free(Some(1000));
        assert_eq!((storage.kept, storage.smart), (100, 30));
        assert_eq!((storage.unfinished(), storage.count), (7, 3));
        let update = |id: &str, bytes| TransferUpdate {
            id: id.into(),
            phase: DownloadPhase::Downloading,
            bytes_downloaded: bytes,
            total_bytes: None,
            bytes_per_second: 0,
            resource_progress: None,
        };
        assert!(storage.advance(&[update("c", 27), update("gone", 5)]));
        assert_eq!((storage.unfinished(), storage.free), (27, Some(980)));
        assert!(!storage.advance(&[update("c", 27)]));
    }

    #[test]
    fn sizes_split_into_number_and_unit() {
        let (number, unit) = split_size(3 * 1024 * 1024 * 1024);
        assert!(
            number.starts_with('3') && unit.ends_with('B'),
            "{number} {unit}"
        );
    }
}
