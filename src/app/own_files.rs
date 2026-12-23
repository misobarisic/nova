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
pub(super) use android::{pick_video, setup};

#[cfg(target_os = "android")]
mod android {
    use super::*;
    use crate::player::{DocumentError, checked_document};
    use nova_android::documents::{Documents, Failure, Picked};
    use std::os::fd::OwnedFd;
    use std::sync::Mutex;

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

    pub(super) fn open(address: &str) -> Result<std::fs::File, DocumentError> {
        descriptor(address).and_then(checked_document)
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
        let mut file = open(&address).map_err(DocumentError::text)?;
        let print = Print::read(&mut file).map_err(|_| DocumentError::Other.text())?;
        let rel = nova_local_media::documents::near(&address, &name);
        let at = FileAt::Document(address);
        Ok((OwnFile { at, rel }, print))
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
