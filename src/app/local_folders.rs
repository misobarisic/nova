//! Folders with the user's own videos: the stored list, the index of each
//! folder, and the one worker that scans and matches.
//!
//! Folders, indexes and choices belong to this device: they are in no sync
//! record and no backup. The log gets folder ids and counters only.
use super::local_match::{self, Finder, LOOKUPS_KEY, Lookups};
use super::own_files::FileAt;
use super::*;
use nova_local_media::choices::Choices;
use nova_local_media::scan::{self, StdTree};
use nova_local_media::{
    CHOICES_KEY, FOLDERS_KEY, Folder, FolderIndex, FolderState, LocalFile, Place, index_key,
};
#[cfg(not(target_os = "android"))]
use std::path::PathBuf;
use std::time::Instant;

/// Opening a title or the page scans again when the last look is older.
const STALE: Duration = Duration::from_secs(15 * 60);
const FIRST_SCAN_AFTER: Duration = Duration::from_secs(10);
/// Matches found so far are shown and saved this often.
const PUBLISH_EVERY: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct State {
    loaded: bool,
    pub(super) folders: Vec<Folder>,
    pub(super) indexes: HashMap<String, Arc<FolderIndex>>,
    /// Counts changes of `indexes`.
    pub(super) revision: u64,
    pub(super) view: local_streams::Found,
    pub(super) page: local_page::State,
    pub(super) choices: Choices,
    /// Counts changes of `choices`, so that the worker never writes back an
    /// older copy.
    choices_revision: u64,
    pub(super) lookups: Lookups,
    /// Last look at each folder in this run, successful or not.
    looked_at: HashMap<String, Instant>,
    worker: Option<Worker>,
    /// Asked for while the worker was busy.
    next: Option<Job>,
    /// Videos found so far in the folder that is being scanned.
    pub(super) found: usize,
}

struct Worker {
    cancel: Arc<AtomicBool>,
    /// The folder being read now.
    folder: Option<String>,
}

#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub(super) struct Job {
    /// `None` = all.
    pub folders: Option<Vec<String>>,
    /// Read the disk; otherwise only match again.
    pub scan: bool,
    /// The user asked: failed lookups are tried again too.
    pub manual: bool,
}

impl Job {
    fn join(self, other: Self) -> Self {
        Self {
            folders: match (self.folders, other.folders) {
                (Some(mut a), Some(b)) => {
                    a.extend(b);
                    a.sort();
                    a.dedup();
                    Some(a)
                }
                _ => None,
            },
            scan: self.scan || other.scan,
            manual: self.manual || other.manual,
        }
    }

    fn has(&self, folder: &str) -> bool {
        self.folders
            .as_ref()
            .is_none_or(|list| list.iter().any(|id| id == folder))
    }
}

impl State {
    pub(super) fn scanning(&self, folder: &str) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|worker| worker.folder.as_deref() == Some(folder))
    }

    pub(super) fn busy(&self) -> bool {
        self.worker.is_some()
    }

    /// The folder and row of a file, and whether it can be opened now.
    pub(super) fn file(&self, id: &str) -> Option<(&Folder, &LocalFile)> {
        self.folders.iter().find_map(|folder| {
            let index = self.indexes.get(&folder.id)?;
            Some((folder, index.files.iter().find(|file| file.id == id)?))
        })
    }

    pub(super) fn set_index(&mut self, folder: &str, index: Arc<FolderIndex>) {
        self.indexes.insert(folder.to_owned(), index);
        self.revision += 1;
    }

    pub(super) fn choices_changed(&mut self) {
        self.choices_revision += 1;
    }
}

/// Where the file is now. Does not touch the disk.
pub(super) fn file_at(folder: &Folder, file: &LocalFile) -> Option<FileAt> {
    match &folder.place {
        Place::Path { path } => StdTree::open_path(path, file).map(FileAt::Path),
        #[cfg(target_os = "android")]
        Place::Tree { uri } => {
            let id = file.doc.as_deref()?;
            Some(FileAt::Document(
                nova_android::documents::Documents::address(uri, id),
            ))
        }
        // The system's list has the whole address.
        #[cfg(target_os = "android")]
        Place::DeviceVideos => file.doc.clone().map(FileAt::Document),
        _ => None,
    }
}

/// What the folder is called. The device's videos are called in the language
/// of now, not of when they were switched on.
pub(super) fn shown_name(folder: &Folder) -> String {
    match folder.place {
        Place::DeviceVideos => text::tr("Videos on this device").to_owned(),
        _ => folder.name.clone(),
    }
}

/// Whether `at` is this file of the folder.
pub(super) fn is_file_at(folder: &Folder, file: &LocalFile, at: &FileAt) -> bool {
    match (&folder.place, at) {
        (Place::Path { path: root }, FileAt::Path(path)) => {
            path.starts_with(root)
                && StdTree::open_path(root, file).as_deref() == Some(path.as_path())
        }
        (_, FileAt::Document(address)) => {
            nova_local_media::documents::is_file_at(folder, file, address)
        }
        _ => false,
    }
}

/// Nova's own folders: their videos are downloads or caches, and would appear
/// twice.
#[cfg(not(target_os = "android"))]
fn own_folders() -> Vec<PathBuf> {
    vec![app_data_dir(), app_cache_dir(), torrent_cache_dir()]
}

/// Why a folder was not added, for the user.
fn cannot_add(error: scan::AddError) -> &'static str {
    use scan::AddError;
    match error {
        AddError::NotFound => "This folder could not be opened.",
        AddError::OwnFolder => "Nova already shows its own downloads.",
        AddError::Covered(_) => "A folder you added already includes this one.",
        AddError::Covers(_) => "This folder includes one you already added. Remove that one first.",
    }
}

