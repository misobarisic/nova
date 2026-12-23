//! Files of an Android device. They have addresses instead of paths, and only
//! the system's own storage says in them where a file lies.

use std::{
    collections::{HashMap, HashSet},
    fs, io,
    io::Read,
    ops::ControlFlow,
    time::UNIX_EPOCH,
};

use crate::{
    scan::{AddError, Entry, ListError, Meta, Node, Tree, is_below},
    types::{Folder, LocalFile, Place},
};

/// Where something lies on the device's storage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spot {
    /// `external_primary`, or a card's identifier in lower case: the names
    /// that the system's list of videos uses.
    pub volume: String,
    /// Folders and name with '/' between them, empty for the volume itself.
    pub path: String,
}

const PRIMARY: &str = "external_primary";

impl Spot {
    /// The same place or below it. The storage of Android does not tell upper
    /// from lower case.
    fn covers(&self, other: &Self) -> bool {
        self.volume == other.volume
            && (self.path.is_empty()
                || is_below(&other.path.to_lowercase(), &self.path.to_lowercase()))
    }
}

impl Spot {
    /// Its path in the list of the device's videos, where the folders of a
    /// card stay apart from those of the device.
    fn in_device(&self) -> String {
        match (&self.volume[..], &self.path[..]) {
            (PRIMARY | "", path) => path.to_owned(),
            (volume, "") => volume.to_owned(),
            (volume, path) => format!("{volume}/{path}"),
        }
    }
}

/// The place behind a `content://` address of a file or picked folder. `None`
/// for other applications, whose addresses say nothing.
pub fn spot(address: &str) -> Option<Spot> {
    let rest = address.strip_prefix("content://com.android.externalstorage.documents/")?;
    let parts: Vec<&str> = rest.split('/').collect();
    let id = match parts[..] {
        ["tree", tree] => tree,
        ["document", file] | ["tree", _, "document", file] => file,
        _ => return None,
    };
    spot_of_id(&decoded(id)?)
}

fn spot_of_id(id: &str) -> Option<Spot> {
    let (root, path) = id.split_once(':')?;
    let path = path.trim_matches('/');
    let (volume, path) = match root {
        "primary" => (PRIMARY.to_owned(), path.to_owned()),
        // The shortcut that some pickers show for the Documents folder.
        "home" => (
            PRIMARY.to_owned(),
            format!("Documents/{path}").trim_matches('/').to_owned(),
        ),
        card => (card.to_lowercase(), path.to_owned()),
    };
    Some(Spot { volume, path })
}

/// The relative path of a single file for the parser: up to two folders above
/// it can hold the show's name and the season. `name` is what its provider
/// calls it.
pub fn near(address: &str, name: &str) -> String {
    let name = one_part(name);
    let Some(spot) = spot(address) else {
        return name;
    };
    let parts: Vec<&str> = spot.path.split('/').collect();
    if name.is_empty() || parts.last() == Some(&name.as_str()) {
        return parts[parts.len().saturating_sub(3)..].join("/");
    }
    name
}

/// A name is one part of a path, whatever a provider sends.
fn one_part(name: &str) -> String {
    name.replace(['/', '\\'], "_")
}

/// What a picked folder is called; `name` is what its provider says.
pub fn folder_name(address: &str, name: &str) -> String {
    let spot = spot(address);
    let last = spot
        .iter()
        .filter_map(|spot| spot.path.rsplit('/').next())
        .find(|last| !last.is_empty());
    match (last, spot.as_ref()) {
        (Some(last), _) => last.to_owned(),
        (None, _) if !name.is_empty() => one_part(name),
        // A whole card.
        (None, Some(spot)) if spot.volume != PRIMARY => spot.volume.to_uppercase(),
        _ => String::new(),
    }
}

/// Where a picked folder is, for the user: `Movies/Old`, or with the card's
/// name before it. Empty when its address does not say.
pub fn shown_place(address: &str) -> String {
    match spot(address) {
        Some(spot) if spot.volume == PRIMARY => spot.path,
        Some(spot) => format!("{}/{}", spot.volume.to_uppercase(), spot.path)
            .trim_end_matches('/')
            .to_owned(),
        None => String::new(),
    }
}

