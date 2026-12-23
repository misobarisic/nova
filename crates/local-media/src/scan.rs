//! Reading a folder into its [`FolderIndex`].
//!
//! Call from one worker thread. Folders are read through [`Tree`], so Android
//! document trees can use the same rules as paths. Nothing here writes.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    io::{self, Read},
    ops::ControlFlow,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, UNIX_EPOCH},
};

use crate::{
    nfo,
    parse::{self, Kind},
    sidecar,
    types::{Folder, FolderIndex, FolderState, Ids, Link, LocalFile, NfoFile, Place, Sidecar},
};

/// One file or folder, relative to the added folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Node {
    /// With '/' between folders, empty for the added folder itself.
    pub rel: String,
    /// What the tree needs to find it again when `rel` is not enough.
    pub doc: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Meta {
    pub size: u64,
    /// Seconds since 1970.
    pub mtime: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub doc: Option<String>,
    pub is_dir: bool,
    /// Symbolic link or junction; [`Tree::resolve`] says where it leads.
    pub is_link: bool,
    /// Filled when the listing already knows it (Android); else [`Tree::meta`]
    /// is asked, and only for files that matter.
    pub meta: Option<Meta>,
}

#[derive(Debug)]
pub enum ListError {
    /// The place is gone: drive removed, share off.
    NotFound,
    NoPermission,
    Other(io::Error),
}

impl From<io::Error> for ListError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => Self::NotFound,
            io::ErrorKind::PermissionDenied => Self::NoPermission,
            _ => Self::Other(error),
        }
    }
}

/// Where a link leads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// Relative to the added folder.
    pub rel: String,
    pub is_dir: bool,
    pub meta: Meta,
}

/// A folder that can be listed. Read only by design.
pub trait Tree {
    /// Calls `each` for every entry until it breaks. An error means that the
    /// listing is not complete.
    fn list(
        &self,
        dir: &Node,
        each: &mut dyn FnMut(Entry) -> ControlFlow<()>,
    ) -> Result<(), ListError>;

    fn meta(&self, file: &Node) -> io::Result<Meta>;

    /// The first `max` bytes of a small file.
    fn read_head(&self, file: &Node, max: usize) -> io::Result<Vec<u8>>;

    /// `None` when the link is broken or leaves the added folder. Trees
    /// without links keep this.
    fn resolve(&self, _link: &Node) -> Option<Target> {
        None
    }
}

/// A folder of the file system.
#[derive(Clone, Debug)]
pub struct StdTree {
    root: PathBuf,
}

impl StdTree {
    /// Fails like a listing when the folder is not there.
    pub fn open(path: &Path) -> Result<Self, ListError> {
        Ok(Self {
            root: real_path(path)?,
        })
    }

    fn path(&self, node: &Node) -> Option<PathBuf> {
        inside(&self.root, &node.rel, node.doc.as_deref())
    }

    fn path_or_error(&self, node: &Node) -> io::Result<PathBuf> {
        self.path(node)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))
    }

    /// A folder below this one as `rel`, for [`Options::skip`]. `None` when it
    /// is somewhere else or does not exist.
    pub fn rel_of(&self, path: &Path) -> Option<String> {
        rel_text(path.canonicalize().ok()?.strip_prefix(&self.root).ok()?)
    }

    /// Path for opening a file of the index. Works without touching the disk,
    /// and never leaves the folder, whatever the index says.
    pub fn open_path(root: &Path, file: &LocalFile) -> Option<PathBuf> {
        inside(root, &file.rel, file.doc.as_deref())
    }
}

fn inside(root: &Path, rel: &str, doc: Option<&str>) -> Option<PathBuf> {
    let part = match doc {
        Some(doc) => crate::types::from_raw_path(doc)?,
        None => PathBuf::from(rel),
    };
    part.components()
        .all(|part| matches!(part, Component::Normal(_)))
        .then(|| {
            // One by one: Windows refuses '/' in the long paths that
            // `canonicalize` returns.
            let mut path = root.to_owned();
            path.extend(part.components());
            path
        })
}

