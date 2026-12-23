//! Where one of the user's own files is. It has a path, or on Android an
//! address that another application answers for: nothing but a stream of bytes.
//!
//! Files are only read. Their names, paths and addresses never go to a log.
use nova_local_media::choices::Print;
use std::path::{Path, PathBuf};

#[derive(Clone, PartialEq, Eq)]
pub(super) enum FileAt {
    Path(PathBuf),
    /// `content://…`; opening it can take long, so not on the UI thread.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    Document(String),
}

impl From<PathBuf> for FileAt {
    fn from(path: PathBuf) -> Self {
        FileAt::Path(path)
    }
}

impl FileAt {
    /// What the player opens. The player may open only the last document that
    /// this was asked for, so an address that came with a stream opens nothing.
    pub(super) fn for_player(&self) -> String {
        match self {
            FileAt::Path(path) => path.to_string_lossy().into_owned(),
            FileAt::Document(address) => {
                #[cfg(target_os = "android")]
                android::allow(address);
                address.clone()
            }
        }
    }

    /// False when the file is surely gone. What a document is shows only when
    /// it opens; the player says so then.
    pub(super) fn may_be_there(&self) -> bool {
        match self {
            FileAt::Path(path) => path.is_file(),
            FileAt::Document(_) => true,
        }
    }

    pub(super) fn open(&self) -> std::io::Result<std::fs::File> {
        match self {
            FileAt::Path(path) => std::fs::File::open(path),
            #[cfg(target_os = "android")]
            FileAt::Document(address) => {
                android::open(address).map_err(|_| std::io::ErrorKind::NotFound.into())
            }
            #[cfg(not(target_os = "android"))]
            FileAt::Document(_) => Err(std::io::ErrorKind::Unsupported.into()),
        }
    }

    pub(super) fn print(&self) -> std::io::Result<Print> {
        Print::read(&mut self.open()?)
    }
}

/// A file that was opened by itself, outside the user's folders.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct OwnFile {
    pub at: FileAt,
    /// Its name, with the folders above it when they are known. For showing
    /// and for finding the title.
    pub rel: String,
}

impl From<PathBuf> for OwnFile {
    fn from(path: PathBuf) -> Self {
        Self {
            rel: near_path(&path),
            at: path.into(),
        }
    }
}

