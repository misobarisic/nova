//! What a file and folder name says: movie or episode, title, year, numbers.
//!
//! Pure text, no I/O. The rules prefer "not sure" over a guess, because a
//! wrong title later means wrong progress in the user's trackers. All marks
//! are ASCII, so the code scans bytes and only cuts at ASCII positions.

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use crate::types::Ids;

/// Raise this when the rules change, so that stored names are read again.
pub const VERSION: u32 = 1;

/// File systems stop at 255; Android document names have no limit.
const MAX_NAME: usize = 400;
const MAX_DIRS: usize = 12;
/// Longer ranges are more likely a number in the title.
const MAX_RANGE: u32 = 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Movie,
    Episode,
    #[default]
    #[serde(other)]
    Unknown,
}

/// First and last number, equal for a single episode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Span {
    pub first: u32,
    pub last: u32,
}

impl Span {
    fn new(first: u32, last: Option<u32>) -> Self {
        let last = last.unwrap_or(first);
        let valid = first <= last && last - first <= MAX_RANGE;
        Self {
            first,
            last: if valid { last } else { first },
        }
    }

    pub fn numbers(self) -> std::ops::RangeInclusive<u32> {
        self.first..=self.last.min(self.first.saturating_add(MAX_RANGE))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Parsed {
    pub kind: Kind,
    pub title: String,
    pub year: Option<u16>,
    /// The year had no brackets, so it may belong to the title
    /// ("Wonder Woman 1984").
    pub loose_year: bool,
    pub season: Option<u32>,
    pub episodes: Option<Span>,
    /// Running number without a season.
    pub absolute: Option<Span>,
    /// `2024-03-15`
    pub date: Option<String>,
    /// Ids of the movie or show.
    pub ids: Ids,
    /// Ids that name only this episode.
    pub episode_ids: Ids,
    /// Title of the show folder when it has season folders and differs from
    /// the title in the file name.
    pub folder_title: Option<String>,
    pub folder_year: Option<u16>,
}

/// Compares titles exactly like `normalized_titles` in Nova's
/// `providers::matching`: lower case, letters and digits only. Composing first
/// is the one addition, for names written by macOS.
pub fn title_key(title: &str) -> String {
    title
        .nfc()
        .flat_map(char::to_lowercase)
        .filter(|character| character.is_alphanumeric())
        .collect()
}

/// Video files Nova looks for, and offers in the file dialog.
pub const EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "m4v", "avi", "mov", "webm", "ts", "m2ts", "wmv", "flv", "mpg", "mpeg", "ogv",
];

pub fn is_video(name: &str) -> bool {
    !name.starts_with('.')
        && name
            .rsplit_once('.')
            .is_some_and(|(_, ext)| contains_ci(EXTENSIONS, ext))
}

/// Folders that are never entered. `parents` are the folders above, from the
/// top. Extras only count as extras inside something: "Extras" at the top is
/// the series of that name until its files say otherwise.
pub fn skip_dir(parents: &[&str], name: &str) -> bool {
    const ALWAYS: &[&str] = &[
        "@eadir",
        "$recycle.bin",
        "#recycle",
        "system volume information",
        "lost+found",
        "sub",
        "subs",
        "subtitle",
        "subtitles",
        "sample",
        "samples",
    ];
    name.starts_with('.')
        || contains_ci(ALWAYS, name)
        || (is_bonus_dir(name)
            && parents
                .last()
                .is_some_and(|parent| !is_container(&tidy(parent))))
}

/// The folder that stands for the show (or holds the movie), as a prefix of
/// `rel`; empty for the top folder.
pub fn show_dir(rel: &str, kind: Kind) -> &str {
    let Some((dir, _)) = rel.rsplit_once('/') else {
        return "";
    };
    if kind == Kind::Movie {
        return dir;
    }
    let raw: Vec<&str> = dir.split('/').collect();
    let names: Vec<String> = raw.iter().map(|name| tidy(name)).collect();
    let keep = Dirs::read(&names).top;
    let length: usize = raw[..keep].iter().map(|name| name.len() + 1).sum();
    &rel[..length.saturating_sub(1)]
}

/// `rel` is relative to the added folder, with '/' between folders. `None`
/// means the file is not a video or is a sample, trailer or other extra.
pub fn parse(rel: &str) -> Option<Parsed> {
    let mut parts: Vec<&str> = rel
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    let file = parts.pop()?;
    if !is_video(file) {
        return None;
    }
    let stem = tidy(file.rsplit_once('.')?.0);
    let first = parts.len().saturating_sub(MAX_DIRS);
    let dirs: Vec<String> = parts[first..].iter().map(|part| tidy(part)).collect();
    if is_bonus_file(&stem) {
        return None;
    }
    let folders = Dirs::read(&dirs);
    if let Some(at) = (0..dirs.len()).find(|&at| is_bonus_dir(&dirs[at])) {
        let parents: Vec<&str> = dirs[..at].iter().map(String::as_str).collect();
        let series = dirs[at + 1..].iter().any(|dir| season_dir(dir).is_some())
            || strong_mark(&stem).is_some();
        if skip_dir(&parents, &dirs[at]) || !series {
            return None;
        }
    }
    if dirs.iter().any(|dir| skip_dir(&[], dir)) {
        return None;
    }
    Some(read(&stem, &folders))
}

fn read(stem: &str, folders: &Dirs) -> Parsed {
    let mut parsed = Parsed::default();
    if is_camera(stem) {
        return parsed;
    }
    let show = folders.show.as_ref();
    let (own_ids, id_at, text) = take_ids(stem);
    let (mut text, group) = match all_brackets(&text) {
        Some(text) => (text, true),
        None => {
            let (rest, group) = strip_group(strip_site(&text));
            match text
                .trim()
                .strip_prefix('[')
                .and_then(|text| text.split_once(']'))
            {
                // "[REC] (2007)": the bracket is the title, not a group.
                Some((name, _)) if rest.starts_with('(') && plain_year(rest, 1).is_some() => {
                    (format!("{name} {rest}"), false)
                }
                _ => (rest.to_owned(), group),
            }
        }
    };
    text = drop_technical(&text);

    let mut found = find_mark(&text, folders, group);
    // "Show.S01E02-GROUP/a8f3.mkv": the folder names the release.
    if matches!(found, Found::Nothing)
        && let Some(release) = &folders.release
        && let Some(mark) = strong_mark(release)
    {
        text = release.clone();
        found = Found::Mark(mark);
    }
    match found {
        Found::Mark(mark) => read_episode(&mut parsed, &text, mark, folders),
        Found::Unsure => {
            parsed.title = title(split_year(&text).0);
            return parsed;
        }
        Found::Nothing => {
            let season = season_token(&text, 0).filter(|found| !is_numbered_movie(&text, found));
            if folders.season.is_some() || folders.structured || season.is_some() {
                // A whole season in one file, or a file in a season folder
                // without a number.
                let cut = season.as_ref().map_or(text.len(), |found| found.start);
                let (before, year) = split_year(&text[..cut]);
                parsed.title = title(before);
                parsed.season = season.and_then(|found| found.season);
                parsed.year = year.map(|year| year.value);
                return parsed;
            }
            read_movie(&mut parsed, stem, &text, folders);
        }
    }

    if parsed.kind == Kind::Movie {
        parsed.ids = if own_ids.is_empty() {
            show.filter(|show| belongs_to(&parsed, show))
                .map(|show| show.ids.clone())
                .unwrap_or_default()
        } else {
            own_ids
        };
    } else {
        // An id in front of the episode mark is the show, behind it the
        // episode. A folder id is always the show.
        let episode_id = strong_mark(&stem[..id_at]).is_some();
        let folder_ids = show.map(|show| show.ids.clone()).unwrap_or_default();
        if episode_id || !folder_ids.is_empty() {
            parsed.episode_ids = own_ids;
            parsed.ids = folder_ids;
        } else {
            parsed.ids = own_ids;
        }
    }
    if parsed.title.is_empty() && parsed.ids.is_empty() {
        parsed.kind = Kind::Unknown;
    }
    parsed
}

fn read_episode(parsed: &mut Parsed, text: &str, mark: Mark, folders: &Dirs) {
    parsed.kind = Kind::Episode;
    let (before, year) = split_year(&text[..mark.start]);
    let (name, title_season) = split_trailing_season(&title(before));
    parsed.title = name;
    parsed.year = year.as_ref().map(|year| year.value);
    parsed.loose_year = year.is_some_and(|year| !year.brackets);
    match mark.number {
        Number::Season(season) => {
            parsed.season = Some(season);
            parsed.episodes = Some(mark.span);
        }
        Number::Date(date) => parsed.date = Some(date),
        Number::Plain => match folders.season.or(title_season) {
            Some(season) => {
                parsed.season = Some(season);
                parsed.episodes = Some(mark.span);
            }
            None => parsed.absolute = Some(mark.span),
        },
    }
    let Some(show) = &folders.show else { return };
    if parsed.title.is_empty() {
        parsed.title = show.title.clone();
        parsed.year = show.year;
        parsed.loose_year = show.loose_year;
    } else if title_key(&parsed.title) == title_key(&show.title) {
        // Same title; people write folders more carefully than releases.
        parsed.title = show.title.clone();
        if parsed.year.is_none() {
            parsed.year = show.year;
            parsed.loose_year = show.loose_year;
        }
    } else if folders.structured && !show.title.is_empty() {
        parsed.folder_title = Some(show.title.clone());
        parsed.folder_year = show.year;
    }
}

fn read_movie(parsed: &mut Parsed, stem: &str, text: &str, folders: &Dirs) {
    parsed.kind = Kind::Movie;
    let (before, year) = split_year(text);
    let mut name = title(before);
    if year.as_ref().is_some_and(|year| year.brackets) {
        name = strip_order_number(&name).to_owned();
    }
    parsed.title = name;
    parsed.year = year.as_ref().map(|year| year.value);
    parsed.loose_year = year.is_some_and(|year| !year.brackets);

    let nameless = is_container(&parsed.title) || is_nameless(&parsed.title);
    if let Some(show) = &folders.show
        && parsed.year.is_none()
        // "Halloween Collection (1978-2022)" is not one movie.
        && !show.year_range
        && !show.title.is_empty()
    {
        let (own, folder) = (title_key(&parsed.title), title_key(&show.title));
        let few_letters = parsed.title.chars().filter(|c| c.is_alphabetic()).count() < 2
            || parsed.title.chars().count() < 3;
        let same = own == folder;
        let take = nameless
            || (show.year.is_some()
                && (same
                    || few_letters
                    || is_scene_short_name(stem)
                    || (own.chars().count() > 3 && folder.contains(&own))));
        if take {
            parsed.title = show.title.clone();
            parsed.year = show.year;
            parsed.loose_year = show.loose_year;
            return;
        }
    }
    if nameless {
        parsed.title.clear();
    }
}

/// A folder id counts for a movie only when the folder is that movie's own:
/// collections carry ids too.
fn belongs_to(movie: &Parsed, show: &Show) -> bool {
    let (own, folder) = (title_key(&movie.title), title_key(&show.title));
    own.is_empty()
        || folder.is_empty()
        || own.contains(&folder)
        || folder.contains(&own)
        || (movie.year.is_some() && movie.year == show.year)
}

// ---------------------------------------------------------------- folders

struct Show {
    title: String,
    year: Option<u16>,
    loose_year: bool,
    year_range: bool,
    ids: Ids,
}

#[derive(Default)]
struct Dirs {
    season: Option<u32>,
    /// There is a season or specials folder between the show and the file.
    structured: bool,
    show: Option<Show>,
    /// Folder of a single episode, like "Show.S01E02.1080p-GROUP".
    release: Option<String>,
    /// How many folders from the top lead to the show folder, included.
    top: usize,
}

impl Dirs {
    fn read(dirs: &[String]) -> Self {
        let mut result = Self {
            top: dirs.len(),
            ..Self::default()
        };
        for (at, dir) in dirs.iter().enumerate().rev() {
            result.top = at + 1;
            if let Some(season) = season_dir(dir) {
                if result.season.is_none() {
                    result.season = season;
                }
                result.structured = true;
                result.top = at;
                continue;
            }
            if is_part_dir(dir) {
                result.top = at;
                continue;
            }
            if is_container(dir) {
                break;
            }
            // "Movies/2019" and "Series/M" sort files, but "1923/Season 1"
            // is a show.
            if !result.structured && is_sorting_dir(dir) {
                result.top = at;
                continue;
            }
            if result.release.is_none() && !result.structured && strong_mark(dir).is_some() {
                result.release = Some(drop_technical(strip_group(strip_site(dir)).0));
                result.top = at;
                continue;
            }
            let (ids, _, text) = take_ids(dir);
            let text = drop_technical(strip_group(strip_site(&text)).0);
            let token = season_token(&text, 1).filter(|found| !is_numbered_movie(&text, found));
            let name = token
                .as_ref()
                .map_or(&text[..], |found| &text[..found.start]);
            let (before, mut year) = split_year(name);
            let mut name = title(before);
            if name.is_empty() {
                name = title(dir);
            }
            if token.is_some() && year.is_none() {
                year = split_year(&text).1;
            }
            if result.season.is_none() {
                result.season = token.as_ref().and_then(|found| found.season);
            }
            // "Movies 2017" and "Anime 2024" sort files too.
            if !is_container(&name) {
                result.show = Some(Show {
                    title: name,
                    loose_year: year.as_ref().is_some_and(|year| !year.brackets),
                    year_range: year.as_ref().is_some_and(|year| year.range),
                    year: year.map(|year| year.value),
                    ids,
                });
            }
            break;
        }
        result
    }
}

const SEASON_WORDS: &[&str] = &[
    "season",
    "series",
    "sezona",
    "sezone",
    "sezonu",
    "sezon",
    "staffel",
    "saison",
    "temporada",
    "stagione",
    "seizoen",
    "säsong",
    "sæson",
    "sesong",
    "kausi",
    "série",
    "serie",
    "sezóna",
    "évad",
    "сезон",
];

const EPISODE_WORDS: &[&str] = &[
    "episode",
    "épisode",
    "epizoda",
    "epizode",
    "epizodu",
    "epizod",
    "folge",
    "episodio",
    "episódio",
    "capítulo",
    "capitulo",
    "aflevering",
    "avsnitt",
    "afsnit",
    "jakso",
    "odcinek",
    "díl",
    "bölüm",
    "rész",
    "серия",
    "eps",
    "ep",
];

/// `Some(None)` is a season folder without one clear number ("Season 1-3").
fn season_dir(dir: &str) -> Option<Option<u32>> {
    const SPECIALS: &[&str] = &[
        "special",
        "specials",
        "ova",
        "ovas",
        "oad",
        "oads",
        "specijali",
        "spezial",
        "spéciaux",
        "especiales",
        "speciali",
    ];
    let dir = dir.trim();
    if contains_ci(SPECIALS, dir) {
        return Some(Some(0));
    }
    let found = season_token(dir, 0)?;
    // Only at the start: "Severance Season 1" is the show folder itself.
    (found.start == 0 && !is_numbered_movie(dir, &found)).then_some(found.season)
}

/// Levels that say nothing about the title or the season.
fn is_part_dir(dir: &str) -> bool {
    const WORDS: &[&str] = &[
        "book", "buch", "knjiga", "volume", "vol", "disc", "disk", "cd", "dvd", "part",
    ];
    const NAMES: &[&str] = &["video_ts", "bdmv", "stream", "4k", "uhd", "hd", "sd"];
    contains_ci(NAMES, dir)
        || hard_tag(dir)
        || word_number(dir, 0, WORDS, 3).is_some_and(|(_, end)| end == dir.len())
}

/// Folders that hold many titles.
fn is_container(name: &str) -> bool {
    const NAMES: &[&str] = &[
        "video",
        "videos",
        "videi",
        "movie",
        "movies",
        "film",
        "films",
        "filme",
        "filmi",
        "filmovi",
        "strani filmovi",
        "domaći filmovi",
        "crtani",
        "crtići",
        "crtani filmovi",
        "serije",
        "strane serije",
        "domaće serije",
        "serien",
        "séries",
        "series",
        "seriale",
        "serie",
        "serie tv",
        "películas",
        "peliculas",
        "dessins animés",
        "tv",
        "tv show",
        "tv shows",
        "tvshows",
        "tv series",
        "shows",
        "anime",
        "animes",
        "cartoons",
        "kids",
        "djeca",
        "documentaries",
        "documentary",
        "dokumentarci",
        "download",
        "downloads",
        "preuzimanja",
        "new folder",
        "nova mapa",
        "neuer ordner",
        "nouveau dossier",
        "media",
        "multimedia",
        "library",
        "torrents",
        "complete",
        "completed",
        "incoming",
        "watched",
        "unwatched",
        "other",
        "ostalo",
        "shorts",
        "my videos",
        "moji filmovi",
        "action",
        "comedy",
        "drama",
        "horror",
    ];
    contains_ci(NAMES, name.trim())
}

fn is_sorting_dir(dir: &str) -> bool {
    dir.chars().count() == 1 || (dir.len() == 4 && plain_year(dir, 0).is_some())
}

fn is_bonus_dir(name: &str) -> bool {
    const NAMES: &[&str] = &[
        "extra",
        "extras",
        "featurette",
        "featurettes",
        "trailer",
        "trailers",
        "behind the scenes",
        "deleted scenes",
        "interview",
        "interviews",
        "bonus",
        "bonus features",
        "bonus disc",
        "bonusmaterial",
        "special features",
        "making of",
        "scenes",
        "clips",
        "dodaci",
        "shorts",
        "other",
    ];
    contains_ci(NAMES, name.trim())
}

// ------------------------------------------------------------------ files

/// Samples, trailers, creditless openings. "The Menu" and "The Interview" are
/// movies, so the rarer words need the dash that Plex and Kodi ask for.
fn is_bonus_file(stem: &str) -> bool {
    const ANY: &[&str] = &["sample", "trailer", "featurette"];
    const DASH: &[&str] = &[
        "behindthescenes",
        "deleted",
        "interview",
        "scene",
        "short",
        "other",
    ];
    let bytes = stem.as_bytes();
    if ANY.iter().chain(DASH).any(|word| {
        stem.len()
            .checked_sub(word.len())
            .filter(|&at| starts_with_ci(stem, at, word))
            .is_some_and(|at| match at.checked_sub(1).map(|at| bytes[at]) {
                None => ANY.contains(word),
                Some(b'-') => true,
                Some(b' ' | b'.' | b'_') => ANY.contains(word),
                Some(_) => false,
            })
    }) || starts_with_ci(stem, 0, "sample-")
    {
        return true;
    }
    let text = strip_group(stem).0;
    let bytes = text.as_bytes();
    boundaries(text).any(|at| {
        if starts_with_ci(text, at, "creditless") {
            return true;
        }
        let word = ["ncop", "nced", "menu"]
            .into_iter()
            .find(|word| starts_with_ci(text, at, word));
        let Some(word) = word else { return false };
        // Only "Menu", "Menu 2" or " - Menu 2".
        let lead = text[..at].trim_end_matches([' ', '_', '.']);
        let mut end = at + 4;
        if word == "menu" {
            end = skip(bytes, end, b" _.");
        }
        end = number(bytes, end, 1, 3).map_or(end, |(_, end)| end);
        if word == "menu" {
            end = skip(bytes, end, b" _.");
            (lead.is_empty() || lead.ends_with('-'))
                && (end == text.len() || matches!(bytes[end], b'[' | b'('))
        } else {
            end == text.len() || !is_word(bytes[end]) || matches!(bytes[end], b'v' | b'a' | b'b')
        }
    })
}

/// Names given by cameras, phones and screen recorders.
fn is_camera(stem: &str) -> bool {
    const WORDS: &[&str] = &[
        "vid",
        "img",
        "mov",
        "dsc",
        "pxl",
        "mvi",
        "gopr",
        "dji",
        "gx01",
        "gx02",
        "gh01",
        "gh02",
        "fb_vid",
        "inshot",
        "snapchat",
        "received",
        "rpreplay_final",
        "signal",
        "video",
        "whatsapp video",
        "screenrecord",
        "screenrecorder",
        "screenrecording",
        "screen recording",
        "screen_recording",
        "bildschirmaufnahme",
        "snimka zaslona",
        "snimka_zaslona",
    ];
    let bytes = stem.as_bytes();
    // "20240612_181455", "2024-01-01 12-00-00", also behind one of the words.
    let clock = |mut at: usize| {
        let mut digits = Vec::new();
        while at < bytes.len() && (bytes[at].is_ascii_digit() || b" _-.:".contains(&bytes[at])) {
            digits.extend(bytes[at].is_ascii_digit().then_some(bytes[at]));
            at += 1;
        }
        let part = |from: usize, to: usize| {
            digits
                .get(from..to)
                .and_then(|digits| number(digits, 0, to - from, to - from))
                .map_or(0, |(value, _)| value)
        };
        (12..=17).contains(&digits.len())
            && (1990..2100).contains(&part(0, 4))
            && (1..=12).contains(&part(4, 6))
            && (1..=31).contains(&part(6, 8))
            && at + 8 >= bytes.len()
            && !bytes.get(at).copied().is_some_and(is_word)
    };
    if clock(0) {
        return true;
    }
    WORDS.iter().any(|word| {
        starts_with_ci(stem, 0, word) && {
            let at = skip(bytes, word.len(), b" _-");
            let digit = bytes.get(at).is_some_and(u8::is_ascii_digit);
            // "Video 1" and "Signal 1995" are not from a camera.
            digit && (!matches!(*word, "video" | "signal") || clock(at))
        }
    })
}

/// Names that rippers and downloaders write when they know nothing better.
fn is_nameless(title: &str) -> bool {
    const NAMES: &[&str] = &[
        "main",
        "feature",
        "main feature",
        "title",
        "untitled",
        "output",
        "file",
        "test",
        "cd",
        "disc",
        "disk",
    ];
    let text = title.trim();
    let hash = text.len() >= 16
        && text.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && text.bytes().filter(u8::is_ascii_digit).count() >= 4;
    // MakeMKV: "title_t00".
    let ripper = starts_with_ci(text, 0, "title t")
        && text.len() > 7
        && text[7..].bytes().all(|byte| byte.is_ascii_digit());
    // "04" and "00012", but not "300" or "2012".
    let number = !text.is_empty()
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && (text.starts_with('0') || text.len() == 1 || text.len() > 4);
    hash || ripper || number || contains_ci(NAMES, text)
}

/// "tmx-1080p", "abc-matrix": only useful next to a folder with a year.
fn is_scene_short_name(stem: &str) -> bool {
    stem.split_once('-').is_some_and(|(first, rest)| {
        let plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
        !first.is_empty()
            && !rest.is_empty()
            && first.bytes().all(plain)
            && rest.bytes().all(|byte| plain(byte) || byte == b'-')
    })
}

/// "03 - Iron Man 2 (2010)" in a folder that sorts a collection.
fn strip_order_number(name: &str) -> &str {
    let bytes = name.as_bytes();
    let Some((_, end)) = number(bytes, 0, 1, 3) else {
        return name;
    };
    let next = skip(bytes, end, b" .-");
    let gap = &name[end..next];
    // Not "3.10 to Yuma", "50-50" or "12 Monkeys".
    let order = gap == ". " || gap == " - " || (bytes[0] == b'0' && gap == " ");
    if order && next < name.len() {
        &name[next..]
    } else {
        name
    }
}

// ------------------------------------------------------------------ marks

enum Number {
    Season(u32),
    Plain,
    Date(String),
}

struct Mark {
    start: usize,
    number: Number,
    span: Span,
}

enum Found {
    Mark(Mark),
    /// There is a number, but not one that can be trusted.
    Unsure,
    Nothing,
}

fn plain(start: usize, first: u32, last: Option<u32>) -> Found {
    Found::Mark(Mark {
        start,
        number: Number::Plain,
        span: Span::new(first, last),
    })
}

/// The order of the rules is part of the design: the clearest mark wins, not
/// the first one in the name.
fn find_mark(text: &str, folders: &Dirs, group: bool) -> Found {
    if let Some(mark) = strong_mark(text) {
        return Found::Mark(mark);
    }
    let show_key = folders.show.as_ref().map(|show| title_key(&show.title));
    let show_key = show_key.as_deref().unwrap_or_default();
    // "24 - 05" and "Cowboy Bebop 05 Title" in the folder of that show.
    let in_season = folders.season.is_some();
    // Outside a season folder "Toy Story 3" is a movie, "Cowboy Bebop 05" is
    // not.
    let rest = after_show_name(text, show_key).filter(|rest| in_season || rest.starts_with('0'));
    if in_season || rest.is_some() {
        let start = rest.map_or(0, |rest| text.len() - rest.len());
        let strict = !in_season || rest.is_none();
        if let Some(found) = leading_number(&text[start..], strict) {
            return found;
        }
    }
    let weak = dated(text)
        .or_else(|| season_dash(text))
        .or_else(|| special(text, !show_key.is_empty()))
        .or_else(|| episode_word(text))
        .or_else(|| after_dash(text))
        .or_else(|| group.then(|| in_brackets(text)).flatten());
    if let Some(found) = weak {
        // "Special 26 (2013)/Special 26.mkv": the number is in the title.
        if let Found::Mark(mark) = &found
            && let Some(show) = &folders.show
            && show.year.is_some()
            && !in_season
            && matches!(mark.number, Number::Season(0) | Number::Plain)
            && title_key(&title(split_year(text).0)) == show_key
        {
            return Found::Nothing;
        }
        return found;
    }
    if in_season {
        // "2 Broke Girls Pilot" starts with the show, not with a number.
        let named = !show_key.is_empty() && title_key(text).starts_with(show_key);
        if let Some(found) = (!named).then(|| leading_number(text, false)).flatten() {
            return found;
        }
        return trailing_number(text, show_key, 1);
    }
    if group {
        return trailing_number(text, show_key, 2);
    }
    // "Planet Earth II/04.mkv"
    let name = title(text);
    let bytes = name.as_bytes();
    if !show_key.is_empty()
        && show_key != title_key(&name)
        && let Some((value, end)) = number(bytes, 0, 1, 3)
        && version(bytes, end) == name.len()
    {
        return plain(0, value, None);
    }
    Found::Nothing
}

/// Marks that carry season and episode.
fn strong_mark(text: &str) -> Option<Mark> {
    let bytes = text.as_bytes();
    let make = |start, season, first, last| Mark {
        start,
        number: Number::Season(season),
        span: Span::new(first, last),
    };
    // S01E02, S01E02-E03, S01E02E03, S01E02-03, S01.E02, S01EP02, and the
    // Spanish T01E02.
    for at in boundaries(text) {
        if let Some((season, end)) =
            letter_number(bytes, at, b's', 4).or_else(|| letter_number(bytes, at, b't', 2))
            && let Some((first, end)) = episode_letter(bytes, skip(bytes, end, b" ._-"))
        {
            return Some(make(at, season, first, episode_range(bytes, end, season)));
        }
    }
    // Season 1 Episode 2, 1. sezona 2. epizoda, S01 Folge 2
    for at in boundaries(text) {
        let season =
            either_number(text, at, SEASON_WORDS, 4).or_else(|| letter_number(bytes, at, b's', 2));
        if let Some((season, end)) = season
            && let Some((first, end)) =
                either_number(text, skip(bytes, end, b" ._,-"), EPISODE_WORDS, 4)
        {
            return Some(make(at, season, first, dash_number(bytes, end, 1)));
        }
    }
    // 1x02, 1x01-02, 1x01-1x02
    for at in boundaries(text) {
        if let Some((season, end)) = number(bytes, at, 1, 2)
            && matches!(bytes.get(end), Some(b'x' | b'X'))
            && let Some((first, end)) = number(bytes, end + 1, 2, 3)
        {
            let again = (bytes.get(end) == Some(&b'-'))
                .then(|| number(bytes, end + 1, 1, 2))
                .flatten()
                .filter(|(value, end)| {
                    *value == season && matches!(bytes.get(*end), Some(b'x' | b'X'))
                })
                .and_then(|(_, end)| number(bytes, end + 1, 2, 3))
                .map(|(value, _)| value);
            let last = again.or_else(|| dash_number(bytes, end, 2));
            return Some(make(at, season, first, last));
        }
    }
    None
}

fn episode_letter(bytes: &[u8], at: usize) -> Option<(u32, usize)> {
    letter_number(bytes, at, b'e', 4).or_else(|| {
        matches!(bytes.get(at), Some(b'e' | b'E'))
            .then(|| letter_number(bytes, at + 1, b'p', 4))
            .flatten()
    })
}

/// Everything that can follow "S01E02": E03, -E03, -03, -S01E03, repeated.
fn episode_range(bytes: &[u8], mut at: usize, season: u32) -> Option<u32> {
    let mut last = None;
    loop {
        // One letter as in "S01E02a".
        if bytes.get(at).is_some_and(u8::is_ascii_alphabetic)
            && !bytes.get(at + 1).copied().is_some_and(is_word)
        {
            at += 1;
        }
        let mut next = at;
        for allowed in [&b" ._"[..], b"-+&", b" ._"] {
            if bytes.get(next).is_some_and(|byte| allowed.contains(byte)) {
                next += 1;
            }
        }
        if let Some((again, end)) = letter_number(bytes, next, b's', 4)
            && again == season
        {
            next = end;
        }
        match episode_letter(bytes, next) {
            Some((value, end)) => {
                last = Some(value);
                at = end;
            }
            None => return last.or_else(|| dash_number(bytes, at, 1)),
        }
    }
}

/// "-03" that is not "-1080p" or "-10bit".
fn dash_number(bytes: &[u8], at: usize, min: usize) -> Option<u32> {
    (bytes.get(at) == Some(&b'-'))
        .then(|| number(bytes, at + 1, min, 4))
        .flatten()
        .filter(|&(_, end)| !bytes.get(version(bytes, end)).copied().is_some_and(is_word))
        .map(|(value, _)| value)
}

fn dated(text: &str) -> Option<Found> {
    let bytes = text.as_bytes();
    let separator = |at: usize| bytes.get(at).is_some_and(|byte| b" ._-".contains(byte));
    let date = |start, year: u32, month: u32, day: u32| {
        ((1..=12).contains(&month) && (1..=31).contains(&day)).then(|| {
            Found::Mark(Mark {
                start,
                number: Number::Date(format!("{year:04}-{month:02}-{day:02}")),
                span: Span::default(),
            })
        })
    };
    for at in boundaries(text) {
        if let Some((year, end)) = number(bytes, at, 4, 4)
            && (1900..2100).contains(&year)
            && separator(end)
            && let Some((month, end)) = number(bytes, end + 1, 2, 2)
            && separator(end)
            && let Some((day, _)) = number(bytes, end + 1, 2, 2)
            && let Some(found) = date(at, year, month, day)
        {
            return Some(found);
        }
        // 15.03.2024: 03.04.2024 can be read two ways, so it is not used.
        if let Some((first, end)) = number(bytes, at, 1, 2)
            && separator(end)
            && let Some((second, end)) = number(bytes, end + 1, 1, 2)
            && separator(end)
            && let Some((year, _)) = number(bytes, end + 1, 4, 4)
            && (1900..2100).contains(&year)
        {
            let found = match (first, second) {
                (1..=12, 1..=12) if first != second => Some(Found::Unsure),
                (13.., _) => date(at, year, second, first),
                _ => date(at, year, first, second),
            };
            if found.is_some() {
                return found;
            }
        }
    }
    None
}

/// "S2 - 05"
fn season_dash(text: &str) -> Option<Found> {
    let bytes = text.as_bytes();
    boundaries(text).find_map(|at| {
        let (season, end) = letter_number(bytes, at, b's', 2)?;
        let dash = skip(bytes, end, b" ._");
        let next = skip(bytes, dash + 1, b" ._");
        if dash == end || bytes.get(dash) != Some(&b'-') || next == dash + 1 {
            return None;
        }
        let (first, last, _) = closed_number(bytes, next)?;
        Some(Found::Mark(Mark {
            start: at,
            number: Number::Season(season),
            span: Span::new(first, last),
        }))
    })
}

/// "OVA 04", "SP1". At the start of the name only next to a show folder, else
/// it is a title such as "Special 26".
fn special(text: &str, has_show: bool) -> Option<Found> {
    let bytes = text.as_bytes();
    boundaries(text).find_map(|at| {
        let (first, end) = word_number(text, at, &["special", "ova", "oad", "sp"], 3)?;
        let end = version(bytes, end);
        if (at == 0 && !has_show) || !closes(bytes, end) {
            return None;
        }
        if is_decimal(bytes, end) {
            return Some(Found::Unsure);
        }
        Some(Found::Mark(Mark {
            start: at,
            number: Number::Season(0),
            span: Span::new(first, None),
        }))
    })
}

/// "Ep 23", "Episode 04", "5. epizoda", "E07", "第08話"
fn episode_word(text: &str) -> Option<Found> {
    let bytes = text.as_bytes();
    let found = boundaries(text).find_map(|at| {
        let bare = || {
            // "WALL-E 2008" has no digit after the E, "X-E07" is no episode.
            (at == 0 || bytes[at - 1] != b'-')
                .then(|| letter_number(bytes, at, b'e', 4))
                .flatten()
        };
        let (first, end) = either_number(text, at, EPISODE_WORDS, 4).or_else(bare)?;
        let last = dash_number(bytes, end, 1);
        let mut after = end;
        if last.is_some() {
            after = number(bytes, end + 1, 1, 4)?.1;
        }
        let after = version(bytes, after);
        // Dots are only decimals in names written with spaces.
        if text.contains(' ') && is_decimal(bytes, after) {
            return Some(Found::Unsure);
        }
        (closes(bytes, after) || bytes.get(after) == Some(&b'-')).then(|| plain(at, first, last))
    });
    found.or_else(|| {
        text.match_indices('第').find_map(|(at, mark)| {
            let (first, end) = number(bytes, at + mark.len(), 1, 4)?;
            ["話", "话", "集", "回"]
                .iter()
                .any(|word| text[end..].starts_with(word))
                .then(|| plain(at, first, None))
        })
    })
}

/// " - 08", " - 08v2", " - 01-02"
fn after_dash(text: &str) -> Option<Found> {
    let bytes = text.as_bytes();
    (1..bytes.len()).find_map(|at| {
        if bytes[at] != b'-' || !b" _.".contains(&bytes[at - 1]) {
            return None;
        }
        let next = skip(bytes, at + 1, b" _.");
        if next == at + 1 {
            return None;
        }
        let (first, last, end) = closed_number(bytes, next)?;
        if (1900..2100).contains(&first) && end - next == 4 {
            return None;
        }
        if is_decimal(bytes, end) {
            return Some(Found::Unsure);
        }
        Some(plain(at, first, last))
    })
}

/// "[Group] Show [08][1080p]"
fn in_brackets(text: &str) -> Option<Found> {
    let bytes = text.as_bytes();
    text.match_indices('[').find_map(|(at, _)| {
        let (first, last, end) = closed_number(bytes, at + 1)?;
        (end - at > 2 && end - at < 8 && bytes.get(end) == Some(&b']') && first < 1900)
            .then(|| plain(at, first, last))
    })
}

/// A number with an optional range and version, followed by a real end.
fn closed_number(bytes: &[u8], at: usize) -> Option<(u32, Option<u32>, usize)> {
    let (first, mut end) = number(bytes, at, 1, 4)?;
    let mut last = None;
    if bytes.get(end) == Some(&b'-')
        && let Some((value, next)) = number(bytes, end + 1, 1, 4)
    {
        last = Some(value);
        end = next;
    }
    end = version(bytes, end);
    closes(bytes, end).then_some((first, last, end))
}

/// In a season folder "03 - Title", "03. Title" and "04" are episodes. This
/// comes before the other marks, so "01 - 33" is episode 1. Without `strict`
/// "03 Title" counts too.
fn leading_number(text: &str, strict: bool) -> Option<Found> {
    let bytes = text.as_bytes();
    let (first, end) = number(bytes, 0, 1, 3)?;
    let mut last = None;
    let mut end = end;
    if bytes.get(end) == Some(&b'-')
        && let Some((value, next)) = number(bytes, end + 1, 1, 3)
        // "9-1-1"
        && bytes.get(next) != Some(&b'-')
    {
        // "1-05" is season and episode for some, a range for others.
        if next - end - 1 != end {
            return Some(Found::Unsure);
        }
        last = Some(value);
        end = next;
    }
    let end = version(bytes, end);
    let clear = {
        let next = skip(bytes, end, b" ._");
        let dot = bytes.get(end) == Some(&b'.') && bytes.get(end + 1) == Some(&b' ');
        next >= bytes.len()
            || dot
            || (bytes[next] == b'-' && !bytes.get(next + 1).is_some_and(u8::is_ascii_digit))
    };
    if is_decimal(bytes, end) {
        return Some(Found::Unsure);
    }
    let ends = closes(bytes, end) || bytes.get(end) == Some(&b'-');
    (ends && (clear || !strict)).then(|| plain(0, first, last))
}

/// "Clannad After Story 11" with a release group or in a season folder.
fn trailing_number(text: &str, show_key: &str, min: usize) -> Found {
    let name = title(text);
    let bytes = name.as_bytes();
    let mut end = name.len();
    if end > 2 && bytes[end - 1].is_ascii_digit() && matches!(bytes[end - 2], b'v' | b'V') {
        end -= 2;
    }
    let digits = bytes[..end]
        .iter()
        .rev()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    let start = end - digits;
    let max = if min == 1 { 3 } else { 4 };
    if !(min..=max).contains(&digits)
        || start == 0
        || !b" ._".contains(&bytes[start - 1])
        || title_key(&name) == show_key
    {
        return Found::Nothing;
    }
    let Some((value, _)) = number(bytes, start, digits, digits) else {
        return Found::Nothing;
    };
    if digits == 4 && (1900..2100).contains(&value) {
        return Found::Nothing;
    }
    // "12.5" is a recap, not episode 5.
    if bytes[start - 1] == b'.' && start > 1 && bytes[start - 2].is_ascii_digit() {
        return Found::Unsure;
    }
    // Find the number again in the original text, from the end.
    match text.rfind(&name[start..end]) {
        Some(at) => plain(at, value, None),
        None => Found::Nothing,
    }
}

/// The part of `text` behind the name of the show folder, when a number
/// follows.
fn after_show_name<'a>(text: &'a str, show_key: &str) -> Option<&'a str> {
    if show_key.is_empty() {
        return None;
    }
    let mut key = show_key.chars();
    let mut end = 0;
    for (at, character) in text.char_indices() {
        if key.as_str().is_empty() {
            break;
        }
        for lower in character.to_lowercase().filter(|c| c.is_alphanumeric()) {
            if key.next() != Some(lower) {
                return None;
            }
        }
        end = at + character.len_utf8();
    }
    let next = skip(text.as_bytes(), end, b" ._-");
    if !key.as_str().is_empty() || next == end {
        return None;
    }
    let (_, digits) = number(text.as_bytes(), next, 1, 3)?;
    let digits = version(text.as_bytes(), digits);
    (closes(text.as_bytes(), digits) || text.as_bytes().get(digits) == Some(&b'-'))
        .then(|| &text[next..])
}