/// Some virtual Windows drives work but cannot be canonicalized.
fn real_path(path: &Path) -> io::Result<PathBuf> {
    path.canonicalize()
        .or_else(|_| fs::metadata(path).map(|_| path.to_owned()))
}

fn rel_text(path: &Path) -> Option<String> {
    let parts: Option<Vec<&str>> = path
        .components()
        .map(|part| part.as_os_str().to_str())
        .collect();
    Some(parts?.join("/"))
}

fn meta_of(data: &fs::Metadata) -> Meta {
    Meta {
        size: data.len(),
        mtime: data
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |time| time.as_secs()),
    }
}

impl Tree for StdTree {
    fn list(
        &self,
        dir: &Node,
        each: &mut dyn FnMut(Entry) -> ControlFlow<()>,
    ) -> Result<(), ListError> {
        let path = self.path_or_error(dir)?;
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            // The type comes with the listing on all systems Nova runs on, so
            // this is not one more request per file.
            let kind = entry.file_type()?;
            let name = entry.file_name();
            // A name that is not Unicode keeps its exact path in `doc`.
            let doc = (dir.doc.is_some() || name.to_str().is_none())
                .then(|| {
                    let parent = match &dir.doc {
                        Some(doc) => crate::types::from_raw_path(doc),
                        None => Some(PathBuf::from(&dir.rel)),
                    };
                    parent.map(|parent| crate::types::raw_path(&parent.join(&name)))
                })
                .flatten();
            let entry = Entry {
                name: name.to_string_lossy().into_owned(),
                doc,
                is_dir: kind.is_dir(),
                is_link: kind.is_symlink(),
                meta: None,
            };
            if each(entry).is_break() {
                break;
            }
        }
        Ok(())
    }

    fn meta(&self, file: &Node) -> io::Result<Meta> {
        Ok(meta_of(&fs::metadata(self.path_or_error(file)?)?))
    }

    fn read_head(&self, file: &Node, max: usize) -> io::Result<Vec<u8>> {
        let mut data = Vec::new();
        fs::File::open(self.path_or_error(file)?)?
            .take(max as u64)
            .read_to_end(&mut data)?;
        Ok(data)
    }

    fn resolve(&self, link: &Node) -> Option<Target> {
        let path = self.path(link)?.canonicalize().ok()?;
        let data = fs::metadata(&path).ok()?;
        Some(Target {
            rel: rel_text(path.strip_prefix(&self.root).ok()?)?,
            is_dir: data.is_dir(),
            meta: meta_of(&data),
        })
    }
}

/// Why a folder cannot be added.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddError {
    NotFound,
    /// It is or lies in a folder of Nova itself.
    OwnFolder,
    /// Already covered by the folder with this id; files would show twice.
    Covered(String),
    /// Covers the folder with this id; remove that one first.
    Covers(String),
}

/// Checks a folder before it is added. `own` are Nova's download and cache
/// folders.
pub fn check_new_folder(path: &Path, own: &[PathBuf], folders: &[Folder]) -> Result<(), AddError> {
    let path = real_path(path).map_err(|_| AddError::NotFound)?;
    if !path.is_dir() {
        return Err(AddError::NotFound);
    }
    let real = |other: &Path| real_path(other).unwrap_or_else(|_| other.to_owned());
    if own.iter().any(|own| path.starts_with(real(own))) {
        return Err(AddError::OwnFolder);
    }
    for folder in folders {
        if let Place::Path { path: other } = &folder.place {
            let other = real(other);
            if path.starts_with(&other) {
                return Err(AddError::Covered(folder.id.clone()));
            }
            if other.starts_with(&path) {
                return Err(AddError::Covers(folder.id.clone()));
            }
        }
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Options {
    pub max_depth: usize,
    pub max_entries: usize,
    pub max_videos: usize,
    pub max_time: Duration,
    /// Smaller files are samples and leftovers.
    pub min_size: u64,
    /// Time between two progress calls.
    pub progress_every: Duration,
    /// Folders to leave out, as from [`StdTree::rel_of`]: Nova's own downloads
    /// would appear twice.
    pub skip: Vec<String>,
    /// An empty top means no videos, not a drive that is not mounted.
    pub empty_is_real: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            max_depth: 8,
            max_entries: 100_000,
            max_videos: 20_000,
            max_time: Duration::from_secs(10 * 60),
            min_size: 1 << 20,
            progress_every: Duration::from_millis(250),
            skip: Vec::new(),
            empty_is_real: false,
        }
    }
}