/// The parser wants a relative path. The two folders above a file can hold
/// the show's name and the season; more would only add noise.
pub(super) fn near_path(path: &Path) -> String {
    let mut parts: Vec<_> = path
        .components()
        .rev()
        .take(3)
        .filter_map(|part| match part {
            std::path::Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    parts.reverse();
    parts.join("/")
}

#[cfg(target_os = "android")]
pub(super) use android::{
    ask_for_videos, pick_folder, pick_video, poll_opened, read_folder, release, setup,
};

#[cfg(target_os = "android")]
mod android {
    use super::*;
    use crate::app::{Bridge, profile_policy, profiles};
    use crate::player::{DocumentError, checked_document};
    use nova_android::documents::{Documents, Failure, Listing, Picked};
    use nova_local_media::documents::{
        self, DeviceTree, DeviceVideo, DocumentTree, Listed, Provider,
    };
    use nova_local_media::scan::{self, Entry, ListError, Meta, Options, Outcome, Progress};
    use nova_local_media::{Folder, FolderIndex, Place};
    use slint::ComponentHandle;
    use std::os::fd::OwnedFd;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    static DOCUMENTS: Documents = Documents::new("dev.misob.nova.NovaDocuments");
    /// The document that the player may open.
    static PLAYING: Mutex<String> = Mutex::new(String::new());

    pub(super) fn allow(address: &str) {
        address.clone_into(&mut PLAYING.lock().unwrap());
    }

    fn descriptor(address: &str) -> Result<OwnedFd, DocumentError> {
        DOCUMENTS.open(address).map_err(|failure| match failure {
            Failure::NoPermission => DocumentError::NoPermission,
            Failure::NotFound => DocumentError::NotFound,
            Failure::Other => DocumentError::Other,
        })
    }

    /// Any file: subtitles and `.nfo` files too.
    pub(super) fn open(address: &str) -> Result<std::fs::File, DocumentError> {
        descriptor(address).map(std::fs::File::from)
    }

    /// Let the player open the user's files.
    pub(in crate::app) fn setup() {
        crate::player::set_document_opener(|address| {
            if *PLAYING.lock().unwrap() != address {
                return Err(DocumentError::NoPermission);
            }
            descriptor(address)
        });
    }

    /// Ask for one video and wait for the answer. An error is what the user
    /// reads, in English.
    pub(in crate::app) fn pick_video() -> Result<Option<(OwnFile, Print)>, &'static str> {
        // Older Androids do not know every kind of video by name.
        const TYPES: [&str; 3] = [
            "video/*",
            "application/x-matroska",
            "application/octet-stream",
        ];
        let picked = match DOCUMENTS.pick_file(&TYPES) {
            Picked::Document { address, name } => Some(readable(address, name)?),
            Picked::Cancelled => None,
            Picked::Unavailable => return Err("This device has no app to choose files with."),
        };
        wait_for_foreground();
        Ok(picked)
    }

    /// The file and its print, or why it does not play.
    fn readable(address: String, name: String) -> Result<(OwnFile, Print), &'static str> {
        let mut file = descriptor(&address)
            .and_then(checked_document)
            .map_err(DocumentError::text)?;
        let print = Print::read(&mut file).map_err(|_| DocumentError::Other.text())?;
        let rel = documents::near(&address, &name);
        let at = FileAt::Document(address);
        Ok((OwnFile { at, rel }, print))
    }

    /// Ask for a folder and wait for the answer: its address and name. The
    /// right to read it stays until [`release`].
    pub(in crate::app) fn pick_folder(
        near: Option<&str>,
    ) -> Result<Option<(String, String)>, &'static str> {
        match DOCUMENTS.pick_folder(near) {
            Picked::Document { address, name } => Ok(Some((address, name))),
            Picked::Cancelled => Ok(None),
            Picked::Unavailable => {
                Err("This device cannot choose folders. Switch on “Videos on this device” instead.")
            }
        }
    }

    pub(in crate::app) fn release(tree: &str) {
        DOCUMENTS.release(tree);
    }

    /// Ask for the right to see the device's videos, unless it is given.
    pub(in crate::app) fn ask_for_videos() -> bool {
        DOCUMENTS.ask_for_videos()
    }

    /// Another application answers, and it can hang: a memory card that dies
    /// must not keep the scan busy for ever.
    fn in_time<T: Send + 'static>(
        ask: impl FnOnce() -> Result<T, Failure> + Send + 'static,
    ) -> Result<T, ListError> {
        const LONGEST: Duration = Duration::from_secs(20);
        let (answer, wait) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = answer.send(ask());
        });
        match wait.recv_timeout(LONGEST) {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(Failure::NoPermission)) => Err(ListError::NoPermission),
            Ok(Err(Failure::NotFound)) => Err(ListError::NotFound),
            Ok(Err(Failure::Other)) => Err(ListError::Other(std::io::ErrorKind::Other.into())),
            Err(_) => Err(ListError::Other(std::io::ErrorKind::TimedOut.into())),
        }
    }

    struct PickedFolder {
        tree: String,
    }

    impl Provider for PickedFolder {
        fn children(&self, parent: Option<&str>) -> Result<Listed, ListError> {
            let tree = self.tree.clone();
            let parent = parent.map(str::to_owned);
            let Listing { rows, complete } =
                in_time(move || DOCUMENTS.children(&tree, parent.as_deref()))?;
            let entries = rows
                .into_iter()
                .map(|row| Entry {
                    meta: row.size.map(|size| Meta {
                        size,
                        mtime: seconds(row.modified),
                    }),
                    name: row.name,
                    doc: Some(row.id),
                    is_dir: row.is_dir,
                    is_link: false,
                })
                .collect();
            Ok(Listed { entries, complete })
        }

        fn open(&self, id: &str) -> std::io::Result<std::fs::File> {
            open_in_time(Documents::address(&self.tree, id))
        }
    }

    fn open_in_time(address: String) -> std::io::Result<std::fs::File> {
        in_time(move || DOCUMENTS.open(&address))
            .map(std::fs::File::from)
            .map_err(|error| match error {
                ListError::NotFound => std::io::ErrorKind::NotFound.into(),
                ListError::NoPermission => std::io::ErrorKind::PermissionDenied.into(),
                ListError::Other(error) => error,
            })
    }

    fn seconds(milliseconds: Option<i64>) -> u64 {
        milliseconds.map_or(0, |ms| u64::try_from(ms / 1000).unwrap_or(0))
    }

    /// The device's videos, without those that one of `folders` shows.
    fn device_videos(folders: &[Folder]) -> Result<impl scan::Tree, ListError> {
        let Listing { rows, complete } = in_time(|| DOCUMENTS.videos())?;
        let videos = rows
            .into_iter()
            .map(|row| DeviceVideo {
                address: row.address,
                name: row.name,
                folder: row.folder,
                volume: row.volume,
                size: row.size,
                mtime: seconds(row.modified),
            })
            .collect();
        Ok(DeviceTree::new(videos, complete, folders, |address| {
            open_in_time(address.to_owned())
        }))
    }

    /// Read a folder that has no path. `folders` are all of them.
    pub(in crate::app) fn read_folder(
        folder: &Folder,
        folders: &[Folder],
        old: &FolderIndex,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(Progress<'_>),
    ) -> Outcome {
        let mut options = Options::android();
        let uri = match &folder.place {
            Place::Tree { uri } => uri,
            Place::DeviceVideos => {
                options.empty_is_real = true;
                return match device_videos(folders) {
                    Ok(tree) => scan::scan(&tree, &folder.id, old, &options, cancel, progress),
                    Err(error) => Outcome::failed(old, &error),
                };
            }
            _ => return Outcome::failed(old, &ListError::NotFound),
        };
        if documents::spot(uri).is_some_and(|spot| spot.path.is_empty()) {
            // The files of other applications, which nobody may read.
            options.skip.push("Android".to_owned());
        }
        let tree = DocumentTree(PickedFolder { tree: uri.clone() });
        scan::scan(&tree, &folder.id, old, &options, cancel, progress)
    }

    /// "Open with Nova" in another application. Called on every tick; the
    /// request waits until a profile is open.
    pub(in crate::app) fn poll_opened(bridge: &Bridge) {
        static BUSY: AtomicBool = AtomicBool::new(false);
        if !DOCUMENTS.has_opened() || profile_policy::entry_blocked() {
            return;
        }
        let Some(app) = bridge.app() else { return };
        if app.get_profiles_require_selection()
            || app.get_onboarding_visible()
            || app.global::<crate::MoreBridge>().get_pin_open()
            || BUSY.swap(true, Ordering::AcqRel)
        {
            return;
        }
        let bridge = bridge.clone();
        profiles::thread::spawn(move || {
            struct Done;
            impl Drop for Done {
                fn drop(&mut self) {
                    BUSY.store(false, Ordering::Release);
                }
            }
            let _done = Done;
            let Some(sent) = DOCUMENTS.take_opened() else {
                return;
            };
            let read = if profile_policy::restricted() {
                Err("This profile cannot open files.")
            } else if documents::may_open(&sent.address, &sent.mime, &sent.name) {
                readable(sent.address, sent.name)
            } else {
                Err(DocumentError::NotVideo.text())
            };
            wait_for_foreground();
            let _ = profiles::invoke_from_event_loop(move || match read {
                Ok((file, print)) => {
                    bridge.play_opened(file, print);
                }
                Err(message) => bridge.file_notice(message),
            });
        });
    }

    /// A video that starts while the picker still covers Nova starts paused.
    fn wait_for_foreground() {
        for _ in 0..60 {
            if crate::player::android_in_foreground() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_file_keeps_two_folders_above_it() {
        let file = OwnFile::from(PathBuf::from("/mnt/TV/Lost/Season 1/03.mkv"));
        assert_eq!(file.rel, "Lost/Season 1/03.mkv");
        assert_eq!(OwnFile::from(PathBuf::from("/03.mkv")).rel, "03.mkv");
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn a_document_is_not_mistaken_for_a_path() {
        let at = FileAt::Document("content://com.example/a.mkv".into());
        assert_eq!(at.for_player(), "content://com.example/a.mkv");
        assert!(at.may_be_there(), "only opening it can tell");
        assert!(at.open().is_err());
    }
}