struct SeasonToken {
    start: usize,
    end: usize,
    /// `None` for a range such as "S01-S05".
    season: Option<u32>,
    /// "Season 3", not "S3".
    word: bool,
}

/// "S01", "Season 2", "2nd Season", "3. sezona" without an episode, starting
/// at `from` or later.
fn season_token(text: &str, from: usize) -> Option<SeasonToken> {
    let bytes = text.as_bytes();
    boundaries(text).filter(|&at| at >= from).find_map(|at| {
        let short = letter_number(bytes, at, b's', 2);
        let word = short.is_none();
        let (season, end) = short.or_else(|| either_number(text, at, SEASON_WORDS, 4))?;
        // Four digits only for seasons named by year.
        if season > 999 && !(1900..2100).contains(&season) {
            return None;
        }
        if !closes(bytes, end) && bytes.get(end) != Some(&b'-') {
            return None;
        }
        let dash = skip(bytes, end, b" ._");
        let range = bytes.get(dash) == Some(&b'-') && {
            let next = skip(bytes, dash + 1, b" ._");
            letter_number(bytes, next, b's', 2)
                .or_else(|| either_number(text, next, SEASON_WORDS, 2))
                .is_some()
                || (next == dash + 1
                    && number(bytes, next, 1, 2).is_some_and(|(_, end)| closes(bytes, end)))
        };
        Some(SeasonToken {
            start: at,
            end,
            season: (!range).then_some(season),
            word,
        })
    })
}

