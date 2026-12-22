//! Stored data. Every struct fills missing fields with defaults and ignores
//! unknown ones, and every enum has a variant for values written by a newer
//! version, so one new field never costs the user the whole list.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::parse::Parsed;

/// Device keys; none of them belongs in sync or backups.
pub const FOLDERS_KEY: &str = "local_media:folders:v1";
pub const CHOICES_KEY: &str = "local_media:choices:v1";
/// Profile key: positions are personal, matches are not.
pub const POSITIONS_KEY: &str = "local_media:positions:v1";

/// One key per folder, so that a rescan rewrites only that folder.
pub fn index_key(folder_id: &str) -> String {
    format!("local_media:index:v1:{folder_id}")
}

/// Short stable id over several fields. Lengths are part of the hash, so
/// ("ab", "c") and ("a", "bc") differ.
pub(crate) fn hash_id(parts: &[&[u8]]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    hex(&hash.finalize()[..16])
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    text.as_bytes()
        .chunks(2)
        .map(|pair| {
            let digit = |byte: u8| (byte as char).to_digit(16);
            Some((digit(pair[0])? * 16 + digit(pair[1])?) as u8)
        })
        .collect()
}

/// A folder the user added.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Folder {
    pub id: String,
    pub name: String,
    pub place: Place,
    /// Seconds since 1970 of the last complete scan, 0 = never.
    pub scanned_at: u64,
    pub state: FolderState,
}