/// Undo the `%C5%A0` of an address.
fn decoded(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        if byte == b'%' {
            let (digits, after) = rest.split_at_checked(2)?;
            bytes.extend(crate::types::unhex(std::str::from_utf8(digits).ok()?)?);
            rest = after;
        } else {
            bytes.push(byte);
        }
    }
    String::from_utf8(bytes).ok()
}

/// Checks a picked folder before it is added.
pub fn check_new_tree(uri: &str, folders: &[Folder]) -> Result<(), AddError> {
    let new = spot(uri);
    for folder in folders {
        let Place::Tree { uri: other } = &folder.place else {
            continue;
        };
        if other == uri {
            return Err(AddError::Covered(folder.id.clone()));
        }
        if let (Some(new), Some(other)) = (&new, spot(other)) {
            if other.covers(new) {
                return Err(AddError::Covered(folder.id.clone()));
            }
            if new.covers(&other) {
                return Err(AddError::Covers(folder.id.clone()));
            }
        }
    }
    Ok(())
}

/// Whether the document at `address` is this file of an Android folder. The
/// same file has another address in every application that lists it.
pub fn is_file_at(folder: &Folder, file: &LocalFile, address: &str) -> bool {
    let Some(doc) = &file.doc else { return false };
    let same = |own: &str, other: &str| own.to_lowercase() == other.to_lowercase();
    match (&folder.place, spot(address)) {
        (Place::Tree { .. }, Some(spot)) => spot_of_id(doc)
            .is_some_and(|own| own.volume == spot.volume && same(&own.path, &spot.path)),
        (Place::DeviceVideos, Some(spot)) => same(&file.rel, &spot.in_device()),
        (Place::DeviceVideos, None) => {
            doc == address
                || video_number(doc).is_some_and(|own| video_number(address) == Some(own))
        }
        _ => false,
    }
}

/// The number of a video in the system's list, from either of its addresses.
fn video_number(address: &str) -> Option<&str> {
    let number = match address.strip_prefix("content://media/") {
        Some(rest) => rest.split_once("/video/media/")?.1,
        None => address
            .strip_prefix("content://com.android.providers.media.documents/document/video%3A")?,
    };
    (!number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())).then_some(number)
}

/// Whether to play what another application sent to Nova. It says all of this
/// itself, so only the content decides in the end.
pub fn may_open(address: &str, mime: &str, name: &str) -> bool {
    // Never a `file://`: Nova would read its own private files for it.
    address.starts_with("content://")
        && match mime.split_once('/') {
            Some(("video", _)) => true,
            // Many file managers do not know Matroska.
            Some(("application", "octet-stream" | "x-matroska")) | None => {
                crate::parse::is_video(name)
            }
            _ => false,
        }
}

/// What a provider says about one folder.
#[derive(Debug, Default)]
pub struct Listed {
    /// Each with the provider's id in `doc`.
    pub entries: Vec<Entry>,
    /// False when there is more: a missing row does not mean that the file is
    /// gone.
    pub complete: bool,
}

/// Another application that holds documents.
pub trait Provider {
    /// `None` for the picked folder itself.
    fn children(&self, parent: Option<&str>) -> Result<Listed, ListError>;

    fn open(&self, id: &str) -> io::Result<fs::File>;
}

/// A folder picked by the user.
pub struct DocumentTree<P>(pub P);

impl<P: Provider> DocumentTree<P> {
    fn file(&self, node: &Node) -> io::Result<fs::File> {
        let id = node.doc.as_deref().ok_or(io::ErrorKind::InvalidInput)?;
        self.0.open(id)
    }
}

impl<P: Provider> Tree for DocumentTree<P> {
    fn list(
        &self,
        dir: &Node,
        each: &mut dyn FnMut(Entry) -> ControlFlow<()>,
    ) -> Result<(), ListError> {
        let listed = self.0.children(dir.doc.as_deref())?;
        give(listed.entries, listed.complete, each)
    }

    /// Only for the few providers that do not say the size in the listing.
    fn meta(&self, file: &Node) -> io::Result<Meta> {
        measure(&self.file(file)?)
    }