/// "Open Season 3 (2010)" and "Series 7 The Contenders (2001)".
fn is_numbered_movie(text: &str, token: &SeasonToken) -> bool {
    let (before, year) = split_year(text);
    let digits = text[token.start..token.end]
        .bytes()
        .filter(u8::is_ascii_digit)
        .count();
    token.word
        && digits == 1
        && year.is_some()
        && if token.start == 0 {
            before.len() > token.end && title(&before[token.end..]).chars().any(char::is_alphabetic)
        } else {
            before.len() >= token.end && title(&before[token.end..]).is_empty()
        }
}

/// "Jujutsu Kaisen S2", "Mob Psycho 100 2nd Season"
fn split_trailing_season(name: &str) -> (String, Option<u32>) {
    let mut from = 1;
    while let Some(token) = season_token(name, from) {
        if token.end == name.len() {
            return (clean(&name[..token.start]), token.season);
        }
        from = token.start + 1;
    }
    (name.to_owned(), None)
}

// ----------------------------------------------------------- title and year

struct Year {
    value: u16,
    brackets: bool,
    range: bool,
}

fn plain_year(text: &str, at: usize) -> Option<u16> {
    let (year, _) = number(text.as_bytes(), at, 4, 4)?;
    // Later numbers are titles: "Blade Runner 2049", "Space 2063".
    (1900..2040).contains(&year).then_some(year as u16)
}