impl Options {
    /// Android trees answer slowly, one query per folder.
    pub fn android() -> Self {
        Self {
            max_time: Duration::from_secs(2 * 60),
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    Entries,
    Videos,
    Time,
}

/// Only numbers, so this is safe to log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub dirs: usize,
    pub entries: usize,
    pub videos: usize,
    /// Folders that could not be read completely. Their old files are kept.
    pub failed_dirs: usize,
    /// Folders below the depth limit.
    pub too_deep: usize,
}

pub struct Progress<'a> {
    pub stats: Stats,
    /// Files found since the last call.
    pub batch: &'a [LocalFile],
}

#[derive(Clone, Debug, Default)]
pub struct Outcome {
    pub state: FolderState,
    /// Complete even after an error or a stop: whatever could not be checked
    /// is taken over from the old index.
    pub index: FolderIndex,
    pub stats: Stats,
    pub limit: Option<Limit>,
    pub cancelled: bool,
    /// Ids of files that were not in the old index.
    pub added: Vec<String>,
    /// Same path, but new size, time or ids.
    pub changed: Vec<String>,
    pub removed: Vec<String>,
}

impl Outcome {
    /// Every folder was read. Only then `Folder::scanned_at` moves on.
    pub fn complete(&self) -> bool {
        !self.cancelled
            && self.limit.is_none()
            && self.stats.failed_dirs == 0
            && self.state == FolderState::Ready
    }

    /// The folder could not be opened at all.
    pub fn failed(old: &FolderIndex, error: &ListError) -> Self {
        Self::unchanged(old, state_of(error))
    }

    fn unchanged(old: &FolderIndex, state: FolderState) -> Self {
        Self {
            state,
            index: old.clone(),
            ..Self::default()
        }
    }
}

/// Opens the folder's path and scans it. `own` are Nova's own folders.
pub fn scan_path(
    folder: &Folder,
    old: &FolderIndex,
    own: &[PathBuf],
    mut options: Options,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress<'_>),
) -> Outcome {
    let Place::Path { path } = &folder.place else {
        return Outcome::failed(old, &ListError::NotFound);
    };
    match StdTree::open(path) {
        Ok(tree) => {
            options
                .skip
                .extend(own.iter().filter_map(|path| tree.rel_of(path)));
            scan(&tree, &folder.id, old, &options, cancel, progress)
        }
        Err(error) => Outcome::failed(old, &error),
    }
}

fn state_of(error: &ListError) -> FolderState {
    match error {
        ListError::NoPermission => FolderState::NoPermission,
        ListError::NotFound | ListError::Other(_) => FolderState::NotConnected,
    }
}

pub fn scan(
    tree: &dyn Tree,
    folder_id: &str,
    old: &FolderIndex,
    options: &Options,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress<'_>),
) -> Outcome {
    let mut scan = Scan {
        tree,
        folder_id,
        options,
        cancel,
        progress,
        started: Instant::now(),
        reported: Instant::now(),
        batch_start: 0,
        old: old.files.iter().map(|file| (&file.rel[..], file)).collect(),
        old_nfo: old.nfo.iter().map(|file| (&file.rel[..], file)).collect(),
        same_parser: old.parser == parse::VERSION,
        show_nfo: HashMap::new(),
        stats: Stats::default(),
        stop: None,
        seen: HashSet::new(),
        unread: HashSet::new(),
        files: Vec::new(),
        nfo: Vec::new(),
    };
    scan.run(old)
}

struct Dir {
    node: Node,
    /// Path without links, for loop protection.
    real: String,
    depth: usize,
}

struct Video {
    name: String,
    node: Node,
    meta: Meta,
}

/// What matters in one listing.
#[derive(Default)]
struct Listing {
    dirs: Vec<Entry>,
    links: Vec<Entry>,
    videos: Vec<Entry>,
    subtitles: Vec<Entry>,
    nfo: Vec<Entry>,
    any: bool,
    result: Option<ListError>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Cancelled,
    Limit(Limit),
}