impl Folder {
    /// The id comes from the place, so removing a folder and adding it again
    /// finds the corrections made earlier.
    pub fn new(name: impl Into<String>, place: Place) -> Self {
        let id = match &place {
            Place::Path { path } => hash_id(&[b"path", raw_path(path).as_bytes()]),
            Place::Tree { uri } => hash_id(&[b"tree", uri.as_bytes()]),
            Place::DeviceVideos => hash_id(&[b"device"]),
            Place::Unknown => String::new(),
        };
        Self {
            id,
            name: name.into(),
            place,
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Place {
    /// Windows and Linux.
    Path {
        #[serde(with = "path_text")]
        path: PathBuf,
    },
    /// Android folder picked by the user.
    Tree { uri: String },
    /// All videos of an Android device.
    DeviceVideos,
    /// Written by a newer version.
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderState {
    Scanning,
    NotConnected,
    NoPermission,
    TooManyFiles,
    #[default]
    #[serde(other)]
    Ready,
}

/// A path as text. Names that are not valid Unicode are legal on Linux and
/// Windows, and serde refuses them, which would lose the whole list.
const RAW: &str = "hex-path:";

pub(crate) fn raw_path(path: &Path) -> String {
    match path.to_str() {
        Some(text) if !text.starts_with(RAW) => text.to_owned(),
        _ => format!("{RAW}{}", hex(&os_bytes(path))),
    }
}

pub(crate) fn from_raw_path(text: &str) -> Option<PathBuf> {
    match text.strip_prefix(RAW) {
        Some(encoded) => os_path(unhex(encoded)?),
        None => Some(PathBuf::from(text)),
    }
}

#[cfg(unix)]
fn os_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(unix)]
fn os_path(bytes: Vec<u8>) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    Some(std::ffi::OsString::from_vec(bytes).into())
}

#[cfg(windows)]
fn os_bytes(path: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[cfg(windows)]
fn os_path(bytes: Vec<u8>) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let wide: Vec<u16> = bytes
        .as_chunks()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    Some(std::ffi::OsString::from_wide(&wide).into())
}

mod path_text {
    use super::*;
    use serde::{Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&raw_path(path))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<PathBuf, D::Error> {
        let text = String::deserialize(deserializer)?;
        from_raw_path(&text).ok_or_else(|| D::Error::custom("broken path"))
    }
}

/// Everything known about one folder's files.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FolderIndex {
    /// [`crate::parse::VERSION`] that read the names. Another version reads
    /// them again without touching the disk.
    pub parser: u32,
    pub files: Vec<LocalFile>,
    /// `.nfo` files already read, so that a rescan does not read them again.
    pub nfo: Vec<NfoFile>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NfoFile {
    pub rel: String,
    pub size: u64,
    pub mtime: u64,
    pub ids: Ids,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalFile {
    /// Hash of folder id and relative path.
    pub id: String,
    /// Relative path with '/' on every platform. For showing and parsing; use
    /// [`crate::scan::StdTree::open_path`] to get a path to open.
    pub rel: String,
    /// Android document id, or the exact path when `rel` cannot hold it.
    pub doc: Option<String>,
    pub size: u64,
    pub mtime: u64,
    pub parsed: Parsed,
    /// Ids from `.nfo` files. The name wins, see [`LocalFile::title_ids`].
    pub nfo: Ids,
    pub link: Link,
    pub subs: Vec<Sidecar>,
}

impl LocalFile {
    pub fn file_id(folder_id: &str, rel: &str, doc: Option<&str>) -> String {
        // Only a name that is not Unicode needs more than `rel`. An Android
        // document id may change when a card is formatted or moved.
        let exact = doc.filter(|doc| doc.starts_with(RAW)).unwrap_or(rel);
        hash_id(&[folder_id.as_bytes(), exact.as_bytes()])
    }

    /// Ids of the title from the name and folders, completed by `.nfo` files.
    pub fn title_ids(&self) -> Ids {
        self.parsed.ids.or(&self.nfo)
    }
}

/// Ids as people write them into names. TVDB is only a hint: Nova has no id
/// space for it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ids {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imdb: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmdb: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tvdb: Option<u32>,
}

impl Ids {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Own ids first, gaps filled from `other`.
    pub fn or(&self, other: &Self) -> Self {
        Self {
            imdb: self.imdb.clone().or_else(|| other.imdb.clone()),
            tmdb: self.tmdb.or(other.tmdb),
            tvdb: self.tvdb.or(other.tvdb),
        }
    }

    /// In the form used by addons. TMDB numbers movies and series separately,
    /// so the kind has to be known.
    pub fn to_title_ids(&self, kind: TitleKind) -> TitleIds {
        let mut ids = TitleIds::default();
        if let Some(imdb) = &self.imdb {
            ids.insert("imdb", imdb);
        }
        if let Some(tmdb) = self.tmdb {
            match kind {
                TitleKind::Movie => ids.insert("tmdb:movie", &tmdb.to_string()),
                TitleKind::Series => ids.insert("tmdb:tv", &tmdb.to_string()),
                TitleKind::Other => {}
            }
        }
        ids
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitleKind {
    Movie,
    Series,
    /// Channels, manga and whatever else an addon lists. Never matched.
    #[default]
    #[serde(other)]
    Other,
}

impl TitleKind {
    pub fn from_media_type(media_type: &str) -> Self {
        match media_type {
            "movie" => Self::Movie,
            "series" | "anime" => Self::Series,
            _ => Self::Other,
        }
    }
}

/// Catalog ids in the text form of `providers::ExternalId::parse`:
/// `imdb:tt1`, `tmdb:tv:1`, `tmdb:movie:1`, `mal:anime:1`, `anilist:anime:1`.
/// The part before the last colon is the id space.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TitleIds(pub BTreeSet<String>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SameIds {
    /// At least one shared id and none that differs.
    Yes,
    /// Different ids in the same space, or a side that contradicts itself.
    No,
    /// No common id space.
    Unknown,
}

impl TitleIds {
    pub fn insert(&mut self, space: &str, value: &str) {
        self.0.insert(format!("{space}:{value}"));
    }

    fn in_space<'a>(&'a self, space: &'a str) -> impl Iterator<Item = &'a str> {
        self.0
            .iter()
            .filter_map(|id| id.rsplit_once(':'))
            .filter(move |(own, _)| *own == space)
            .map(|(_, value)| value)
    }

    /// Same rule as `providers::match_metadata`: one contradiction outweighs
    /// any number of equal ids.
    pub fn same(&self, other: &Self) -> SameIds {
        let mut result = SameIds::Unknown;
        let spaces: BTreeSet<&str> = self
            .0
            .iter()
            .filter_map(|id| id.rsplit_once(':'))
            .map(|(space, _)| space)
            .collect();
        for space in spaces {
            let mut theirs = other.in_space(space).peekable();
            if theirs.peek().is_none() {
                continue;
            }
            if !self.in_space(space).eq(theirs) || self.in_space(space).count() != 1 {
                return SameIds::No;
            }
            result = SameIds::Yes;
        }
        result
    }
}

/// A title of an addon or the library.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TitleRef {
    pub media_type: String,
    pub title_id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    pub ids: TitleIds,
}

impl TitleRef {
    /// Adds the id that `title_id` itself is, for addons that send no others:
    /// `tt0386676`, `tmdb:2316`. Call this when filling in a candidate.
    pub fn with_own_id(mut self) -> Self {
        let id = &self.title_id;
        let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        if id.strip_prefix("tt").is_some_and(digits) {
            self.ids.0.insert(format!("imdb:{id}"));
        } else if let Some(number) = id.strip_prefix("tmdb:").filter(|number| digits(number)) {
            match TitleKind::from_media_type(&self.media_type) {
                TitleKind::Movie => self.ids.insert("tmdb:movie", number),
                TitleKind::Series => self.ids.insert("tmdb:tv", number),
                TitleKind::Other => {}
            }
        }
        self
    }

    /// Same title, also when two addons use different ids for it.
    pub fn is_same(&self, other: &Self) -> bool {
        (!self.title_id.is_empty() && self.title_id == other.title_id)
            || self.ids.same(&other.ids) == SameIds::Yes
    }
}

/// The title and episodes of one file. `episodes` is empty for movies and has
/// several entries for a file like S02E12-E13.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EpisodeRef {
    #[serde(flatten)]
    pub title: TitleRef,
    pub episodes: Vec<EpisodeNo>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EpisodeNo {
    pub video_id: String,
    pub season: u32,
    pub number: u32,
}

/// Why a file was attached without asking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    Id,
    TitleAndYear,
    OnlyTitle,
    #[default]
    #[serde(other)]
    Unknown,
}

/// Most suggestions kept for one file.
pub const MAX_SUGGESTIONS: usize = 5;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Link {
    /// Shown in "Needs your choice"; `titles` may be empty.
    Suggested {
        #[serde(default)]
        titles: Vec<TitleRef>,
    },
    Auto {
        to: EpisodeRef,
        #[serde(default)]
        why: Why,
    },
    /// Copy of the user's choice. [`crate::choices::Choices`] is the original.
    User {
        to: EpisodeRef,
    },
    Ignored,
    /// Not looked up yet.
    #[default]
    #[serde(other)]
    None,
}

impl Link {
    pub fn attached(&self) -> Option<&EpisodeRef> {
        match self {
            Self::Auto { to, .. } | Self::User { to } => Some(to),
            _ => None,
        }
    }