/// Text before the year. In brackets first, else the last year that is not the
/// first word: "Blade Runner 2049 2017", "1917 2019", "2012".
fn split_year(text: &str) -> (&str, Option<Year>) {
    let bytes = text.as_bytes();
    let mut best = None;
    for at in 0..bytes.len() {
        if !bytes[at].is_ascii_digit() || (at > 0 && bytes[at - 1].is_ascii_digit()) {
            continue;
        }
        let Some(value) = plain_year(text, at) else {
            continue;
        };
        let end = at + 4;
        let open = at > 0 && b"([".contains(&bytes[at - 1]);
        // (2003), (2003-2009), (2003-), (2003 - 2009)
        let mut close = skip(bytes, end, b" ");
        let mut range = false;
        if bytes.get(close) == Some(&b'-') {
            range = true;
            close = skip(bytes, close + 1, b" ");
            close = number(bytes, close, 4, 4).map_or(close, |(_, end)| end);
            close = skip(bytes, close, b" ");
        }
        let brackets = open && bytes.get(close).is_some_and(|byte| b")]".contains(byte));
        let free =
            (at == 0 || !is_word(bytes[at - 1])) && !bytes.get(end).copied().is_some_and(is_word);
        if !brackets && !free {
            continue;
        }
        let start = if brackets { at - 1 } else { at };
        let better = best
            .as_ref()
            .is_none_or(|(_, year): &(usize, Year)| brackets || !year.brackets);
        if better && !clean(&text[..start]).is_empty() {
            let year = Year {
                value,
                brackets,
                range: range && brackets,
            };
            best = Some((start, year));
        }
    }
    match best {
        Some((start, year)) => (&text[..start], Some(year)),
        None => (text, None),
    }
}