    fn read_head(&self, file: &Node, max: usize) -> io::Result<Vec<u8>> {
        let mut data = Vec::new();
        self.file(file)?.take(max as u64).read_to_end(&mut data)?;
        Ok(data)
    }
}

/// A video in the system's own list.
#[derive(Clone, Default)]
pub struct DeviceVideo {
    pub address: String,
    pub name: String,
    /// `Movies/Old`; empty for the top of the volume.
    pub folder: String,
    /// As in [`Spot::volume`].
    pub volume: String,
    pub size: Option<u64>,
    /// Seconds since 1970.
    pub mtime: u64,
}

/// All videos of the device as one folder. The system lists no subtitle and
/// `.nfo` files.
pub struct DeviceTree<F> {
    dirs: HashMap<String, Vec<Entry>>,
    complete: bool,
    open: F,
}

impl<F: Fn(&str) -> io::Result<fs::File>> DeviceTree<F> {
    /// Leaves out what one of the picked `folders` shows already, and what the
    /// camera recorded: private, and never a film or an episode.
    pub fn new(videos: Vec<DeviceVideo>, complete: bool, folders: &[Folder], open: F) -> Self {
        let shown: Vec<Spot> = folders
            .iter()
            .filter_map(|folder| match &folder.place {
                Place::Tree { uri } => spot(uri),
                _ => None,
            })
            .collect();
        let mut dirs: HashMap<String, Vec<Entry>> = HashMap::new();
        let mut known = HashSet::new();
        for video in videos {
            let folder: Vec<&str> = video
                .folder
                .split('/')
                .filter(|part| !matches!(*part, "" | "." | ".."))
                .collect();
            let mut spot = Spot {
                volume: video.volume.to_lowercase(),
                path: folder.join("/"),
            };
            if folder
                .first()
                .is_some_and(|top| top.eq_ignore_ascii_case("DCIM"))
                || shown.iter().any(|shown| shown.covers(&spot))
            {
                continue;
            }
            // Cards of old Androids have no name here.
            if spot.volume.is_empty() {
                spot.volume = PRIMARY.to_owned();
            }
            let dir = spot.in_device();
            let mut at = &dir[..];
            while !at.is_empty() && known.insert(at.to_owned()) {
                let (parent, name) = at.rsplit_once('/').unwrap_or(("", at));
                dirs.entry(parent.to_owned()).or_default().push(Entry {
                    name: name.to_owned(),
                    is_dir: true,
                    ..Entry::default()
                });
                at = parent;
            }
            dirs.entry(dir).or_default().push(Entry {
                name: video.name,
                doc: Some(video.address),
                meta: video.size.map(|size| Meta {
                    size,
                    mtime: video.mtime,
                }),
                ..Entry::default()
            });
        }
        Self {
            dirs,
            complete,
            open,
        }
    }

    fn file(&self, node: &Node) -> io::Result<fs::File> {
        (self.open)(node.doc.as_deref().ok_or(io::ErrorKind::InvalidInput)?)
    }
}

impl<F: Fn(&str) -> io::Result<fs::File>> Tree for DeviceTree<F> {
    fn list(
        &self,
        dir: &Node,
        each: &mut dyn FnMut(Entry) -> ControlFlow<()>,
    ) -> Result<(), ListError> {
        let entries = self.dirs.get(&dir.rel).cloned().unwrap_or_default();
        // Below an unfinished top nothing counts as gone.
        give(entries, self.complete || !dir.rel.is_empty(), each)
    }

    fn meta(&self, file: &Node) -> io::Result<Meta> {
        measure(&self.file(file)?)
    }

    fn read_head(&self, file: &Node, max: usize) -> io::Result<Vec<u8>> {
        let mut data = Vec::new();
        self.file(file)?.take(max as u64).read_to_end(&mut data)?;
        Ok(data)
    }
}

fn measure(file: &fs::File) -> io::Result<Meta> {
    let data = file.metadata()?;
    Ok(Meta {
        size: data.len(),
        mtime: data
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |time| time.as_secs()),
    })
}