struct Scan<'a> {
    tree: &'a dyn Tree,
    folder_id: &'a str,
    options: &'a Options,
    cancel: &'a AtomicBool,
    progress: &'a mut dyn FnMut(Progress<'_>),
    started: Instant,
    reported: Instant,
    batch_start: usize,
    old: HashMap<&'a str, &'a LocalFile>,
    old_nfo: HashMap<&'a str, &'a NfoFile>,
    same_parser: bool,
    /// Ids of `tvshow.nfo` by folder.
    show_nfo: HashMap<String, Ids>,
    stats: Stats,
    stop: Option<Stop>,
    /// Paths of `files`.
    seen: HashSet<String>,
    /// Files that are there but refused an answer.
    unread: HashSet<String>,
    files: Vec<LocalFile>,
    nfo: Vec<NfoFile>,
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

fn child(dir: &Node, entry: &Entry) -> Node {
    Node {
        rel: join(&dir.rel, &entry.name),
        doc: entry.doc.clone(),
    }
}

impl Scan<'_> {
    fn run(&mut self, old: &FolderIndex) -> Outcome {
        // Links wait until all real folders are done, so that a file is always
        // listed under its real path.
        let mut queue = VecDeque::from([Dir {
            node: Node::default(),
            real: String::new(),
            depth: 0,
        }]);
        let mut links: Vec<(Node, usize)> = Vec::new();
        let mut visited = HashSet::new();
        // Folders that exist but were not read to the end.
        let mut unfinished: HashSet<String> = HashSet::new();
        loop {
            let dir = match queue.pop_front() {
                Some(dir) => dir,
                None => {
                    let Some((link, depth)) = links.pop() else {
                        break;
                    };
                    if self.should_stop() {
                        unfinished.insert(link.rel);
                        continue;
                    }
                    match self.tree.resolve(&link) {
                        Some(target) if target.is_dir => Dir {
                            real: target.rel,
                            node: link,
                            depth,
                        },
                        Some(target) => {
                            self.add_linked_file(link, &target);
                            continue;
                        }
                        None => continue,
                    }
                }
            };
            if self.should_stop() {
                unfinished.insert(dir.node.rel);
                continue;
            }
            if self.is_skipped(&dir.real) || !visited.insert(dir.real.clone()) {
                continue;
            }
            let mut listing = self.list(&dir.node);
            let is_root = dir.node.rel.is_empty();
            if is_root {
                if let Some(error) = &listing.result
                    && !listing.any
                {
                    return Outcome::unchanged(old, state_of(error));
                }
                // An unmounted drive leaves an empty folder behind.
                if !listing.any
                    && self.stop.is_none()
                    && !old.files.is_empty()
                    && !self.options.empty_is_real
                {
                    return Outcome::unchanged(old, FolderState::NotConnected);
                }
            }
            if listing.result.is_some() {
                self.stats.failed_dirs += 1;
            }
            self.read_dir(&dir, &listing);
            if listing.result.is_some() || self.stop.is_some() {
                unfinished.insert(dir.node.rel.clone());
            }
            let parents: Vec<&str> = dir.node.rel.split('/').filter(|p| !p.is_empty()).collect();
            let mut dirs = listing.dirs;
            dirs.sort_by(|a, b| a.name.cmp(&b.name));
            for entry in dirs {
                if parse::skip_dir(&parents, &entry.name) {
                    continue;
                }
                if dir.depth >= self.options.max_depth {
                    self.stats.too_deep += 1;
                    continue;
                }
                queue.push_back(Dir {
                    node: child(&dir.node, &entry),
                    real: join(&dir.real, &entry.name),
                    depth: dir.depth + 1,
                });
            }
            listing.links.sort_by(|a, b| b.name.cmp(&a.name));
            for entry in listing.links {
                if !parse::skip_dir(&parents, &entry.name) && dir.depth < self.options.max_depth {
                    links.push((child(&dir.node, &entry), dir.depth + 1));
                }
            }
            self.report(false);
        }
        self.report(true);
        self.finish(old, &unfinished)
    }

    fn is_skipped(&self, real: &str) -> bool {
        self.options.skip.iter().any(|skip| is_below(real, skip))
    }

    fn should_stop(&mut self) -> bool {
        if self.stop.is_none() {
            if self.cancel.load(Ordering::Relaxed) {
                self.stop = Some(Stop::Cancelled);
            } else if self.started.elapsed() >= self.options.max_time {
                self.stop = Some(Stop::Limit(Limit::Time));
            }
        }
        self.stop.is_some()
    }

    fn list(&mut self, dir: &Node) -> Listing {
        let mut listing = Listing::default();
        let tree = self.tree;
        self.stats.dirs += 1;
        let result = tree.list(dir, &mut |entry| {
            listing.any = true;
            self.stats.entries += 1;
            if self.stats.entries > self.options.max_entries {
                self.stop.get_or_insert(Stop::Limit(Limit::Entries));
                return ControlFlow::Break(());
            }
            if self.stats.entries.is_multiple_of(256) && self.should_stop() {
                return ControlFlow::Break(());
            }
            if entry.is_link {
                listing.links.push(entry);
            } else if entry.is_dir {
                listing.dirs.push(entry);
            } else if parse::is_video(&entry.name) {
                listing.videos.push(entry);
            } else if sidecar::format(&entry.name).is_some() {
                listing.subtitles.push(entry);
            } else if entry
                .name
                .rsplit_once('.')
                .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("nfo"))
            {
                listing.nfo.push(entry);
            }
            ControlFlow::Continue(())
        });
        listing.result = result.err();
        listing
    }

    fn meta(&mut self, node: &Node, entry: &Entry) -> Option<Meta> {
        if entry.meta.is_some() {
            return entry.meta;
        }
        match self.tree.meta(node) {
            Ok(meta) => Some(meta),
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound {
                    self.unread.insert(node.rel.clone());
                }
                None
            }
        }
    }

    fn add(&mut self, file: LocalFile) {
        self.seen.insert(file.rel.clone());
        self.files.push(file);
        self.stats.videos = self.files.len();
    }

    fn read_dir(&mut self, dir: &Dir, listing: &Listing) {
        if let Some(entry) = listing
            .nfo
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case("tvshow.nfo"))
        {
            let ids = self.nfo_ids(&dir.node, entry);
            self.show_nfo.insert(dir.node.rel.clone(), ids);
        }
        let mut videos: Vec<Video> = listing
            .videos
            .iter()
            .filter_map(|entry| {
                let node = child(&dir.node, entry);
                let meta = self.meta(&node, entry)?;
                (meta.size >= self.options.min_size).then(|| Video {
                    name: entry.name.clone(),
                    node,
                    meta,
                })
            })
            .collect();
        // A Blu-ray folder has dozens of clips; the longest is the movie.
        if dir.node.rel.to_ascii_lowercase().ends_with("bdmv/stream") {
            let largest = videos.iter().map(|video| video.meta.size).max();
            videos.retain(|video| Some(video.meta.size) == largest);
            videos.truncate(1);
        }
        videos.sort_by(|a, b| a.name.cmp(&b.name));
        let mut files: Vec<LocalFile> = videos
            .into_iter()
            .filter_map(|video| self.file(video))
            .collect();
        if files.is_empty() {
            return;
        }
        self.add_nfo(dir, listing, &mut files);
        self.add_subtitles(dir, listing, &mut files);
        for file in files {
            if self.files.len() >= self.options.max_videos {
                self.stop.get_or_insert(Stop::Limit(Limit::Videos));
                break;
            }
            self.add(file);
        }
    }

    /// The row of the old index when nothing changed, else a new one.
    fn file(&self, video: Video) -> Option<LocalFile> {
        let Video { node, meta, .. } = video;
        let old = self.old.get(&node.rel[..]);
        let parsed = match old {
            Some(old) if self.same_parser => old.parsed.clone(),
            _ => parse::parse(&node.rel)?,
        };
        Some(LocalFile {
            id: LocalFile::file_id(self.folder_id, &node.rel, node.doc.as_deref()),
            size: meta.size,
            mtime: meta.mtime,
            parsed,
            nfo: Ids::default(),
            link: old.map(|old| old.link.clone()).unwrap_or_default(),
            subs: Vec::new(),
            doc: node.doc,
            rel: node.rel,
        })
    }

    fn add_linked_file(&mut self, link: Node, target: &Target) {
        // The real file is in the list already, unless it lies in a folder
        // that was skipped on purpose.
        if !parse::is_video(&link.rel)
            || target.meta.size < self.options.min_size
            || self.seen.contains(&target.rel)
            || self.files.len() >= self.options.max_videos
            || self.is_skipped(&target.rel)
        {
            return;
        }
        let video = Video {
            name: String::new(),
            node: link,
            meta: target.meta,
        };
        if let Some(file) = self.file(video) {
            self.add(file);
        }
    }

    fn add_nfo(&mut self, dir: &Dir, listing: &Listing, files: &mut [LocalFile]) {
        // "movie.nfo" says nothing in a folder with several movies.
        let single = files.len() == 1;
        for file in files {
            if file.parsed.kind != Kind::Movie {
                // The nearest `tvshow.nfo` above; folders are read from the
                // top, so it is known by now. An episode's own file holds the
                // id of the episode, not of the show.
                let mut at = &dir.node.rel[..];
                loop {
                    if let Some(ids) = self.show_nfo.get(at) {
                        file.nfo = ids.clone();
                        break;
                    }
                    if at.is_empty() {
                        break;
                    }
                    at = at.rsplit_once('/').map_or("", |(parent, _)| parent);
                }
                continue;
            }
            let name = file.rel.rsplit('/').next().unwrap_or_default();
            let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
            let own = listing
                .nfo
                .iter()
                .find(|entry| entry.name.len() == stem.len() + 4 && entry.name.starts_with(stem));
            let entry = own.or_else(|| {
                listing
                    .nfo
                    .iter()
                    .find(|entry| single && entry.name.eq_ignore_ascii_case("movie.nfo"))
            });
            if let Some(entry) = entry {
                file.nfo = self.nfo_ids(&dir.node, entry);
            }
        }
    }

    fn nfo_ids(&mut self, dir: &Node, entry: &Entry) -> Ids {
        let node = child(dir, entry);
        let Some(meta) = self.meta(&node, entry) else {
            return Ids::default();
        };
        let known = self
            .old_nfo
            .get(&node.rel[..])
            .filter(|old| old.size == meta.size && old.mtime == meta.mtime);
        let ids = match known {
            Some(old) => old.ids.clone(),
            None => match self.tree.read_head(&node, nfo::MAX_BYTES) {
                Ok(data) => nfo::read_ids(&data),
                // Not stored, so the next scan tries again.
                Err(_) => return Ids::default(),
            },
        };
        self.nfo.push(NfoFile {
            rel: node.rel,
            size: meta.size,
            mtime: meta.mtime,
            ids: ids.clone(),
        });
        ids
    }

    fn add_subtitles(&mut self, dir: &Dir, listing: &Listing, files: &mut [LocalFile]) {
        let stems: Vec<String> = files
            .iter()
            .map(|file| {
                let name = file.rel.rsplit('/').next().unwrap_or_default();
                name.rsplit_once('.').map_or(name, |(stem, _)| stem).into()
            })
            .collect();
        let only = listing.subtitles.len() == 1;
        self.assign(&dir.node, &listing.subtitles, &stems, false, only, files);
        for subs in &listing.dirs {
            if !sidecar::is_subs_dir(&subs.name) || self.should_stop() {
                continue;
            }
            let node = child(&dir.node, subs);
            let inner = self.list(&node);
            self.assign(&node, &inner.subtitles, &stems, true, false, files);
            // "Subs/Show.S01E02/2_English.srt"
            for entry in &inner.dirs {
                let Some(at) = stems.iter().position(|stem| *stem == entry.name) else {
                    continue;
                };
                if self.should_stop() {
                    break;
                }
                let node = child(&node, entry);
                let inner = self.list(&node);
                let one = &stems[at..=at];
                let file = &mut files[at..=at];
                self.assign(&node, &inner.subtitles, one, true, false, file);
            }
        }
        for file in files {
            file.subs.sort_by(|a, b| a.rel.cmp(&b.rel));
        }
    }

    fn assign(
        &mut self,
        dir: &Node,
        subtitles: &[Entry],
        stems: &[String],
        apart: bool,
        only: bool,
        files: &mut [LocalFile],
    ) {
        for entry in subtitles {
            let Some(format) = sidecar::format(&entry.name) else {
                continue;
            };
            let stem = &entry.name[..entry.name.len() - format.len() - 1];
            let Some((at, label)) = sidecar::owner(stems, stem, apart, only) else {
                continue;
            };
            let node = child(dir, entry);
            let Some(meta) = self.meta(&node, entry) else {
                continue;
            };
            if meta.size == 0 || meta.size > sidecar::MAX_BYTES {
                continue;
            }
            files[at].subs.push(Sidecar {
                rel: node.rel,
                doc: node.doc,
                size: meta.size,
                format: format.to_owned(),
                language: label.language,
                forced: label.forced,
                sdh: label.sdh,
            });
        }
    }

    fn report(&mut self, last: bool) {
        if !last && self.reported.elapsed() < self.options.progress_every {
            return;
        }
        self.reported = Instant::now();
        let batch = &self.files[self.batch_start..];
        (self.progress)(Progress {
            stats: self.stats,
            batch,
        });
        self.batch_start = self.files.len();
    }

    fn finish(&mut self, old: &FolderIndex, unfinished: &HashSet<String>) -> Outcome {
        let mut outcome = Outcome {
            stats: self.stats,
            cancelled: self.stop == Some(Stop::Cancelled),
            limit: match self.stop {
                Some(Stop::Limit(limit)) => Some(limit),
                _ => None,
            },
            ..Outcome::default()
        };
        if outcome.limit.is_some() {
            outcome.state = FolderState::TooManyFiles;
        }
        let mut files = std::mem::take(&mut self.files);
        let mut nfo = std::mem::take(&mut self.nfo);
        for file in &mut files {
            match self.old.get(&file.rel[..]) {
                None => outcome.added.push(file.id.clone()),
                Some(old) => {
                    // The path decides the match, so a new size or time alone
                    // keeps it. New evidence starts over, but never undoes
                    // what the user said.
                    let evidence = old.parsed != file.parsed || old.nfo != file.nfo;
                    if evidence && !file.link.is_users() {
                        file.link = Link::None;
                    }
                    if evidence || old.size != file.size || old.mtime != file.mtime {
                        outcome.changed.push(file.id.clone());
                    }
                }
            }
        }
        // Anything below a folder that was not read to the end may still exist.
        let kept = |rel: &str| {
            let mut at = rel;
            while let Some((parent, _)) = at.rsplit_once('/') {
                if unfinished.contains(parent) {
                    return true;
                }
                at = parent;
            }
            // A link to a file is "unfinished" under its own name.
            unfinished.contains("") || unfinished.contains(rel) || self.unread.contains(rel)
        };
        for file in old
            .files
            .iter()
            .filter(|file| !self.seen.contains(&file.rel))
        {
            let mut file = file.clone();
            // Rows taken over from an old parser version are read again.
            let mut video = true;
            if !self.same_parser {
                let parsed = parse::parse(&file.rel);
                video = parsed.is_some();
                if parsed.as_ref() != Some(&file.parsed) && !file.link.is_users() {
                    file.link = Link::None;
                }
                file.parsed = parsed.unwrap_or_default();
            }
            if video && kept(&file.rel) && files.len() < self.options.max_videos {
                files.push(file);
            } else {
                outcome.removed.push(file.id);
            }
        }
        let read: HashSet<String> = nfo.iter().map(|file| file.rel.clone()).collect();
        nfo.extend(
            old.nfo
                .iter()
                .filter(|file| !read.contains(&file.rel) && kept(&file.rel))
                .cloned(),
        );
        files.sort_by(|a, b| a.rel.cmp(&b.rel));
        nfo.sort_by(|a, b| a.rel.cmp(&b.rel));
        outcome.index = FolderIndex {
            parser: parse::VERSION,
            files,
            nfo,
        };
        outcome
    }
}

pub(crate) fn is_below(rel: &str, dir: &str) -> bool {
    rel.strip_prefix(dir)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}