/// Title text without quality words, notes and separators.
fn title(text: &str) -> String {
    let mut name = clean(cut_tags(text));
    // "Movie (sinkronizirano)", "Show (Dub)"
    while let Some(start) = name.rfind('(') {
        let note = name[start + 1..].trim_end_matches(')');
        // "Movie (1)" is a second download.
        let copy = note.len() == 1 && note.as_bytes()[0].is_ascii_digit();
        if start == 0 || name[start..].contains(") ") || !(copy || is_language_note(note)) {
            break;
        }
        name = clean(&name[..start]);
    }
    if let Some(at) = name.rfind(' ')
        && word_number(&name, at + 1, &["cd", "disc", "disk", "dvd"], 1)
            .is_some_and(|(_, end)| end == name.len())
    {
        name = clean(&name[..at]);
    }
    name
}

fn is_language_note(note: &str) -> bool {
    const NOTES: &[&str] = &[
        "dub",
        "sub",
        "dubbed",
        "subbed",
        "eng dub",
        "eng sub",
        "english dub",
        "english sub",
        "uncensored",
        "sinkronizirano",
        "sinhronizirano",
        "sinhronizovano",
        "sinkro",
        "titlovano",
        "hrvatski",
        "hrv",
        "hr",
        "hr sub",
        "hr titl",
        "deutsch",
        "german",
        "vf",
        "vostfr",
        "vost",
        "castellano",
        "latino",
        "ita",
        "eng",
    ];
    contains_ci(NOTES, note.trim())
}