/// An index can always be made again, so one that no longer reads is simply
/// absent. The list and the choices go through `read_json`, which keeps an
/// unreadable value instead of replacing it.
fn read_index(folder: &str) -> FolderIndex {
    storage::try_get_str(&index_key(folder))
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn write_index(folder: &str, index: &FolderIndex) {
    if let Ok(raw) = serde_json::to_string(index)
        && let Err(error) = storage::try_set_str(&index_key(folder), &raw)
    {
        storage::report(error);
    }
}

/// Our result over what is there now: a row the user changed since `base` was
/// read keeps that change.
fn merge(base: &FolderIndex, current: &FolderIndex, mut ours: FolderIndex) -> FolderIndex {
    let old: HashMap<&str, &LocalFile> = base
        .files
        .iter()
        .map(|file| (file.id.as_str(), file))
        .collect();
    let changed: HashMap<&str, &LocalFile> = current
        .files
        .iter()
        .filter(|file| {
            old.get(file.id.as_str())
                .is_some_and(|old| old.link != file.link)
        })
        .map(|file| (file.id.as_str(), file))
        .collect();
    for file in &mut ours.files {
        if let Some(changed) = changed.get(file.id.as_str()) {
            file.link = changed.link.clone();
        }
    }
    ours
}

impl Bridge {
    pub(super) fn setup_local_folders(&self) {
        self.wire_local_page();
        let bridge = self.clone();
        // An index of thousands of files takes a moment to read.
        std::thread::spawn(move || {
            let folders: Vec<Folder> = read_json(FOLDERS_KEY).unwrap_or_default();
            let indexes = folders
                .iter()
                .map(|folder| (folder.id.clone(), Arc::new(read_index(&folder.id))))
                .collect();
            let choices = read_json(CHOICES_KEY).unwrap_or_default();
            let lookups = read_json(LOOKUPS_KEY).unwrap_or_default();
            bridge.local_folders_loaded(folders, indexes, choices, lookups);
        });
        let bridge = self.clone();
        slint::Timer::single_shot(FIRST_SCAN_AFTER, move || {
            bridge.scan_stale_folders();
        });
    }

    fn local_folders_loaded(
        &self,
        folders: Vec<Folder>,
        indexes: HashMap<String, Arc<FolderIndex>>,
        choices: Choices,
        lookups: Lookups,
    ) {
        let next = {
            let mut state = self.shared.lock().unwrap();
            let state = &mut state.local_folders;
            state.folders = folders;
            state.indexes = indexes;
            state.revision += 1;
            state.choices = choices;
            state.lookups = lookups;
            state.loaded = true;
            state.next.take()
        };
        self.local_files_changed();
        if let Some(job) = next {
            self.start_local_job(job);
        }
    }

    /// Called from any thread after the list or a state changed.
    pub(super) fn local_folders_changed(&self) {
        self.publish_folders_soon(false);
    }

    /// The same when files or their titles changed: an open stream list may
    /// show other rows now.
    pub(super) fn local_files_changed(&self) {
        self.publish_folders_soon(true);
    }

    fn publish_folders_soon(&self, streams: bool) {
        let bridge = self.clone();
        // Not tied to the profile that was active when the work started:
        // folders are the same for all of them.
        let _ = profiles::invoke_account(move || {
            profiles::with_context(profiles::active_context(), || {
                bridge.publish_local_folders();
                if streams && bridge.shared.lock().unwrap().modal_item.is_some() {
                    bridge.apply_stream_filter();
                }
            });
        });
    }

    /// Look at the folders that were not looked at for a while.
    pub(super) fn scan_stale_folders(&self) {
        let stale: Vec<String> = {
            let state = self.shared.lock().unwrap();
            let state = &state.local_folders;
            if state.busy() {
                return;
            }
            state
                .folders
                .iter()
                .filter(|folder| {
                    state
                        .looked_at
                        .get(&folder.id)
                        .is_none_or(|at| at.elapsed() >= STALE)
                })
                .map(|folder| folder.id.clone())
                .collect()
        };
        if !stale.is_empty() {
            self.start_local_job(Job {
                folders: Some(stale),
                scan: true,
                manual: false,
            });
        }
    }

    pub(super) fn stop_folder_scan(&self) {
        let mut state = self.shared.lock().unwrap();
        state.local_folders.next = None;
        if let Some(worker) = &state.local_folders.worker {
            worker.cancel.store(true, Ordering::Release);
        }
    }

    pub(super) fn start_local_job(&self, job: Job) {
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut state = self.shared.lock().unwrap();
            let state = &mut state.local_folders;
            if !state.loaded || state.worker.is_some() {
                state.next = Some(match state.next.take() {
                    Some(waiting) => waiting.join(job),
                    None => job,
                });
                return;
            }
            state.worker = Some(Worker {
                cancel: cancel.clone(),
                folder: None,
            });
        }
        let bridge = self.clone();
        // The profile that is active now lends its library and addons.
        profiles::with_context(profiles::active_context(), || {
            profiles::thread::spawn(move || {
                // Whatever happens in between, the worker must not stay
                // "busy" for the rest of the run.
                struct Done(Bridge);
                impl Drop for Done {
                    fn drop(&mut self) {
                        let next = {
                            let Ok(mut state) = self.0.shared.lock() else {
                                return;
                            };
                            state.local_folders.worker = None;
                            state.local_folders.next.take()
                        };
                        self.0.local_folders_changed();
                        if let Some(job) = next {
                            self.0.start_local_job(job);
                        }
                    }
                }
                let _done = Done(bridge.clone());
                bridge.run_local_job(&job, &cancel);
            });
        });
    }

    fn run_local_job(&self, job: &Job, cancel: &AtomicBool) {
        let folders: Vec<Folder> = {
            let state = self.shared.lock().unwrap();
            state
                .local_folders
                .folders
                .iter()
                .filter(|folder| job.has(&folder.id))
                .cloned()
                .collect()
        };
        if job.scan {
            for folder in &folders {
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                self.scan_folder(folder, cancel);
            }
            if !cancel.load(Ordering::Acquire) {
                self.follow_moved_files();
            }
        }
        for folder in &folders {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            self.match_folder(&folder.id, job.manual, cancel);
        }
        let lookups = {
            let mut state = self.shared.lock().unwrap();
            let state = &mut state.local_folders;
            // Groups that no longer exist.
            let mut known = HashSet::new();
            for (id, index) in &state.indexes {
                known.extend(nova_local_media::choices::groups(id, &index.files).into_keys());
            }
            state.lookups.retain(|group, _| known.contains(group));
            state.lookups.clone()
        };
        write_json(LOOKUPS_KEY, &lookups);
    }

    fn scan_folder(&self, folder: &Folder, cancel: &AtomicBool) {
        let old = {
            let mut state = self.shared.lock().unwrap();
            let state = &mut state.local_folders;
            state.found = 0;
            state.looked_at.insert(folder.id.clone(), Instant::now());
            if let Some(worker) = &mut state.worker {
                worker.folder = Some(folder.id.clone());
            }
            state.indexes.get(&folder.id).cloned().unwrap_or_default()
        };
        self.local_folders_changed();
        let mut progress = |progress: scan::Progress<'_>| {
            self.shared.lock().unwrap().local_folders.found = progress.stats.videos;
            self.local_folders_changed();
        };
        #[cfg(target_os = "android")]
        let outcome = {
            let folders = self.shared.lock().unwrap().local_folders.folders.clone();
            own_files::read_folder(folder, &folders, &old, cancel, &mut progress)
        };
        #[cfg(not(target_os = "android"))]
        let outcome = scan::scan_path(
            folder,
            &old,
            &own_folders(),
            scan::Options::default(),
            cancel,
            &mut progress,
        );
        eprintln!(
            "nova: scanned folder {}: {:?} {:?}, {} new, {} changed, {} gone",
            &folder.id[..folder.id.len().min(8)],
            outcome.state,
            outcome.stats,
            outcome.added.len(),
            outcome.changed.len(),
            outcome.removed.len(),
        );
        let index = {
            let mut state = self.shared.lock().unwrap();
            let state = &mut state.local_folders;
            if let Some(worker) = &mut state.worker {
                worker.folder = None;
            }
            // Removed by the user while it was read.
            let Some(row) = state.folders.iter_mut().find(|row| row.id == folder.id) else {
                return;
            };
            row.state = outcome.state;
            if !outcome.cancelled
                && matches!(
                    outcome.state,
                    FolderState::Ready | FolderState::TooManyFiles
                )
            {
                row.scanned_at = now_secs();
            }
            let current = state.indexes.get(&folder.id).cloned().unwrap_or_default();
            let index = Arc::new(merge(&old, &current, outcome.index));
            state.set_index(&folder.id, index.clone());
            index
        };
        self.save_folder_list();
        if *index != *old {
            write_index(&folder.id, &index);
        }
        self.local_files_changed();
    }

    /// Choices of files that were moved or renamed go with them.
    fn follow_moved_files(&self) {
        let (folders, indexes, mut choices, revision) = {
            let state = self.shared.lock().unwrap();
            let state = &state.local_folders;
            (
                state.folders.clone(),
                state.indexes.clone(),
                state.choices.clone(),
                state.choices_revision,
            )
        };
        let rows: Vec<(&str, &[LocalFile])> = folders
            .iter()
            .filter_map(|folder| {
                Some((
                    folder.id.as_str(),
                    indexes.get(&folder.id)?.files.as_slice(),
                ))
            })
            .collect();
        let changed = choices.follow_moves(&rows, |folder_id, file| {
            folders
                .iter()
                .find(|folder| folder.id == folder_id)
                .and_then(|folder| file_at(folder, file))
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
                .and_then(|at| at.print())
        });
        if !changed {
            return;
        }
        let mut state = self.shared.lock().unwrap();
        // The user chose something in the meantime: the next scan tries again.
        if state.local_folders.choices_revision != revision {
            return;
        }
        state.local_folders.choices = choices;
        state.local_folders.choices_changed();
        drop(state);
        self.save_choices();
    }

    fn match_folder(&self, folder: &str, manual: bool, cancel: &AtomicBool) {
        let (base, choices, mut lookups, installed, entries) = {
            let state = self.shared.lock().unwrap();
            let local = &state.local_folders;
            let Some(index) = local.indexes.get(folder).cloned() else {
                return;
            };
            (
                index,
                local.choices.clone(),
                local.lookups.clone(),
                state.installed.clone(),
                state.entries.clone(),
            )
        };
        let sources = local_match::sources(&installed);
        let library = local_match::library(&entries);
        let fetch = |url: &str, time: Duration, limit: usize| {
            net::fetch_metadata_bytes(url, time, limit).map_err(|_| ())
        };
        let saved = |media_type: &str, id: &str| read_episodes_cache_for(media_type, id);
        // A restricted profile asks nothing: its addons and library are not
        // what the folder should be matched with.
        let finder = Finder::new(
            &sources,
            &library,
            &fetch,
            &saved,
            !profile_policy::restricted(),
            cancel,
        );
        let mut index = (*base).clone();
        let mut files = std::mem::take(&mut index.files);
        let mut shown = Instant::now();
        local_match::match_files(
            folder,
            &mut files,
            &choices,
            &mut lookups,
            &finder,
            local_match::Run {
                now: now_secs(),
                manual,
            },
            |files| {
                if shown.elapsed() >= PUBLISH_EVERY {
                    shown = Instant::now();
                    self.publish_matches(
                        folder,
                        &base,
                        FolderIndex {
                            files: files.to_vec(),
                            ..index.clone()
                        },
                    );
                }
            },
        );
        self.publish_matches(folder, &base, FolderIndex { files, ..index });
        self.shared.lock().unwrap().local_folders.lookups = lookups;
    }

    fn publish_matches(&self, folder: &str, base: &FolderIndex, ours: FolderIndex) {
        let index = {
            let mut state = self.shared.lock().unwrap();
            let state = &mut state.local_folders;
            // The folder may have been removed.
            let Some(current) = state.indexes.get(folder).cloned() else {
                return;
            };
            let index = Arc::new(merge(base, &current, ours));
            if *index == *current {
                return;
            }
            state.set_index(folder, index.clone());
            index
        };
        write_index(folder, &index);
        self.local_files_changed();
    }

    /// Always the newest, so the order of two saves does not matter.
    pub(super) fn save_choices(&self) {
        static WRITING: Mutex<()> = Mutex::new(());
        let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        let choices = self.shared.lock().unwrap().local_folders.choices.clone();
        write_json(CHOICES_KEY, &choices);
    }

    pub(super) fn save_folder_list(&self) {
        let folders = self.shared.lock().unwrap().local_folders.folders.clone();
        write_json(FOLDERS_KEY, &folders);
    }

    /// Saves the index off the UI thread. Always the newest one, so the order
    /// of two saves does not matter.
    pub(super) fn save_index_later(&self, folder: &str) {
        static WRITING: Mutex<()> = Mutex::new(());
        let bridge = self.clone();
        let folder = folder.to_owned();
        std::thread::spawn(move || {
            let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
            let index = bridge
                .shared
                .lock()
                .unwrap()
                .local_folders
                .indexes
                .get(&folder)
                .cloned();
            if let Some(index) = index {
                write_index(&folder, &index);
            }
        });
    }

    /// Ask for a folder. Restricted profiles need the PIN, as for addons.
    #[cfg(not(target_os = "android"))]
    pub(super) fn add_video_folder(&self) {
        if !self.require_profile_management() {
            return;
        }
        let bridge = self.clone();
        profiles::thread::spawn(move || {
            let Some(path) = rfd::FileDialog::new()
                .set_title(text::tr("Add folder"))
                .pick_folder()
            else {
                return;
            };
            if let Err(message) = bridge.add_folder_path(&path) {
                let _ = profiles::invoke_from_event_loop(move || bridge.file_notice(message));
            }
        });
    }

    #[cfg(target_os = "android")]
    pub(super) fn add_video_folder(&self) {
        self.pick_video_folder(None);
    }

    /// The right to read a folder is gone: ask for the same one again.
    #[cfg(target_os = "android")]
    pub(super) fn allow_video_folder(&self, id: &str) {
        let place = {
            let state = self.shared.lock().unwrap();
            let folder = state.local_folders.folders.iter().find(|row| row.id == id);
            folder.map(|folder| folder.place.clone())
        };
        match place {
            Some(Place::Tree { uri }) => self.pick_video_folder(Some(uri)),
            Some(Place::DeviceVideos) => self.show_device_videos(true),
            _ => {}
        }
    }

    /// "Videos on this device". Android asks the user for the right to see
    /// them, only now; without it the switch goes back.
    #[cfg(target_os = "android")]
    pub(super) fn show_device_videos(&self, on: bool) {
        let folder = Folder::new("", Place::DeviceVideos);
        if !on {
            self.remove_video_folder(&folder.id);
            // The profile may not be allowed to.
            self.publish_local_folders();
            return;
        }
        if !self.require_profile_management() {
            self.publish_local_folders();
            return;
        }
        let bridge = self.clone();
        profiles::thread::spawn(move || {
            let allowed = own_files::ask_for_videos();
            if allowed {
                bridge.add_device_videos(folder);
            }
            let _ = profiles::invoke_from_event_loop(move || {
                bridge.publish_local_folders();
                if !allowed {
                    bridge.file_notice(
                        "Nova may not see the videos on this device. You can allow it in the Android settings of Nova.",
                    );
                }
            });
        });
    }

    #[cfg(any(target_os = "android", test))]
    fn add_device_videos(&self, folder: Folder) {
        let id = folder.id.clone();
        let known = {
            let state = self.shared.lock().unwrap();
            state.local_folders.folders.iter().any(|row| row.id == id)
        };
        if known {
            self.scan_added_folder(&id);
        } else {
            let _ = self.add_folder(folder);
        }
    }

    /// `again` is a folder that was added before.
    #[cfg(target_os = "android")]
    fn pick_video_folder(&self, again: Option<String>) {
        if !self.require_profile_management() {
            return;
        }
        let bridge = self.clone();
        profiles::thread::spawn(move || {
            let added = match own_files::pick_folder(again.as_deref()) {
                Ok(Some((uri, _))) if again.as_ref().is_some_and(|again| *again != uri) => {
                    bridge.release_unused(&uri);
                    Err("This is another folder. Choose the same one again.")
                }
                Ok(Some((uri, name))) => {
                    let added = bridge.add_folder_tree(&uri, &name);
                    if added.is_err() {
                        bridge.release_unused(&uri);
                    }
                    added.map(|_| ())
                }
                Ok(None) => Ok(()),
                Err(message) => Err(message),
            };
            if let Err(message) = added {
                let _ = profiles::invoke_from_event_loop(move || bridge.file_notice(message));
            }
        });
    }

    /// Android keeps the right to read a folder until it is given back.
    #[cfg(target_os = "android")]
    fn release_unused(&self, uri: &str) {
        let state = self.shared.lock().unwrap();
        let used = state
            .local_folders
            .folders
            .iter()
            .any(|folder| matches!(&folder.place, Place::Tree { uri: own } if own == uri));
        drop(state);
        if !used {
            own_files::release(uri);
        }
    }

    /// Add a folder that has an address, or read it again when it is there.
    #[cfg(any(target_os = "android", test))]
    pub(super) fn add_folder_tree(&self, uri: &str, name: &str) -> Result<String, &'static str> {
        use nova_local_media::documents::{check_new_tree, folder_name};
        let mut folder = Folder::new(
            folder_name(uri, name),
            Place::Tree {
                uri: uri.to_owned(),
            },
        );
        if folder.name.is_empty() {
            folder.name = text::tr("Device storage").to_owned();
        }
        let folders = self.shared.lock().unwrap().local_folders.folders.clone();
        if folders.iter().any(|known| known.id == folder.id) {
            self.scan_added_folder(&folder.id);
            return Ok(folder.id);
        }
        check_new_tree(uri, &folders).map_err(cannot_add)?;
        self.add_folder(folder)
    }

    /// Not on the UI thread: a network folder can take long to answer.
    #[cfg(not(target_os = "android"))]
    pub(super) fn add_folder_path(&self, path: &std::path::Path) -> Result<String, &'static str> {
        let folders = self.shared.lock().unwrap().local_folders.folders.clone();
        scan::check_new_folder(path, &own_folders(), &folders).map_err(cannot_add)?;
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        self.add_folder(Folder::new(
            name,
            Place::Path {
                path: path.to_owned(),
            },
        ))
    }

    fn add_folder(&self, folder: Folder) -> Result<String, &'static str> {
        let id = folder.id.clone();
        {
            let mut state = self.shared.lock().unwrap();
            let state = &mut state.local_folders;
            if state.folders.iter().any(|known| known.id == id) {
                return Err("A folder you added already includes this one.");
            }
            state.folders.push(folder);
        }
        self.save_folder_list();
        self.local_folders_changed();
        self.scan_added_folder(&id);
        Ok(id)
    }

    fn scan_added_folder(&self, id: &str) {
        let mut folders = vec![id.to_owned()];
        folders.extend(self.device_videos_folder().filter(|device| device != id));
        self.start_local_job(Job {
            folders: Some(folders),
            scan: true,
            manual: true,
        });
    }

    /// The device's videos leave out what other folders show, so they are read
    /// again when a folder comes or goes.
    fn device_videos_folder(&self) -> Option<String> {
        let state = self.shared.lock().unwrap();
        let mut folders = state.local_folders.folders.iter();
        let folder = folders.find(|folder| folder.place == Place::DeviceVideos)?;
        Some(folder.id.clone())
    }

    /// Nova forgets the folder. Its files are not touched, and what the user
    /// chose for them is kept in case the folder comes back.
    pub(super) fn remove_video_folder(&self, id: &str) {
        if !self.require_profile_management() {
            return;
        }
        #[cfg(target_os = "android")]
        let place = {
            let state = self.shared.lock().unwrap();
            let folder = state.local_folders.folders.iter().find(|row| row.id == id);
            folder.map(|folder| folder.place.clone())
        };
        {
            let mut state = self.shared.lock().unwrap();
            let state = &mut state.local_folders;
            if state.scanning(id)
                && let Some(worker) = &state.worker
            {
                worker.cancel.store(true, Ordering::Release);
            }
            state.folders.retain(|folder| folder.id != id);
            state.indexes.remove(id);
            state.revision += 1;
            state.looked_at.remove(id);
        }
        self.save_folder_list();
        storage::remove(&index_key(id));
        self.local_files_changed();
        #[cfg(target_os = "android")]
        if let Some(Place::Tree { uri }) = place {
            let bridge = self.clone();
            // The system answers this, so not on the UI thread.
            std::thread::spawn(move || bridge.release_unused(&uri));
            if let Some(device) = self.device_videos_folder() {
                self.start_local_job(Job {
                    folders: Some(vec![device]),
                    scan: true,
                    manual: false,
                });
            }
        }
    }
}