    /// Made by the user, so a rescan must not change it.
    pub fn is_users(&self) -> bool {
        matches!(self, Self::User { .. } | Self::Ignored)
    }
}

/// A subtitle file next to a video.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sidecar {
    pub rel: String,
    pub doc: Option<String>,
    pub size: u64,
    /// `srt`, `ass`, `ssa` or `vtt`.
    pub format: String,
    /// Two-letter code when the name says one.
    pub language: Option<String>,
    pub forced: bool,
    /// For the hard of hearing.
    pub sdh: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[&str]) -> TitleIds {
        TitleIds(list.iter().map(|id| (*id).to_owned()).collect())
    }

    #[test]
    fn unknown_fields_and_variants_do_not_lose_the_list() {
        let folders: Vec<Folder> = serde_json::from_str(
            r#"[{"id":"a","name":"Series","place":{"kind":"path","path":"/x"},"state":"ready","new":1},
                {"id":"b","place":{"kind":"cloud","account":{"x":1}},"state":"sleeping"}]"#,
        )
        .unwrap();
        assert_eq!(folders[0].place, Place::Path { path: "/x".into() });
        assert_eq!(folders[1].place, Place::Unknown);
        assert_eq!(folders[1].state, FolderState::Ready);
        let file: LocalFile = serde_json::from_str(
            r#"{"id":"1","link":{"kind":"maybe","titles":[1]},"parsed":{"kind":"clip"}}"#,
        )
        .unwrap();
        assert_eq!(file.link, Link::None);
        let link: Link = serde_json::from_str(
            r#"{"kind":"auto","why":"stars","to":{"title_id":"tt1","episodes":[{"video_id":"v","number":2}]}}"#,
        )
        .unwrap();
        assert_eq!(link.attached().unwrap().title.title_id, "tt1");
    }

    #[test]
    fn data_survives_a_round_trip() {
        let to = EpisodeRef {
            title: TitleRef {
                media_type: "series".into(),
                title_id: "tt1".into(),
                title: "Crna mačka".into(),
                year: Some(2007),
                ids: ids(&["imdb:tt1", "tmdb:tv:5"]),
            },
            episodes: vec![EpisodeNo {
                video_id: "tt1:1:2".into(),
                season: 1,
                number: 2,
            }],
        };
        for link in [
            Link::None,
            Link::Ignored,
            Link::Suggested {
                titles: vec![to.title.clone()],
            },
            Link::Auto {
                to: to.clone(),
                why: Why::TitleAndYear,
            },
            Link::User { to },
        ] {
            let text = serde_json::to_string(&link).unwrap();
            assert_eq!(serde_json::from_str::<Link>(&text).unwrap(), link, "{text}");
        }
        for place in [
            Place::Path {
                path: "/mnt/hex-path:x/č".into(),
            },
            Place::Path {
                path: "hex-path:relative".into(),
            },
            Place::Tree {
                uri: "content://x".into(),
            },
            Place::DeviceVideos,
        ] {
            let text = serde_json::to_string(&place).unwrap();
            assert_eq!(
                serde_json::from_str::<Place>(&text).unwrap(),
                place,
                "{text}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn paths_that_are_not_unicode_are_stored_exactly() {
        use std::os::unix::ffi::OsStrExt;
        let path = PathBuf::from(std::ffi::OsStr::from_bytes(b"/mnt/ma\xe8ka"));
        let place = Place::Path { path };
        let text = serde_json::to_string(&place).unwrap();
        assert_eq!(serde_json::from_str::<Place>(&text).unwrap(), place);
    }

    #[test]
    fn one_contradiction_outweighs_equal_ids() {
        let a = ids(&["imdb:tt1", "tmdb:tv:5"]);
        assert_eq!(a.same(&ids(&["imdb:tt1"])), SameIds::Yes);
        assert_eq!(a.same(&ids(&["imdb:tt1", "tmdb:tv:6"])), SameIds::No);
        assert_eq!(a.same(&ids(&["tmdb:movie:5"])), SameIds::Unknown);
        assert_eq!(a.same(&ids(&["imdb:tt1", "imdb:tt2"])), SameIds::No);
        assert_eq!(
            ids(&["mal:anime:1", "mal:anime:2"]).same(&ids(&["mal:anime:1"])),
            SameIds::No
        );
        assert_eq!(a.same(&TitleIds::default()), SameIds::Unknown);
    }

    #[test]
    fn folder_ids_depend_only_on_the_place() {
        let place = Place::Path {
            path: "/mnt/a".into(),
        };
        assert_eq!(
            Folder::new("A", place.clone()).id,
            Folder::new("B", place).id
        );
        assert_ne!(hash_id(&[b"ab", b"c"]), hash_id(&[b"a", b"bc"]));
    }
}