/// The text before the first quality word, never cutting the first word.
fn cut_tags(text: &str) -> &str {
    let mut end = text.len();
    let mut first = true;
    let mut at = 0;
    for token in text.split([' ', '.', '_']) {
        let word = token.trim_matches(['(', ')', '[', ']', '-', ',']);
        if !first && (hard_tag(word) || word.split('-').next().is_some_and(hard_tag)) {
            end = at;
            break;
        }
        // Tokens such as "Blu-Ray" are checked whole above.
        first &= !word.chars().any(char::is_alphanumeric);
        at += token.len() + 1;
    }
    let mut text = text[..end].trim_end_matches([' ', '.', '_', '-', '(', '[']);
    // Words like WEB, OPEN or LIMITED are also title words ("Charlotte's
    // Web"), so they go only in capitals at the end of a normal title.
    while let Some(at) = text.rfind([' ', '.', '_']) {
        let (rest, word) = (&text[..at], &text[at + 1..]);
        let shouted = soft_tag(word)
            && !word.chars().any(char::is_lowercase)
            && rest.chars().any(char::is_lowercase);
        let edition = is_edition(word).then(|| edition_start(rest)).flatten();
        match edition {
            Some(start) => text = &rest[..start],
            None if shouted => text = rest,
            None => break,
        }
        text = text.trim_end_matches([' ', '.', '_', '-', '(', '[']);
    }
    text
}

fn is_edition(word: &str) -> bool {
    contains_ci(&["cut", "edition", "remastered", "unrated", "uncut"], word)
}

/// Where the edition words before "Cut" or "Edition" begin, or the end of
/// `rest` for words that stand alone. `None` keeps the word in the title.
fn edition_start(rest: &str) -> Option<usize> {
    const BEFORE: &[&str] = &[
        "directors",
        "director's",
        "director’s",
        "extended",
        "theatrical",
        "special",
        "collectors",
        "collector's",
        "anniversary",
        "ultimate",
        "unrated",
        "criterion",
    ];
    let at = rest.rfind([' ', '.', '_'])?;
    contains_ci(BEFORE, &rest[at + 1..]).then_some(at)
}