/// Names come from another application: they may be empty, hold a '/', or
/// appear twice in one folder, and paths are what tells files apart.
fn give(
    entries: Vec<Entry>,
    complete: bool,
    each: &mut dyn FnMut(Entry) -> ControlFlow<()>,
) -> Result<(), ListError> {
    let mut seen = HashSet::new();
    for mut entry in entries {
        entry.name = one_part(&entry.name);
        if matches!(&entry.name[..], "" | "." | "..") || !seen.insert(entry.name.clone()) {
            continue;
        }
        if each(entry).is_break() {
            return Ok(());
        }
    }
    if complete {
        Ok(())
    } else {
        Err(ListError::Other(io::ErrorKind::UnexpectedEof.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        scan::{Options, Outcome, scan},
        types::{FolderIndex, FolderState},
    };
    use std::sync::atomic::AtomicBool;

    const STORAGE: &str = "content://com.android.externalstorage.documents/";

    #[test]
    fn the_place_behind_an_address() {
        let place =
            |rest: &str| spot(&format!("{STORAGE}{rest}")).map(|spot| (spot.volume, spot.path));
        let is = |volume: &str, path: &str| Some((volume.to_owned(), path.to_owned()));
        assert_eq!(
            place("tree/primary%3AMovies%2FOld"),
            is("external_primary", "Movies/Old")
        );
        assert_eq!(
            place("document/12AB-34CD%3ATV%2F%C5%A0.mkv"),
            is("12ab-34cd", "TV/Š.mkv")
        );
        assert_eq!(
            place("tree/primary%3AMovies/document/primary%3AMovies%2Fa.mkv"),
            is("external_primary", "Movies/a.mkv")
        );
        assert_eq!(place("tree/12AB-34CD%3A"), is("12ab-34cd", ""));
        assert_eq!(place("tree/home%3A"), is("external_primary", "Documents"));
        assert_eq!(
            place("tree/home%3ATV"),
            is("external_primary", "Documents/TV")
        );
        for other in [
            "tree/primary",
            "tree/primary%3",
            "tree/%FF%3A",
            "x/primary%3A",
            "",
        ] {
            assert_eq!(place(other), None, "{other}");
        }
        assert_eq!(spot("content://com.example/tree/primary%3AMovies"), None);
    }

    #[test]
    fn a_single_file_keeps_the_folders_that_name_its_show() {
        let near_one = |id: &str, name: &str| near(&format!("{STORAGE}document/{id}"), name);
        assert_eq!(
            near_one("primary%3ATV%2FLost%2FSeason%201%2F03.mkv", "03.mkv"),
            "Lost/Season 1/03.mkv"
        );
        assert_eq!(near_one("primary%3A03.mkv", "03.mkv"), "03.mkv");
        assert_eq!(near_one("primary%3AMovies%2F03.mkv", ""), "Movies/03.mkv");
        assert_eq!(
            near("content://media/external/video/media/7", "a/../b.mkv"),
            "a_.._b.mkv"
        );
    }

    const TREE: &str = "content://com.android.externalstorage.documents/tree/primary%3AVideos";

    #[derive(Clone)]
    enum Item {
        Dir(&'static str, &'static str),
        /// Id, name, size when the listing says it.
        File(&'static str, &'static str, Option<u64>),
    }

    #[derive(Default)]
    struct Fake {
        dirs: HashMap<&'static str, Vec<Item>>,
        /// Gives only a part of these.
        partial: Vec<&'static str>,
        failure: Option<fn() -> ListError>,
        asked: std::cell::RefCell<Vec<String>>,
        content: Option<crate::test_dir::TestDir>,
    }

    impl Provider for Fake {
        fn children(&self, parent: Option<&str>) -> Result<Listed, ListError> {
            if let Some(failure) = self.failure {
                return Err(failure());
            }
            let parent = parent.unwrap_or("root");
            self.asked.borrow_mut().push(parent.to_owned());
            let rows = self.dirs.get(parent).ok_or(ListError::NotFound)?;
            Ok(Listed {
                entries: rows
                    .iter()
                    .map(|row| match *row {
                        Item::Dir(id, name) => Entry {
                            name: name.into(),
                            doc: Some(id.into()),
                            is_dir: true,
                            ..Entry::default()
                        },
                        Item::File(id, name, size) => Entry {
                            name: name.into(),
                            doc: Some(id.into()),
                            meta: size.map(|size| Meta { size, mtime: 7 }),
                            ..Entry::default()
                        },
                    })
                    .collect(),
                complete: !self.partial.contains(&parent),
            })
        }

        fn open(&self, id: &str) -> io::Result<fs::File> {
            self.asked.borrow_mut().push(format!("open {id}"));
            let content = self.content.as_ref().ok_or(io::ErrorKind::NotFound)?;
            fs::File::open(content.path().join(id))
        }
    }

    fn read(fake: Fake, old: &FolderIndex) -> (Outcome, Vec<String>) {
        let tree = DocumentTree(fake);
        let outcome = scan(
            &tree,
            "f",
            old,
            &Options::android(),
            &AtomicBool::new(false),
            &mut |_| {},
        );
        (outcome, tree.0.asked.into_inner())
    }

    fn names(index: &FolderIndex) -> Vec<(&str, Option<&str>)> {
        index
            .files
            .iter()
            .map(|file| (&file.rel[..], file.doc.as_deref()))
            .collect()
    }

    const BIG: Option<u64> = Some(2 << 20);

    fn show() -> HashMap<&'static str, Vec<Item>> {
        HashMap::from([
            (
                "root",
                vec![
                    Item::Dir("d1", "Lost"),
                    Item::File("a", "Dune (2021).mkv", BIG),
                ],
            ),
            ("d1", vec![Item::Dir("d2", "Season 1")]),
            (
                "d2",
                vec![
                    Item::File("v1", "Lost S01E01.mkv", BIG),
                    Item::File("s1", "Lost S01E01.hr.srt", Some(900)),
                ],
            ),
        ])
    }

    #[test]
    fn a_tree_is_read_with_one_question_per_folder() {
        let fake = Fake {
            dirs: show(),
            ..Fake::default()
        };
        let (outcome, asked) = read(fake, &FolderIndex::default());
        assert_eq!(asked, ["root", "d1", "d2"]);
        assert!(outcome.complete());
        assert_eq!(
            names(&outcome.index),
            [
                ("Dune (2021).mkv", Some("a")),
                ("Lost/Season 1/Lost S01E01.mkv", Some("v1"))
            ]
        );
        let subs = &outcome.index.files[1].subs;
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].doc.as_deref(), Some("s1"));
        assert_eq!(subs[0].language.as_deref(), Some("hr"));
    }

    #[test]
    fn names_of_a_provider_cannot_leave_their_folder() {
        let fake = Fake {
            dirs: HashMap::from([(
                "root",
                vec![
                    Item::Dir("up", ".."),
                    Item::File("none", "", BIG),
                    Item::File("slash", "x/../../A S01E01.mkv", BIG),
                    Item::File("one", "Dune.mkv", BIG),
                    Item::File("two", "Dune.mkv", BIG),
                ],
            )]),
            ..Fake::default()
        };
        let (outcome, asked) = read(fake, &FolderIndex::default());
        assert_eq!(asked, ["root"]);
        assert_eq!(
            names(&outcome.index),
            [
                ("Dune.mkv", Some("one")),
                ("x_.._.._A S01E01.mkv", Some("slash"))
            ]
        );
    }

    #[test]
    fn a_missing_answer_keeps_what_was_known() {
        let (first, _) = read(
            Fake {
                dirs: show(),
                ..Fake::default()
            },
            &FolderIndex::default(),
        );
        // The provider stopped in the middle of the season folder.
        let mut dirs = show();
        dirs.insert("d2", Vec::new());
        let partial = Fake {
            dirs,
            partial: vec!["d2"],
            ..Fake::default()
        };
        let (outcome, _) = read(partial, &first.index);
        assert_eq!(names(&outcome.index), names(&first.index));
        assert!(!outcome.complete());

        for (failure, state) in [
            (
                (|| ListError::NoPermission) as fn() -> ListError,
                FolderState::NoPermission,
            ),
            (|| ListError::NotFound, FolderState::NotConnected),
        ] {
            let gone = Fake {
                failure: Some(failure),
                ..Fake::default()
            };
            let (outcome, _) = read(gone, &first.index);
            assert_eq!(outcome.state, state);
            assert_eq!(outcome.index, first.index);
        }
        // Really gone when the whole answer says so.
        let mut dirs = show();
        dirs.insert("d2", Vec::new());
        let (outcome, _) = read(
            Fake {
                dirs,
                ..Fake::default()
            },
            &first.index,
        );
        assert_eq!(outcome.removed.len(), 1);
    }

    #[test]
    fn a_file_without_a_size_is_opened_to_measure_it() {
        let content = crate::test_dir::TestDir::new();
        content.video("big");
        content.write("small", b"x");
        let fake = Fake {
            dirs: HashMap::from([(
                "root",
                vec![
                    Item::File("big", "Dune.mkv", None),
                    Item::File("small", "Tiny.mkv", None),
                    Item::File("other", "notes.txt", None),
                ],
            )]),
            content: Some(content),
            ..Fake::default()
        };
        let (outcome, asked) = read(fake, &FolderIndex::default());
        assert_eq!(names(&outcome.index), [("Dune.mkv", Some("big"))]);
        assert_eq!(asked, ["root", "open big", "open small"]);
    }

    fn device(rows: &[(&str, &str, &str)]) -> Vec<DeviceVideo> {
        rows.iter()
            .enumerate()
            .map(|(at, (volume, folder, name))| DeviceVideo {
                address: format!("content://media/external/video/media/{at}"),
                name: (*name).into(),
                folder: (*folder).into(),
                volume: (*volume).into(),
                size: BIG,
                mtime: 7,
            })
            .collect()
    }

    fn read_device(tree: &dyn Tree, old: &FolderIndex) -> Outcome {
        let options = Options {
            empty_is_real: true,
            ..Options::android()
        };
        scan(
            tree,
            "f",
            old,
            &options,
            &AtomicBool::new(false),
            &mut |_| {},
        )
    }

    fn no_file(_: &str) -> io::Result<fs::File> {
        Err(io::ErrorKind::NotFound.into())
    }

    #[test]
    fn device_videos_without_recordings_and_added_folders() {
        let rows = device(&[
            ("external_primary", "Download", "Dune (2021).mkv"),
            ("external_primary", "DCIM/Camera", "holiday.mp4"),
            ("external_primary", "Videos/Old", "Shown S01E01.mkv"),
            ("12ab-34cd", "Videos/Lost/Season 1", "Lost S01E01.mkv"),
            ("external_primary", "", "Top S01E01.mkv"),
        ]);
        let tree = DeviceTree::new(rows.clone(), true, &[picked(TREE)], no_file);
        let first = read_device(&tree, &FolderIndex::default());
        assert!(first.complete());
        let id = |at: usize| rows[at].address.as_str();
        assert_eq!(
            names(&first.index),
            [
                (
                    "12ab-34cd/Videos/Lost/Season 1/Lost S01E01.mkv",
                    Some(id(3))
                ),
                ("Download/Dune (2021).mkv", Some(id(0))),
                ("Top S01E01.mkv", Some(id(4))),
            ]
        );
        assert_eq!(first.index.files[0].parsed.title, "Lost");

        // A cut list says nothing about the rest, an empty one does.
        let cut = DeviceTree::new(device(&[]), false, &[], no_file);
        assert_eq!(read_device(&cut, &first.index).index, first.index);
        let empty = DeviceTree::new(Vec::new(), true, &[], no_file);
        let empty = read_device(&empty, &first.index);
        assert_eq!(empty.state, FolderState::Ready);
        assert_eq!(empty.removed.len(), 3);
    }

    #[test]
    fn a_device_video_is_known_by_its_other_addresses() {
        let folder = Folder::new("", Place::DeviceVideos);
        let file = LocalFile {
            rel: "12ab-34cd/Videos/a.mkv".into(),
            doc: Some("content://media/external/video/media/42".into()),
            ..LocalFile::default()
        };
        for address in [
            "content://media/external/video/media/42",
            "content://media/external_primary/video/media/42",
            "content://com.android.providers.media.documents/document/video%3A42",
            &format!("{STORAGE}document/12AB-34CD%3AVideos%2Fa.mkv"),
        ] {
            assert!(is_file_at(&folder, &file, address), "{address}");
        }
        for address in [
            "content://media/external/video/media/4",
            "content://media/external/images/media/42",
            &format!("{STORAGE}document/primary%3AVideos%2Fa.mkv"),
        ] {
            assert!(!is_file_at(&folder, &file, address), "{address}");
        }
    }

    fn picked(uri: &str) -> Folder {
        Folder::new("x", Place::Tree { uri: uri.into() })
    }

    #[test]
    fn folders_inside_each_other_are_refused() {
        let folders = [picked(TREE)];
        let id = folders[0].id.clone();
        let check = |rest: &str| check_new_tree(&format!("{STORAGE}tree/{rest}"), &folders);
        assert_eq!(
            check("primary%3AVideos"),
            Err(AddError::Covered(id.clone()))
        );
        assert_eq!(
            check("primary%3Avideos%2FOld"),
            Err(AddError::Covered(id.clone()))
        );
        assert_eq!(check("primary%3A"), Err(AddError::Covers(id)));
        assert_eq!(check("primary%3AVideos2"), Ok(()));
        assert_eq!(check("12AB-34CD%3AVideos"), Ok(()));
        assert_eq!(
            check_new_tree("content://com.example/tree/1", &folders),
            Ok(())
        );
    }

    #[test]
    fn the_same_file_is_known_by_another_address() {
        let folder = picked(TREE);
        let file = LocalFile {
            rel: "Old/a.mkv".into(),
            doc: Some("primary:Videos/Old/a.mkv".into()),
            ..LocalFile::default()
        };
        let known = |rest: &str| is_file_at(&folder, &file, &format!("{STORAGE}{rest}"));
        assert!(known("document/primary%3AVideos%2FOld%2Fa.mkv"));
        assert!(known(
            "tree/primary%3AVideos/document/primary%3Avideos%2FOld%2Fa.mkv"
        ));
        assert!(!known("document/primary%3AVideos%2Fa.mkv"));
        assert!(!known("document/12AB-34CD%3AVideos%2FOld%2Fa.mkv"));
        assert!(!is_file_at(&folder, &file, "content://com.example/a.mkv"));
    }

    #[test]
    fn a_folder_is_called_like_its_place() {
        let name = |rest: &str, name| folder_name(&format!("{STORAGE}tree/{rest}"), name);
        assert_eq!(name("primary%3AVideos%2FOld", "Old"), "Old");
        assert_eq!(name("12AB-34CD%3A", "SD card"), "SD card");
        assert_eq!(name("12AB-34CD%3A", ""), "12AB-34CD");
        assert_eq!(name("primary%3A", ""), "");
        assert_eq!(folder_name("content://com.example/tree/1", "a/b"), "a_b");
        let place = |rest: &str| shown_place(&format!("{STORAGE}tree/{rest}"));
        assert_eq!(place("primary%3AVideos%2FOld"), "Videos/Old");
        assert_eq!(place("12ab-34cd%3AVideos"), "12AB-34CD/Videos");
        assert_eq!(place("12AB-34CD%3A"), "12AB-34CD");
        assert_eq!(shown_place("content://com.example/tree/1"), "");
    }

    #[test]
    fn only_videos_from_other_applications_are_opened() {
        let from = "content://com.example/1";
        assert!(may_open(from, "video/mp4", ""));
        assert!(may_open(from, "", "Dune.mkv"));
        assert!(may_open(from, "application/octet-stream", "Dune.mkv"));
        assert!(!may_open(from, "application/octet-stream", "Dune"));
        assert!(!may_open(from, "", "notes.txt"));
        assert!(!may_open(from, "text/plain", "Dune.mkv"));
        for address in [
            "file:///data/data/dev.misob.nova/files/nova.db",
            "/sdcard/Dune.mkv",
            "https://example.com/Dune.mkv",
            "",
        ] {
            assert!(!may_open(address, "video/mp4", "Dune.mkv"), "{address}");
        }
    }
}