#[cfg(all(test, feature = "desktop"))]
mod tests {
    use super::*;
    use crate::{DetailBridge, LocalFoldersBridge};
    use nova_local_media::Link;
    use std::path::Path;

    #[test]
    fn waiting_jobs_join() {
        let one = |id: &str, scan| Job {
            folders: Some(vec![id.into()]),
            scan,
            manual: false,
        };
        let both = one("b", false).join(one("a", true)).join(one("a", false));
        assert_eq!(both.folders, Some(vec!["a".into(), "b".into()]));
        assert!(both.scan && !both.manual);
        assert!(both.has("a") && !both.has("c"));
        let all = both.join(Job {
            folders: None,
            scan: false,
            manual: true,
        });
        assert!(all.has("c") && all.scan && all.manual);
    }

    #[test]
    fn newer_match_of_a_row_wins_over_the_scan() {
        let index = |link: Link| FolderIndex {
            files: vec![LocalFile {
                id: "one".into(),
                link,
                ..Default::default()
            }],
            ..Default::default()
        };
        let suggested = Link::Suggested { titles: Vec::new() };
        let merged = merge(
            &index(Link::None),
            &index(Link::Ignored),
            index(suggested.clone()),
        );
        assert_eq!(merged.files[0].link, Link::Ignored);
        let merged = merge(
            &index(Link::None),
            &index(Link::None),
            index(suggested.clone()),
        );
        assert_eq!(merged.files[0].link, suggested);
    }