/// Words that never occur in titles.
fn hard_tag(word: &str) -> bool {
    const TAGS: &[&str] = &[
        "4k",
        "8k",
        "uhd",
        "hdr",
        "hdr10",
        "hdr10+",
        "dovi",
        "10bit",
        "8bit",
        "hi10p",
        "bluray",
        "blu-ray",
        "bdrip",
        "brrip",
        "bdremux",
        "remux",
        "webdl",
        "webrip",
        "web-dl",
        "web-rip",
        "hdtv",
        "dvdrip",
        "dvd5",
        "dvd9",
        "hdcam",
        "hdts",
        "telesync",
        "x264",
        "x265",
        "h264",
        "h265",
        "hevc",
        "avc",
        "av1",
        "vp9",
        "xvid",
        "divx",
        "ac3",
        "eac3",
        "truehd",
        "atmos",
        "mp3",
        "repack",
        "rerip",
        "amzn",
        "dsnp",
        "atvp",
        "hmax",
        "hdrip",
        "vostfr",
        "truefrench",
        "subfrench",
        "sinkronizirano",
        "sinhronizirano",
        "sinhronizovano",
        "titlovano",
        "hrsub",
    ];
    // "AAC2.0", "DTS-HD", "DDP5.1", "FLAC"
    const AUDIO: &[&str] = &["aac", "dts", "ddp", "dd", "flac"];
    if contains_ci(TAGS, word) {
        return true;
    }
    let bytes = word.as_bytes();
    if let Some((_, end)) = number(bytes, 0, 3, 4)
        && matches!(bytes.get(end), Some(b'p' | b'i' | b'P' | b'I'))
        && end + 1 == word.len()
    {
        return true;
    }
    AUDIO.iter().any(|audio| {
        starts_with_ci(word, 0, audio)
            && match bytes.get(audio.len()) {
                // "Dr. DD" is no codec without its channels.
                None => *audio != "dd",
                Some(next) => next.is_ascii_digit() || *next == b'-',
            }
    })
}

fn soft_tag(word: &str) -> bool {
    const TAGS: &[&str] = &[
        "web",
        "hd",
        "sd",
        "bd",
        "dv",
        "sdr",
        "nf",
        "cr",
        "hulu",
        "multi",
        "dual",
        "dl",
        "cam",
        "ts",
        "limited",
        "internal",
        "proper",
        "complete",
        "dubbed",
        "subbed",
        "extended",
        "uncut",
        "unrated",
        "remastered",
        "imax",
        "german",
        "french",
        "croatian",
        "italian",
        "spanish",
        "ita",
        "eng",
        "castellano",
        "latino",
        "dvd",
        "batch",
        "criterion",
        "opus",
        "open matte",
    ];
    contains_ci(TAGS, word)
}

fn clean(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(['[', '{']) {
        let close = if rest.as_bytes()[start] == b'[' {
            ']'
        } else {
            '}'
        };
        let Some(length) = rest[start..].find(close) else {
            break;
        };
        plain.push_str(&rest[..start]);
        plain.push(' ');
        rest = &rest[start + length + 1..];
    }
    plain.push_str(rest);

    let dots = !plain.trim().contains(' ') || plain.matches('.').count() > 2;
    let mut words: Vec<String> = Vec::new();
    // Single letters in a row are an abbreviation: S.W.A.T, S.H.I.E.L.D.
    let mut letters: Vec<String> = Vec::new();
    let flush = |letters: &mut Vec<String>, words: &mut Vec<String>| {
        if letters.len() > 2 {
            words.push(letters.join("."));
        } else {
            words.append(letters);
        }
        letters.clear();
    };
    let is_separator = |c: char| c == '_' || c.is_whitespace() || (dots && c == '.');
    for word in plain.split(is_separator).filter(|word| !word.is_empty()) {
        let mut characters = word.chars();
        let single =
            characters.next().is_some_and(char::is_alphabetic) && characters.next().is_none();
        if single && dots {
            letters.push(word.to_owned());
            continue;
        }
        flush(&mut letters, &mut words);
        words.push(word.to_owned());
    }
    flush(&mut letters, &mut words);

    let name = words.join(" ");
    let edge = [' ', '-', '.', ',', '(', '['];
    let mut name = name.trim_matches(edge);
    while name.ends_with(')') && name.matches('(').count() < name.matches(')').count() {
        name = name[..name.len() - 1].trim_end_matches(edge);
    }
    name.to_owned()
}

// ------------------------------------------------------------ preparation

/// Composed letters, plain dashes, brackets and spaces, no invisible
/// characters. Long names are cut.
fn tidy(name: &str) -> String {
    let text: String = name
        .chars()
        .take(MAX_NAME)
        .nfc()
        .filter_map(|character| match character {
            '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{ff0d}' => Some('-'),
            '【' | '［' => Some('['),
            '】' | '］' => Some(']'),
            '（' => Some('('),
            '）' => Some(')'),
            '０'..='９' => char::from_digit(character as u32 - '０' as u32, 10),
            '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2069}'
            | '\u{feff}'
            | '\u{ad}' => None,
            _ if character.is_whitespace() => Some(' '),
            _ if character.is_control() => None,
            _ => Some(character),
        })
        .collect();
    text.trim().to_owned()
}

/// Leading "[Group]", also several.
fn strip_group(text: &str) -> (&str, bool) {
    let mut rest = text.trim_start_matches([' ', '_']);
    let mut found = false;
    while rest.starts_with('[')
        && let Some(end) = rest.find(']')
    {
        rest = rest[end + 1..].trim_start_matches([' ', '_']);
        found = true;
    }
    // "[ www.site.org ] - Title", but not "[Group] - 08".
    if found
        && let Some(title) = rest.strip_prefix("- ")
        && !title.starts_with(|c: char| c.is_ascii_digit())
    {
        rest = title;
    }
    (rest, found)
}

/// "[Group][Title][08][1080P]" as "Title [08][1080P]".
fn all_brackets(text: &str) -> Option<String> {
    let inner = text.trim().strip_prefix('[')?.strip_suffix(']')?;
    let parts: Vec<&str> = inner.split("][").collect();
    if parts.len() < 3 || parts.iter().any(|part| part.contains(['[', ']'])) {
        return None;
    }
    Some(format!("{} [{}]", parts[1], parts[2..].join("][")))
}

/// "www.site.org - Title"
fn strip_site(text: &str) -> &str {
    if !starts_with_ci(text, 0, "www.") {
        return text;
    }
    let mut labels = text[4..].splitn(3, ['.', ' ']);
    let (Some(site), Some(end), Some(rest)) = (labels.next(), labels.next(), labels.next()) else {
        return text;
    };
    if site.is_empty() || !(2..=5).contains(&end.len()) {
        return text;
    }
    rest.trim_start_matches([' ', '-', '.', '_'])
}

/// Removes picture sizes and brackets with technical notes, which would look
/// like episode numbers, and joins "H.264".
fn drop_technical(text: &str) -> String {
    const NOTES: &[&str] = &[
        "bluray", "blu-ray", "flac", "hevc", "x264", "x265", "h264", "h265", "web", "bd", "bdrip",
        "dvd", "dvdrip", "aac", "av1",
    ];
    let bytes = text.as_bytes();
    let filler = if text.contains(' ') { ' ' } else { '.' };
    let mut result = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(character) = text[at..].chars().next() {
        let boundary = at == 0 || !is_word(bytes[at - 1]);
        if boundary && character.is_ascii_digit() {
            // 1920x1080
            if let Some((_, middle)) = number(bytes, at, 3, 4)
                && matches!(bytes.get(middle), Some(b'x' | b'X'))
                && let Some((_, end)) = number(bytes, middle + 1, 3, 4)
            {
                result.push(filler);
                at = end;
                continue;
            }
        } else if boundary && matches!(character, 'x' | 'X' | 'h' | 'H') {
            // H.264, x 265
            let next = at + 1 + usize::from(matches!(bytes.get(at + 1), Some(b' ' | b'.')));
            if let Some((codec @ (264 | 265), end)) = number(bytes, next, 3, 3)
                && !bytes.get(end).copied().is_some_and(is_word)
            {
                result.push_str(if codec == 264 { "x264" } else { "x265" });
                at = end;
                continue;
            }
        } else if character == '('
            && let Some(length) = text[at..].find(')')
        {
            let note = &text[at + 1..at + length];
            let technical = note
                .split([' ', '_', ',', '.', '-'])
                .any(|word| hard_tag(word) || contains_ci(NOTES, word))
                || contains_ci(&["blu-ray"], note);
            if technical && split_year(&format!("x {note}")).1.is_none() {
                result.push(filler);
                at += length + 1;
                continue;
            }
        }
        result.push(character);
        at += character.len_utf8();
    }
    result
}

/// Ids in a name, the position of the first one, and the name without them.
fn take_ids(text: &str) -> (Ids, usize, String) {
    let bytes = text.as_bytes();
    let filler = if text.contains(' ') { ' ' } else { '.' };
    let mut ids = Ids::default();
    let mut first = text.len();
    let mut result = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(character) = text[at..].chars().next() {
        if (at == 0 || !is_word(bytes[at - 1]) || bytes[at - 1] == b'_')
            && let Some(end) = id_at(text, at, &mut ids)
        {
            first = first.min(at);
            if result.ends_with(['[', '{', '(']) {
                result.pop();
            }
            result.push(filler);
            at = end + usize::from(bytes.get(end).is_some_and(|byte| b"]})".contains(byte)));
            continue;
        }
        result.push(character);
        at += character.len_utf8();
    }
    (ids, first, result)
}

fn id_at(text: &str, at: usize, ids: &mut Ids) -> Option<usize> {
    let bytes = text.as_bytes();
    if let Some((id, end)) = imdb_at(bytes, at) {
        ids.imdb.get_or_insert(id);
        return Some(end);
    }
    let space = ["imdb", "tmdb", "tvdb"]
        .into_iter()
        .find(|space| starts_with_ci(text, at, space))?;
    let mut next = at + 4;
    if starts_with_ci(text, next, "id") {
        next += 2;
    }
    if !bytes.get(next).is_some_and(|byte| b"-=:".contains(byte)) {
        return None;
    }
    next += 1;
    if space == "imdb" {
        let (id, end) = imdb_at(bytes, next)?;
        ids.imdb.get_or_insert(id);
        return Some(end);
    }
    let (value, end) = number(bytes, next, 1, 9)?;
    if value > 0 {
        let slot = if space == "tmdb" {
            &mut ids.tmdb
        } else {
            &mut ids.tvdb
        };
        slot.get_or_insert(value);
    }
    Some(end)
}

/// `tt` with 7 to 9 digits.
pub(crate) fn imdb_at(bytes: &[u8], at: usize) -> Option<(String, usize)> {
    if !matches!(bytes.get(at..at + 2), Some([b't' | b'T', b't' | b'T'])) {
        return None;
    }
    let (value, end) = number(bytes, at + 2, 7, 9)?;
    let digits = std::str::from_utf8(&bytes[at + 2..end]).ok()?;
    (value > 0).then(|| (format!("tt{digits}"), end))
}

// ---------------------------------------------------------------- scanning

/// A letter or digit. Everything that is not ASCII counts as a letter.
fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte >= 0x80
}

/// Positions where a mark can start.
fn boundaries(text: &str) -> impl Iterator<Item = usize> + '_ {
    let bytes = text.as_bytes();
    (0..bytes.len())
        .filter(move |&at| at == 0 || b" ._-[]()+,".contains(&bytes[at - 1]))
        .filter(move |&at| text.is_char_boundary(at))
}

fn skip(bytes: &[u8], mut at: usize, set: &[u8]) -> usize {
    while bytes.get(at).is_some_and(|byte| set.contains(byte)) {
        at += 1;
    }
    at
}

/// Between `min` and `max` digits, not followed by another one.
pub(crate) fn number(bytes: &[u8], at: usize, min: usize, max: usize) -> Option<(u32, usize)> {
    let digits = bytes
        .get(at..)?
        .iter()
        .take(max + 1)
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if !(min..=max).contains(&digits) {
        return None;
    }
    let value = bytes[at..at + digits]
        .iter()
        .fold(0u32, |value, byte| value * 10 + u32::from(byte - b'0'));
    Some((value, at + digits))
}

/// A letter directly followed by a number: "S01", "E02".
fn letter_number(bytes: &[u8], at: usize, letter: u8, max: usize) -> Option<(u32, usize)> {
    bytes
        .get(at)
        .filter(|byte| byte.to_ascii_lowercase() == letter)?;
    number(bytes, at + 1, 1, max)
}

/// "Season 1", "Episode-04", "Ep. 5"
fn word_number(text: &str, at: usize, words: &[&str], max: usize) -> Option<(u32, usize)> {
    let bytes = text.as_bytes();
    words
        .iter()
        .filter(|word| starts_with_ci(text, at, word))
        .find_map(|word| {
            let end = at + word.len();
            let mut next = skip(bytes, end, b" ._#:");
            // A dash between spaces is a mark of its own: "Monogatari Series - 05".
            if next == end && bytes.get(end) == Some(&b'-') {
                next += 1;
            }
            number(bytes, next, 1, max)
        })
}

/// "2nd Season", "3. sezona", "1ère saison", "2ª Temporada"
fn number_word(text: &str, at: usize, words: &[&str], max: usize) -> Option<(u32, usize)> {
    const ORDINALS: &[&str] = &[
        "st", "nd", "rd", "th", "ère", "ere", "ème", "eme", "ª", "º", "°", "e", "a", "",
    ];
    let bytes = text.as_bytes();
    let (value, end) = number(bytes, at, 1, max)?;
    ORDINALS
        .iter()
        .filter(|ordinal| starts_with_ci(text, end, ordinal))
        .find_map(|ordinal| {
            let next = skip(bytes, end + ordinal.len(), b" ._");
            words
                .iter()
                .filter(|word| starts_with_ci(text, next, word))
                .map(|word| next + word.len())
                .find(|&end| {
                    // "1 Episode 05" is not episode 1.
                    let digit = skip(bytes, end, b" ._");
                    !bytes.get(end).copied().is_some_and(is_word)
                        && !bytes.get(digit).is_some_and(u8::is_ascii_digit)
                })
                .map(|end| (value, end))
        })
}

fn either_number(text: &str, at: usize, words: &[&str], max: usize) -> Option<(u32, usize)> {
    word_number(text, at, words, max).or_else(|| number_word(text, at, words, max.min(3)))
}

/// Position after "v2".
fn version(bytes: &[u8], at: usize) -> usize {
    match bytes.get(at) {
        Some(b'v' | b'V') => number(bytes, at + 1, 1, 1).map_or(at, |(_, end)| end),
        _ => at,
    }
}

fn closes(bytes: &[u8], at: usize) -> bool {
    bytes.get(at).is_none_or(|byte| b" ._[]()".contains(byte))
}

/// ".5" as in "Show - 12.5 [1080p]"
fn is_decimal(bytes: &[u8], at: usize) -> bool {
    bytes.get(at) == Some(&b'.')
        && number(bytes, at + 1, 1, 1).is_some_and(|(_, end)| closes(bytes, end))
}

/// `word` must be lower case.
fn starts_with_ci(text: &str, at: usize, word: &str) -> bool {
    let Some(rest) = text.get(at..) else {
        return false;
    };
    // Same length in bytes, so that callers can add `word.len()`.
    rest.get(..word.len())
        .is_some_and(|start| equals_ci(start, word))
}

fn equals_ci(text: &str, word: &str) -> bool {
    text.eq_ignore_ascii_case(word)
        || (!word.is_ascii() && text.chars().flat_map(char::to_lowercase).eq(word.chars()))
}

pub(crate) fn contains_ci(words: &[&str], text: &str) -> bool {
    words.iter().any(|word| equals_ci(text, word))
}