    /// Runs the test again in a process with its own storage and event loop.
    /// Returns the root there, `None` in the first process.
    fn own_process(name: &str) -> Option<PathBuf> {
        const ROOT: &str = "NOVA_LOCAL_FOLDERS_TEST_ROOT";
        if let Some(root) = std::env::var_os(ROOT) {
            return Some(PathBuf::from(root));
        }
        let root = std::env::temp_dir().join(format!(
            "nova-{name}-{}-{}",
            std::process::id(),
            nova_config::now_ms()
        ));
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .env(ROOT, &root)
            .args([
                "--exact",
                &format!("app::local_folders::tests::{name}"),
                "--nocapture",
            ])
            .output()
            .unwrap();
        let complete = root.join("complete").is_file();
        let _ = std::fs::remove_dir_all(&root);
        let text = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success() && complete, "{text}");
        // The log can be shared: no name of a file or folder, and no path.
        for secret in ["Private", "Omens", "Mystery"] {
            assert!(!text.contains(secret), "{text}");
        }
        None
    }

    fn video(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // Smaller files are taken for samples. No disk space is used.
        std::fs::File::create(path)
            .unwrap()
            .set_len(2 << 20)
            .unwrap();
    }

    fn entry(type_: &str, id: &str, name: &str, year: &str) -> LibraryEntry {
        LibraryEntry {
            id: id.into(),
            type_: type_.into(),
            name: name.into(),
            year: year.into(),
            poster_url: String::new(),
            background_url: String::new(),
            genres: Vec::new(),
            description: String::new(),
            categories: Vec::new(),
            watch_status: WatchStatus::Auto,
            imported_tracking_status: None,
            added_at_secs: 1,
        }
    }

    fn episodes(id: &str) -> Vec<Video> {
        (1..=3)
            .map(|number| Video {
                id: format!("{id}:1:{number}"),
                season: Some(1),
                episode: Some(number),
                ..Default::default()
            })
            .collect()
    }

    fn open_title(bridge: &Bridge, type_: &str, id: &str, request: &str, videos: Vec<Video>) {
        bridge.shared.lock().unwrap().modal_item = Some(ModalItem {
            details: Default::default(),
            open_token: Arc::new(()),
            pending_watch_now: None,
            episodes_loading: false,
            id: id.into(),
            type_: type_.into(),
            request_id: request.into(),
            videos,
            season_backdrops: HashMap::new(),
            seasons: vec![1],
            season_index: 0,
            episode_page: 0,
            name: "Good Omens".into(),
            year: String::new(),
            poster_url: String::new(),
            background_url: String::new(),
            logo_url: String::new(),
            description: String::new(),
            genres: Vec::new(),
        });
        bridge.apply_stream_filter();
    }

    fn scan(bridge: &Bridge) {
        bridge.run_local_job(
            &Job {
                folders: None,
                scan: true,
                manual: false,
            },
            &AtomicBool::new(false),
        );
        bridge.publish_local_folders();
        bridge.apply_stream_filter();
    }

    fn new_bridge(app: &AppWindow, root: &Path) -> Bridge {
        let player = crate::player::Player::setup(app);
        let bridge = Bridge::new(
            app.as_weak(),
            Arc::new(AtomicU64::new(0)),
            player,
            DownloadCoordinator::new(root.join("downloads")),
        );
        bridge.wire_local_page();
        bridge.local_folders_loaded(
            read_json(FOLDERS_KEY).unwrap_or_default(),
            read_json::<Vec<Folder>>(FOLDERS_KEY)
                .unwrap_or_default()
                .iter()
                .map(|folder| (folder.id.clone(), Arc::new(read_index(&folder.id))))
                .collect(),
            read_json(CHOICES_KEY).unwrap_or_default(),
            read_json(LOOKUPS_KEY).unwrap_or_default(),
        );
        bridge.publish_local_folders();
        bridge
    }

    /// Reading one needs Android; what happens to the list does not.
    #[test]
    fn android_folders_are_added_once_and_can_be_allowed_again() {
        let Some(root) = own_process("android_folders_are_added_once_and_can_be_allowed_again")
        else {
            return;
        };
        i_slint_backend_testing::init_integration_test_with_system_time();
        storage::init_at(&root);
        profiles::initialize().unwrap();
        let app = AppWindow::new().unwrap();
        let bridge = new_bridge(&app, &root);
        let uri = |id: &str| format!("content://com.android.externalstorage.documents/tree/{id}");
        let videos = uri("primary%3APrivate%2FVideos");
        let id = bridge.add_folder_tree(&videos, "Videos").unwrap();
        // The same folder again gives the right back, it is not a second one.
        assert_eq!(bridge.add_folder_tree(&videos, "Videos").unwrap(), id);
        assert_eq!(
            bridge.add_folder_tree(&uri("primary%3APrivate%2FVideos%2FOld"), "Old"),
            Err("A folder you added already includes this one.")
        );
        assert_eq!(
            bridge.add_folder_tree(&uri("primary%3APrivate"), "Private"),
            Err("This folder includes one you already added. Remove that one first.")
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while bridge.shared.lock().unwrap().local_folders.busy() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        bridge.publish_local_folders();
        let row = app.global::<LocalFoldersBridge>().get_folders();
        assert_eq!(row.row_count(), 1);
        let row = row.row_data(0).unwrap();
        assert_eq!(row.name, "Videos");
        assert_eq!(row.place, "Private/Videos");
        let saved: Vec<Folder> = read_json(FOLDERS_KEY).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].place, Place::Tree { uri: videos });

        // The switch may be flipped twice before the first answer.
        for _ in 0..2 {
            bridge.add_device_videos(Folder::new("", Place::DeviceVideos));
        }
        bridge.publish_local_folders();
        let page = app.global::<LocalFoldersBridge>();
        assert!(page.get_device_videos());
        let rows = page.get_folders();
        assert_eq!(rows.row_count(), 2);
        assert_eq!(rows.row_data(1).unwrap().name, "Videos on this device");
        std::fs::write(root.join("complete"), b"yes").unwrap();
    }

    #[test]
    fn folder_from_scan_to_playing() {
        let Some(root) = own_process("folder_from_scan_to_playing") else {
            return;
        };
        i_slint_backend_testing::init_integration_test_with_system_time();
        storage::init_at(&root);
        profiles::initialize().unwrap();
        let folder = root.join("Private");
        let show = folder.join("Good Omens (2019)/Season 1");
        let first = show.join("Good Omens (2019) - S01E01 - 1080p HEVC.mkv");
        let second = show.join("Good Omens (2019) - S01E02 - 1080p HEVC.mkv");
        let low = show.join("Good Omens (2019) - S01E01 - 720p.mkv");
        let unknown = folder.join("Mystery.Show.S01E01.mkv");
        for path in [&first, &second, &low, &unknown] {
            video(path);
        }
        std::fs::write(
            first.with_extension("hr.srt"),
            "1\n00:00:01,000 --> 00:00:02,000\nBok\n",
        )
        .unwrap();
        let everything = || {
            let mut all: Vec<(PathBuf, u64)> = walk(&folder);
            all.sort();
            all
        };
        fn walk(dir: &Path) -> Vec<(PathBuf, u64)> {
            std::fs::read_dir(dir)
                .unwrap()
                .flat_map(|row| {
                    let row = row.unwrap();
                    if row.file_type().unwrap().is_dir() {
                        walk(&row.path())
                    } else {
                        vec![(row.path(), row.metadata().unwrap().len())]
                    }
                })
                .collect()
        }
        let before = everything();

        let app = AppWindow::new().unwrap();
        let bridge = new_bridge(&app, &root);
        let id = "tt1869454";
        write_episodes_cache_for("series", id, &episodes(id));
        bridge.shared.lock().unwrap().entries =
            vec![entry("series", id, "Good Omens", "2019-2023")];
        // The worker starts by itself; the test does its work here instead.
        bridge.shared.lock().unwrap().local_folders.worker = Some(Worker {
            cancel: Arc::default(),
            folder: None,
        });
        let folder_id = bridge.add_folder_path(&folder).unwrap();
        assert!(bridge.add_folder_path(&show).is_err(), "already included");
        scan(&bridge);
        let page = app.global::<LocalFoldersBridge>();
        let row = page.get_folders().row_data(0).unwrap();
        assert_eq!(row.name, "Private");
        assert!(
            row.status
                .starts_with("4 videos, 3 matched. Scanned just now."),
            "{}",
            row.status
        );
        assert_eq!(row.new_titles, 0, "it is in the library already");
        assert_eq!(
            bridge.shared.lock().unwrap().entries.len(),
            1,
            "nothing is added to the library by itself"
        );

        // The stream list: best picture first, under its own pill.
        let first_id = format!("{id}:1:1");
        open_title(&bridge, "series", id, &first_id, episodes(id));
        let streams = app.get_streams();
        assert_eq!(streams.row_count(), 2);
        let row = streams.row_data(0).unwrap();
        assert_eq!(row.quality, "1080p");
        assert_eq!(row.addon, "On this device · Private");
        assert!(
            row.meta.contains("HEVC") && row.meta.contains("Subs HR"),
            "{}",
            row.meta
        );
        assert!(!row.downloadable && !row.is_download);
        assert_eq!(streams.row_data(1).unwrap().quality, "720p");
        assert_eq!(app.get_stream_addons().row_data(0).unwrap(), "Your files");
        assert_eq!(app.get_streams_hint(), "", "not \"No streams found.\"");
        assert_eq!(
            app.global::<DetailBridge>()
                .get_stream_addon_counts()
                .row_data(1),
            Some(2)
        );
        // An addon opened under another id shows them only when ids agree.
        open_title(
            &bridge,
            "series",
            "tt9999999",
            "tt9999999:1:1",
            episodes("tt9999999"),
        );
        assert_eq!(app.get_streams().row_count(), 0);

        // Playing one counts for the title, like any other source.
        open_title(&bridge, "series", id, &first_id, episodes(id));
        bridge.stream_picked(0);
        {
            let state = bridge.shared.lock().unwrap();
            let context = &state.playback_intent.as_ref().unwrap().context;
            assert!(context.own_file);
            assert_eq!(context.media_id, id);
            assert_eq!(context.request_id, first_id);
            assert_eq!(state.local_play.subtitles().len(), 1);
        }
        let subtitle = bridge.local_subtitle("nova-file:0").unwrap().unwrap();
        assert!(String::from_utf8_lossy(&subtitle).contains("Bok"));
        assert!(bridge.local_subtitle("nova-file:1").unwrap().is_err());
        assert!(bridge.local_subtitle("https://x/sub.srt").is_none());

        // The next episode is there too, without asking anyone.
        let next = bridge.local_rows_for_next("series", id, &episodes(id)[1]);
        assert_eq!(next.len(), 1);
        assert!(
            bridge
                .local_rows_for_next("series", id, &episodes(id)[2])
                .is_empty()
        );
        // A paired device gets no names.
        for offer in bridge.local_offers("series", id, &first_id) {
            let text = format!("{} {} {}", offer.display, offer.addon, offer.card.title);
            assert!(
                !text.contains("Omens") && !text.contains("Private"),
                "{text}"
            );
        }

        // Nothing that removes downloads touches the user's files.
        bridge
            .shared
            .lock()
            .unwrap()
            .download_settings
            .auto_delete_watched = true;
        bridge.auto_delete_watched_downloads(id, std::slice::from_ref(&first_id));
        bridge.finish_playback_request();
        assert!(bridge.local_subtitle("nova-file:0").unwrap().is_err());
        for job in bridge.downloads.jobs() {
            bridge.downloads.remove(&job.id);
        }
        assert_eq!(everything(), before);

        // Unplugged: rows go, the index stays.
        let away = root.join("away");
        std::fs::rename(&folder, &away).unwrap();
        scan(&bridge);
        let row = page.get_folders().row_data(0).unwrap();
        assert!(row.warning);
        assert_eq!(row.status, "Not connected");
        assert_eq!(row.note, "4 videos come back when you connect it.");
        assert_eq!(page.get_choices().row_count(), 0);
        assert_eq!(app.get_streams().row_count(), 0);
        // An empty mount point is the same.
        std::fs::create_dir(&folder).unwrap();
        scan(&bridge);
        assert_eq!(read_index(&folder_id).files.len(), 4);
        std::fs::remove_dir(&folder).unwrap();
        std::fs::rename(&away, &folder).unwrap();
        scan(&bridge);
        assert_eq!(app.get_streams().row_count(), 2);

        // After a restart everything is still there.
        let app = AppWindow::new().unwrap();
        let bridge = new_bridge(&app, &root);
        assert_eq!(
            app.global::<LocalFoldersBridge>().get_folders().row_count(),
            1
        );
        open_title(&bridge, "series", id, &first_id, episodes(id));
        assert_eq!(app.get_streams().row_count(), 2);

        // A restricted profile sees neither the page nor the names.
        let owner = profiles::ProfileStore::capture();
        let set_restricted = |restricted| {
            let policy = profile_policy::ProfilePolicy {
                pin: "0012".into(),
                restricted,
                ..Default::default()
            };
            let policy = serde_json::to_string(&policy).unwrap();
            owner.write(profile_policy::KEY, &policy).unwrap();
        };
        set_restricted(true);
        bridge.publish_local_folders();
        assert!(
            bridge
                .local_rows("series", id, &first_id, &episodes(id))
                .is_empty()
        );
        assert!(bridge.local_row_actions().is_empty());
        let page = app.global::<LocalFoldersBridge>();
        assert!(!page.get_offered());
        assert_eq!(page.get_folders().row_count(), 0);
        assert_eq!(page.get_choices().row_count(), 0);

        // Removing the folder forgets it and leaves the files.
        set_restricted(false);
        bridge.publish_local_folders();
        bridge.remove_video_folder(&folder_id);
        assert_eq!(read_json::<Vec<Folder>>(FOLDERS_KEY), Some(Vec::new()));
        assert_eq!(storage::try_get_str(&index_key(&folder_id)).unwrap(), None);
        assert_eq!(everything(), before);
        std::fs::write(root.join("complete"), []).unwrap();
    }

    #[test]
    fn title_chosen_by_hand() {
        let Some(root) = own_process("title_chosen_by_hand") else {
            return;
        };
        i_slint_backend_testing::init_integration_test_with_system_time();
        storage::init_at(&root);
        profiles::initialize().unwrap();
        let folder = root.join("Private");
        for number in 1..=3 {
            video(&folder.join(format!("Mystery/Mystery - 1x0{number}.mkv")));
        }
        let app = AppWindow::new().unwrap();
        let bridge = new_bridge(&app, &root);
        for id in ["tt0000201", "tt0000202"] {
            write_episodes_cache_for("series", id, &episodes(id));
        }
        // Two titles with the same name, both known only from the library.
        bridge.shared.lock().unwrap().entries = vec![
            entry("series", "tt0000201", "Mystery", "1990"),
            entry("series", "tt0000202", "Mystery", "2010"),
        ];
        bridge.shared.lock().unwrap().local_folders.worker = Some(Worker {
            cancel: Arc::default(),
            folder: None,
        });
        bridge.add_folder_path(&folder).unwrap();
        scan(&bridge);
        let page = app.global::<LocalFoldersBridge>();
        assert_eq!(page.get_choices().row_count(), 1);
        let row = page.get_choices().row_data(0).unwrap();
        assert_eq!(row.name, "Mystery");
        assert_eq!(row.note, "3 videos. 2 series have this name.");

        page.invoke_open_match(row.id.clone());
        assert!(page.get_match_open());
        assert_eq!(page.get_match_label(), "3 videos in Mystery");
        assert_eq!(page.get_match_files().row_count(), 2);
        assert_eq!(page.get_match_more(), "and 1 more");
        assert_eq!(page.get_match_query(), "Mystery");
        assert!(page.get_folder_offered() && page.get_whole_folder());
        assert!(!page.get_can_use());
        bridge.test_results(&["tt0000201", "tt0000202"], &episodes("tt0000202"));
        assert_eq!(page.get_results().row_count(), 2);
        assert_eq!(
            page.get_results().row_data(1).unwrap().fit,
            "All 3 videos fit"
        );
        assert_eq!(page.get_selected(), -1, "two fit, so the user decides");
        page.invoke_pick(1);
        assert!(page.get_can_use());
        page.invoke_use_title();
        assert!(!page.get_match_open());
        bridge.publish_local_folders();
        assert_eq!(page.get_choices().row_count(), 0);
        let status = page.get_folders().row_data(0).unwrap().status;
        assert!(status.starts_with("3 videos, 3 matched."), "{status}");
        let request = "tt0000202:1:2";
        let rows = bridge.local_rows("series", "tt0000202", request, &episodes("tt0000202"));
        assert_eq!(rows.len(), 1);
        // The choice stays through a new scan, also for a new file.
        video(&folder.join("Mystery/Mystery - 1x02 - again.mkv"));
        scan(&bridge);
        let rows = bridge.local_rows("series", "tt0000202", request, &episodes("tt0000202"));
        assert_eq!(rows.len(), 2);

        // "Wrong episode?": this file is really the third one.
        let StreamSource::Local { file_id } = &rows[0].source else {
            panic!("not an own file");
        };
        bridge.open_match_for_file(file_id);
        assert!(page.get_match_open() && page.get_can_undo());
        assert!(!page.get_whole_folder());
        bridge.test_results(&["tt0000202"], &episodes("tt0000202"));
        page.invoke_pick(0);
        page.invoke_step_season(1);
        assert_eq!(page.get_season(), 1);
        for _ in 0..3 {
            page.invoke_step_episode(1);
        }
        assert_eq!(page.get_episode(), 3);
        page.invoke_use_title();
        let shown = |number: u32| {
            bridge
                .local_rows(
                    "series",
                    "tt0000202",
                    &format!("tt0000202:1:{number}"),
                    &episodes("tt0000202"),
                )
                .len()
        };
        assert_eq!((shown(2), shown(3)), (1, 2));

        // Ignored, and back again.
        bridge.open_match_for_file(file_id);
        page.invoke_ignore_files();
        assert_eq!((shown(2), shown(3)), (1, 1));
        bridge.publish_local_folders();
        assert_eq!(page.get_ignored(), "1 ignored video");
        page.invoke_show_ignored();
        bridge.publish_local_folders();
        assert_eq!(page.get_ignored(), "");
        std::fs::write(root.join("complete"), []).unwrap();
    }
}
