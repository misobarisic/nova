//! What the user corrected by hand: picked titles, ignored files and undone
//! matches. A rescan never changes any of it.
//!
//! Choices are kept by file id and group id. A print of the file lets them
//! follow when it is moved or renamed; only files that could be the moved one
//! are ever read.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    io::{self, Read, Seek, SeekFrom},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    decide::{EpisodeList, fit},
    parse::{Kind, Parsed, Span, show_dir, title_key},
    types::{EpisodeRef, Link, LocalFile, TitleRef, hash_id, hex},
};

const PART: u64 = 64 * 1024;
/// Files of a group whose prints are saved, so that the choice survives a
/// renamed folder even when some of them are deleted.
const GROUP_PRINTS: usize = 3;

/// Size and hash of the first and last 64 KiB. Not proof against someone who
/// builds a collision, only against mixing up two videos.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Print {
    pub size: u64,
    pub hash: String,
}

impl Print {
    pub fn read(file: &mut (impl Read + Seek)) -> io::Result<Self> {
        let size = file.seek(SeekFrom::End(0))?;
        let mut hash = Sha256::new();
        hash.update(size.to_le_bytes());
        let mut buffer = vec![0; PART as usize];
        let mut add = |from: u64, length: u64| {
            let buffer = &mut buffer[..length as usize];
            file.seek(SeekFrom::Start(from))?;
            file.read_exact(buffer)?;
            hash.update(&*buffer);
            io::Result::Ok(())
        };
        add(0, size.min(PART))?;
        // Small files: the rest that the first part did not cover.
        let rest = size.saturating_sub(PART).min(PART);
        if rest > 0 {
            add(size - rest, rest)?;
        }
        Ok(Self {
            size,
            hash: hex(&hash.finalize()[..16]),
        })
    }
}

/// Files that share one choice: same show folder, title and year. The folder
/// alone is not enough, because "Downloads" holds many shows.
pub fn group_id(folder_id: &str, file: &LocalFile) -> String {
    let parsed = &file.parsed;
    hash_id(&[
        folder_id.as_bytes(),
        show_dir(&file.rel, parsed.kind).as_bytes(),
        title_key(&parsed.title).as_bytes(),
        parsed.year.unwrap_or(0).to_string().as_bytes(),
        &[u8::from(parsed.kind == Kind::Movie)],
    ])
}

/// All groups of a folder with the positions of their files.
pub fn groups(folder_id: &str, files: &[LocalFile]) -> BTreeMap<String, Vec<usize>> {
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (at, file) in files.iter().enumerate() {
        groups
            .entry(group_id(folder_id, file))
            .or_default()
            .push(at);
    }
    groups
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Pick {
    /// One file is these episodes, or this movie.
    Episode {
        to: EpisodeRef,
    },
    /// All files of the group belong to this title, numbers from their names.
    Title {
        title: TitleRef,
        /// For names with running numbers that start again in every season.
        #[serde(default)]
        season: Option<u32>,
    },
    Ignore,
    /// Back to automatic matching.
    #[default]
    #[serde(other)]
    None,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choice {
    pub pick: Pick,
    /// Titles that must not be attached again.
    pub wrong: Vec<TitleRef>,
    pub prints: Vec<Print>,
}

impl Choice {
    fn is_empty(&self) -> bool {
        self.pick == Pick::None && self.wrong.is_empty()
    }

    fn add_wrong(&mut self, title: &TitleRef) {
        if !self.wrong.iter().any(|known| known.is_same(title)) {
            self.wrong.push(title.clone());
        }
    }
}

/// What to do with one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict<'a> {
    Episode(&'a EpisodeRef),
    /// Find the episode with [`fit_picked`].
    Title {
        title: &'a TitleRef,
        season: Option<u32>,
    },
    Ignored,
    /// Match by the rules, but never to one of these titles.
    Automatic {
        wrong: Vec<TitleRef>,
    },
}

/// Stored under [`crate::CHOICES_KEY`], for all folders of the device.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choices {
    pub files: BTreeMap<String, Choice>,
    pub groups: BTreeMap<String, Choice>,
}

impl Choices {
    /// The choice for the file goes before the one for its group.
    pub fn find(&self, file_id: &str, group_id: &str) -> Verdict<'_> {
        let own = self.files.get(file_id);
        let group = self.groups.get(group_id);
        match own.map(|choice| &choice.pick) {
            Some(Pick::Episode { to }) => return Verdict::Episode(to),
            Some(Pick::Title { title, season }) => {
                return Verdict::Title {
                    title,
                    season: *season,
                };
            }
            Some(Pick::Ignore) => return Verdict::Ignored,
            Some(Pick::None) | None => {}
        }
        let own_wrong = own.map_or(&[][..], |choice| &choice.wrong);
        match group.map(|choice| &choice.pick) {
            Some(Pick::Title { title, season })
                if !own_wrong.iter().any(|wrong| wrong.is_same(title)) =>
            {
                return Verdict::Title {
                    title,
                    season: *season,
                };
            }
            Some(Pick::Ignore) => return Verdict::Ignored,
            _ => {}
        }
        let mut wrong = own_wrong.to_vec();
        for title in group.into_iter().flat_map(|choice| &choice.wrong) {
            if !wrong.iter().any(|known| known.is_same(title)) {
                wrong.push(title.clone());
            }
        }
        Verdict::Automatic { wrong }
    }

    /// The user picked something for one file. `print` may be missing when
    /// the file cannot be read; the choice then does not follow a move.
    pub fn pick_file(&mut self, file_id: &str, pick: Pick, print: Option<Print>) {
        let choice = self.files.entry(file_id.to_owned()).or_default();
        choose(choice, pick);
        if let Some(print) = print {
            choice.prints = vec![print];
        }
    }

    /// "Use for all files in this folder". Earlier picks for single files of
    /// the group stay; `prints` are those of a few of its files.
    pub fn pick_group(&mut self, group_id: &str, pick: Pick, prints: Vec<Print>) {
        let choice = self.groups.entry(group_id.to_owned()).or_default();
        choose(choice, pick);
        if !prints.is_empty() {
            choice.prints = prints;
            choice.prints.truncate(GROUP_PRINTS);
        }
    }

    /// "Undo match" for one file: back to automatic matching, but not to
    /// `title` again. Works for automatic matches and for the user's own.
    pub fn undo_file(&mut self, file_id: &str, title: &TitleRef, print: Option<Print>) {
        let choice = self.files.entry(file_id.to_owned()).or_default();
        choice.pick = Pick::None;
        choice.add_wrong(title);
        if let Some(print) = print {
            choice.prints = vec![print];
        }
    }

    pub fn undo_group(&mut self, group_id: &str, title: &TitleRef, prints: Vec<Print>) {
        let choice = self.groups.entry(group_id.to_owned()).or_default();
        choice.pick = Pick::None;
        choice.add_wrong(title);
        if !prints.is_empty() {
            choice.prints = prints;
            choice.prints.truncate(GROUP_PRINTS);
        }
    }

    /// Takes back "Ignore" without a trace.
    pub fn stop_ignoring(&mut self, file_id: &str, group_id: &str) {
        for choice in [self.files.get_mut(file_id), self.groups.get_mut(group_id)]
            .into_iter()
            .flatten()
        {
            if choice.pick == Pick::Ignore {
                choice.pick = Pick::None;
            }
        }
        self.files.retain(|_, choice| !choice.is_empty());
        self.groups.retain(|_, choice| !choice.is_empty());
    }

    /// Moves choices to files that were moved or renamed. `indexes` are the
    /// folder ids and files of **all** folders, also those not connected now,
    /// or their files would count as gone. `read` makes the print of a file.
    /// Returns whether anything changed.
    pub fn follow_moves(
        &mut self,
        indexes: &[(&str, &[LocalFile])],
        mut read: impl FnMut(&str, &LocalFile) -> io::Result<Print>,
    ) -> bool {
        let mut present = HashSet::new();
        let mut present_groups = HashSet::new();
        for (folder, files) in indexes {
            for file in *files {
                present.insert(&file.id[..]);
                present_groups.insert(group_id(folder, file));
            }
        }
        let gone = |choices: &BTreeMap<String, Choice>, there: &dyn Fn(&str) -> bool| {
            choices
                .iter()
                .filter(|(id, choice)| !there(id) && !choice.prints.is_empty())
                .map(|(id, _)| id.clone())
                .collect::<Vec<String>>()
        };
        let gone_files = gone(&self.files, &|id| present.contains(id));
        let gone_groups = gone(&self.groups, &|id| present_groups.contains(id));
        let sizes: BTreeSet<u64> = gone_files
            .iter()
            .filter_map(|id| self.files.get(id))
            .chain(gone_groups.iter().filter_map(|id| self.groups.get(id)))
            .flat_map(|choice| &choice.prints)
            .map(|print| print.size)
            .collect();
        if sizes.is_empty() {
            return false;
        }
        // Where each print is found now: file ids and group ids.
        let mut found: HashMap<String, Vec<(String, String)>> = HashMap::new();
        for (folder, files) in indexes {
            for file in files.iter().filter(|file| sizes.contains(&file.size)) {
                if let Ok(print) = read(folder, file) {
                    found
                        .entry(print.hash)
                        .or_default()
                        .push((file.id.clone(), group_id(folder, file)));
                }
            }
        }
        let mut changed = false;
        for id in gone_files {
            let targets = places(&self.files[&id], &found, |(file, _)| file);
            changed |= move_choice(&mut self.files, &id, targets);
        }
        for id in gone_groups {
            let targets = places(&self.groups[&id], &found, |(_, group)| group);
            changed |= move_choice(&mut self.groups, &id, targets);
        }
        changed
    }
}

fn choose(choice: &mut Choice, pick: Pick) {
    // Picking a title takes back an earlier "wrong".
    let title = match &pick {
        Pick::Episode { to } => Some(&to.title),
        Pick::Title { title, .. } => Some(title),
        Pick::Ignore | Pick::None => None,
    };
    if let Some(title) = title {
        choice.wrong.retain(|wrong| !wrong.is_same(title));
    }
    choice.pick = pick;
}

fn places(
    choice: &Choice,
    found: &HashMap<String, Vec<(String, String)>>,
    id: impl Fn(&(String, String)) -> &String,
) -> BTreeSet<String> {
    choice
        .prints
        .iter()
        .filter_map(|print| found.get(&print.hash))
        .flatten()
        .map(|place| id(place).clone())
        .collect()
}

/// A choice already made at the new place is newer and stays.
fn move_choice(
    choices: &mut BTreeMap<String, Choice>,
    id: &str,
    targets: BTreeSet<String>,
) -> bool {
    if targets.is_empty() {
        return false;
    }
    let Some(choice) = choices.remove(id) else {
        return false;
    };
    for target in targets {
        choices.entry(target).or_insert_with(|| choice.clone());
    }
    true
}

/// The episode of a file under a title the user picked for its group. `None`
/// means that the episode has to be picked too.
pub fn fit_picked(
    title: &TitleRef,
    season: Option<u32>,
    parsed: &Parsed,
    list: &EpisodeList<'_>,
) -> Option<EpisodeRef> {
    let Some(season) = season else {
        return fit(title, parsed, list);
    };
    let numbers: Option<Span> = parsed.absolute.or(parsed.episodes);
    let parsed = Parsed {
        season: Some(season),
        episodes: numbers,
        absolute: None,
        date: None,
        ..parsed.clone()
    };
    fit(title, &parsed, list)
}

/// Applies the verdict to a stored row. Returns `false` when the file needs
/// automatic matching. `list` is only used for [`Verdict::Title`].
pub fn apply(verdict: &Verdict<'_>, file: &mut LocalFile, list: &EpisodeList<'_>) -> bool {
    file.link = match verdict {
        Verdict::Episode(to) => Link::User { to: (*to).clone() },
        Verdict::Title { title, season } => match fit_picked(title, *season, &file.parsed, list) {
            Some(to) => Link::User { to },
            None => Link::Suggested {
                titles: vec![(*title).clone()],
            },
        },
        Verdict::Ignored => Link::Ignored,
        Verdict::Automatic { wrong } => {
            let undone = match &file.link {
                Link::User { .. } | Link::Ignored => true,
                Link::Auto { to, .. } => wrong.iter().any(|wrong| wrong.is_same(&to.title)),
                Link::Suggested { .. } | Link::None => false,
            };
            if undone {
                file.link = Link::None;
            }
            return false;
        }
    };
    true
}

/// Resume positions of files without a title, by print, so that they survive
/// moves and single files opened from anywhere. Stored per profile.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Positions {
    /// Newest last.
    pub list: Vec<Position>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Position {
    pub print: Print,
    pub seconds: u64,
    pub duration: u64,
}

impl Positions {
    pub const MAX: usize = 500;

    pub fn get(&self, print: &Print) -> Option<&Position> {
        self.list.iter().find(|position| position.print == *print)
    }

    pub fn set(&mut self, position: Position) {
        self.remove(&position.print.clone());
        self.list.push(position);
        let extra = self.list.len().saturating_sub(Self::MAX);
        self.list.drain(..extra);
    }

    pub fn remove(&mut self, print: &Print) {
        self.list.retain(|position| position.print != *print);
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::{
        decide::Episode,
        parse::parse,
        scan::{Options, StdTree, scan_path},
        test_dir::TestDir,
        types::{Folder, FolderIndex, Place, TitleIds, Why},
    };

    fn title(id: &str) -> TitleRef {
        TitleRef {
            media_type: "series".into(),
            title_id: id.into(),
            title: id.into(),
            ..TitleRef::default()
        }
        .with_own_id()
    }

    fn file(folder: &str, rel: &str) -> LocalFile {
        LocalFile {
            id: LocalFile::file_id(folder, rel, None),
            rel: rel.into(),
            size: 10,
            parsed: parse(rel).unwrap(),
            ..LocalFile::default()
        }
    }

    fn list(count: u32) -> Vec<Episode> {
        (1..=2)
            .flat_map(|season| (1..=count).map(move |number| (season, number)))
            .map(|(season, number)| Episode {
                video_id: format!("{season}:{number}"),
                season,
                number,
                released: None,
            })
            .collect()
    }

    fn picked(id: &str) -> Pick {
        Pick::Title {
            title: title(id),
            season: None,
        }
    }

    #[test]
    fn prints_look_at_both_ends_and_the_size() {
        let read = |data: &[u8]| Print::read(&mut Cursor::new(data)).unwrap();
        let mut data = vec![7u8; 300_000];
        let first = read(&data);
        assert_eq!(first, read(&data));
        data[299_999] = 1;
        assert_ne!(first, read(&data));
        data[299_999] = 7;
        data[0] = 1;
        assert_ne!(first, read(&data));
        data[0] = 7;
        // The middle is not read.
        data[150_000] = 1;
        assert_eq!(first, read(&data));
        data.push(7);
        assert_ne!(first, read(&data));
        // Small files are read whole.
        for size in [0usize, 1, 65_536, 65_537, 100_000, 131_072] {
            let mut data = vec![7u8; size];
            let print = read(&data);
            assert_eq!(print.size, size as u64);
            if size > 0 {
                data[size / 2] = 1;
                assert_ne!(print, read(&data), "{size}");
            }
        }
    }

    #[test]
    fn groups_keep_shows_in_one_folder_apart() {
        let group = |rel: &str| group_id("f", &file("f", rel));
        assert_eq!(
            group("Dark/Season 1/Dark S01E01.mkv"),
            group("Dark/Season 2/02 - Title.mkv")
        );
        assert_ne!(
            group("Downloads/Dark.S01E01.mkv"),
            group("Downloads/Friends.S01E01.mkv")
        );
        assert_eq!(
            group("Downloads/Dark.S01E01.mkv"),
            group("Downloads/dark.s01e02.720p.mkv")
        );
        assert_ne!(
            group("Movies/Halloween (1978).mkv"),
            group("Movies/Halloween (2018).mkv")
        );
        assert_ne!(group("Fargo (1996).mkv"), group("Fargo.S01E01.mkv"));
        assert_ne!(
            group_id("f", &file("f", "Dark.S01E01.mkv")),
            group_id("g", &file("g", "Dark.S01E01.mkv"))
        );
        let files = [
            file("f", "Dark/Season 1/Dark S01E01.mkv"),
            file("f", "Fargo (1996).mkv"),
            file("f", "Dark/Season 1/Dark S01E02.mkv"),
        ];
        let mut sizes: Vec<usize> = groups("f", &files).values().map(Vec::len).collect();
        sizes.sort_unstable();
        assert_eq!(sizes, [1, 2]);
    }

    #[test]
    fn file_before_group_before_rules() {
        let mut choices = Choices::default();
        assert_eq!(choices.find("a", "g"), Verdict::Automatic { wrong: vec![] });
        choices.pick_group("g", picked("tt1"), vec![]);
        choices.pick_file("a", picked("tt2"), None);
        let id = |verdict: Verdict<'_>| match verdict {
            Verdict::Title { title, .. } => title.title_id.clone(),
            other => format!("{other:?}"),
        };
        assert_eq!(id(choices.find("a", "g")), "tt2");
        assert_eq!(id(choices.find("b", "g")), "tt1");
        choices.pick_group("g", Pick::Ignore, vec![]);
        assert_eq!(id(choices.find("a", "g")), "tt2");
        assert_eq!(choices.find("b", "g"), Verdict::Ignored);
        choices.stop_ignoring("b", "g");
        assert_eq!(choices.find("b", "g"), Verdict::Automatic { wrong: vec![] });
        assert!(choices.groups.is_empty());
    }

    #[test]
    fn undo_remembers_the_wrong_title() {
        let mut choices = Choices::default();
        choices.pick_group("g", picked("tt1"), vec![]);
        // One file of the group was wrong: the others keep the choice.
        choices.undo_file("a", &title("tt1"), None);
        assert_eq!(
            choices.find("a", "g"),
            Verdict::Automatic {
                wrong: vec![title("tt1")]
            }
        );
        assert!(matches!(choices.find("b", "g"), Verdict::Title { .. }));
        // The same title with another addon's id is just as wrong.
        let mut other = title("tmdb:5");
        other.ids = TitleIds::default();
        other.ids.insert("imdb", "tt1");
        choices.undo_file("a", &other, None);
        assert_eq!(choices.files["a"].wrong.len(), 1);
        // Picking it again on purpose takes the mark back.
        choices.pick_file("a", picked("tt1"), None);
        choices.pick_file("a", Pick::None, None);
        assert_eq!(choices.files["a"].wrong, []);
        choices.undo_group("g", &title("tt1"), vec![]);
        assert_eq!(
            choices.find("b", "g"),
            Verdict::Automatic {
                wrong: vec![title("tt1")]
            }
        );
    }

    #[test]
    fn verdicts_change_the_row() {
        let mut row = file("f", "[G] Show - 05 [1080p].mkv");
        let show = title("tt1");
        let episodes = list(10);
        let episodes = EpisodeList::new(&episodes, &[]);
        let none = EpisodeList::new(&[], &[]);
        let season = |season| Verdict::Title {
            title: &show,
            season,
        };
        assert!(apply(&season(None), &mut row, &episodes));
        assert_eq!(row.link.attached().unwrap().episodes[0].video_id, "1:5");
        assert!(apply(&season(Some(2)), &mut row, &episodes));
        assert_eq!(row.link.attached().unwrap().episodes[0].video_id, "2:5");
        assert!(row.link.is_users());
        // The picked title has no such episode.
        apply(&season(Some(3)), &mut row, &episodes);
        assert_eq!(
            row.link,
            Link::Suggested {
                titles: vec![show.clone()]
            }
        );
        assert!(apply(&Verdict::Ignored, &mut row, &none));
        assert_eq!(row.link, Link::Ignored);
        assert!(!apply(
            &Verdict::Automatic { wrong: vec![] },
            &mut row,
            &none
        ));
        assert_eq!(row.link, Link::None);
        // An automatic match stays, unless it is the undone title.
        let auto = Link::Auto {
            to: fit(&show, &row.parsed, &episodes).unwrap(),
            why: Why::OnlyTitle,
        };
        row.link = auto.clone();
        apply(
            &Verdict::Automatic {
                wrong: vec![title("tt2")],
            },
            &mut row,
            &none,
        );
        assert_eq!(row.link, auto);
        apply(
            &Verdict::Automatic {
                wrong: vec![show.clone()],
            },
            &mut row,
            &none,
        );
        assert_eq!(row.link, Link::None);
    }

    #[test]
    fn choices_follow_moved_files() {
        let dir = TestDir::new();
        let folder = Folder::new(
            "Test",
            Place::Path {
                path: dir.path().into(),
            },
        );
        let scan = |old: &FolderIndex| {
            let options = Options {
                min_size: 1,
                ..Options::default()
            };
            scan_path(&folder, old, &[], options, &false.into(), &mut |_| {}).index
        };
        let print = |file: &LocalFile| {
            let path = StdTree::open_path(dir.path(), file).unwrap();
            Print::read(&mut std::fs::File::open(path)?)
        };
        dir.write("Sev/Season 1/Sev 1x01.mkv", b"first");
        dir.write("Sev/Season 1/Sev 1x02.mkv", b"other");
        dir.write("clip.mkv", b"clips");
        let index = scan(&FolderIndex::default());
        let find = |index: &FolderIndex, end: &str| {
            let file = index.files.iter().find(|file| file.rel.ends_with(end));
            file.unwrap().clone()
        };
        let (episode, clip) = (find(&index, "1x01.mkv"), find(&index, "clip.mkv"));
        let mut choices = Choices::default();
        let group = group_id(&folder.id, &episode);
        choices.pick_group(&group, picked("tt1"), vec![print(&episode).unwrap()]);
        choices.pick_file(&clip.id, Pick::Ignore, Some(print(&clip).unwrap()));

        // Nothing moved: nothing is read.
        let unread = |_: &str, _: &LocalFile| -> io::Result<Print> { panic!("read a file") };
        assert!(!choices.follow_moves(&[(&folder.id, &index.files)], unread));

        std::fs::rename(dir.path().join("Sev"), dir.path().join("Severance")).unwrap();
        std::fs::rename(dir.path().join("clip.mkv"), dir.path().join("other.mkv")).unwrap();
        let index = scan(&index);
        assert!(choices.follow_moves(&[(&folder.id, &index.files)], |_, file| print(file)));
        let (episode, clip) = (find(&index, "1x02.mkv"), find(&index, "other.mkv"));
        let group = group_id(&folder.id, &episode);
        assert!(matches!(
            choices.find(&episode.id, &group),
            Verdict::Title { .. }
        ));
        assert_eq!(choices.find(&clip.id, "x"), Verdict::Ignored);
        assert_eq!((choices.files.len(), choices.groups.len()), (1, 1));

        // Deleted for good: the choice waits, in case the file comes back.
        std::fs::remove_file(dir.path().join("other.mkv")).unwrap();
        let index = scan(&index);
        assert!(!choices.follow_moves(&[(&folder.id, &index.files)], |_, file| print(file)));
        assert_eq!(choices.files.len(), 1);
    }

    #[test]
    fn same_size_is_not_enough_and_newer_choices_stay() {
        let print = |hash: &str| Print {
            size: 10,
            hash: hash.into(),
        };
        let mut choices = Choices::default();
        choices.pick_file("gone", picked("tt1"), Some(print("x")));
        let (a, b) = (file("f", "A.S01E01.mkv"), file("f", "B.S01E01.mkv"));
        choices.pick_file(&b.id, picked("tt2"), None);
        let files = [a.clone(), b.clone()];
        assert!(!choices.follow_moves(&[("f", &files)], |_, _| Ok(print("y"))));
        assert!(choices.follow_moves(&[("f", &files)], |_, _| Ok(print("x"))));
        assert_eq!(choices.files[&a.id].pick, picked("tt1"));
        assert_eq!(choices.files[&b.id].pick, picked("tt2"));
        assert!(!choices.files.contains_key("gone"));
    }

    #[test]
    fn stored_choices_stay_readable() {
        let mut choices = Choices::default();
        choices.pick_file("a", Pick::Ignore, None);
        choices.pick_group("g", picked("tt1"), vec![]);
        choices.undo_group("h", &title("tt1"), vec![]);
        let text = serde_json::to_string(&choices).unwrap();
        assert_eq!(serde_json::from_str::<Choices>(&text).unwrap(), choices);
        let newer: Choices =
            serde_json::from_str(r#"{"files":{"a":{"pick":{"kind":"merge","x":1}}},"v":2}"#)
                .unwrap();
        assert_eq!(newer.files["a"].pick, Pick::None);
    }

    #[test]
    fn positions_keep_the_newest() {
        let mut positions = Positions::default();
        for at in 0..510u64 {
            positions.set(Position {
                print: Print {
                    size: at,
                    hash: String::new(),
                },
                seconds: at,
                duration: 0,
            });
        }
        positions.set(Position {
            print: Print {
                size: 20,
                hash: String::new(),
            },
            seconds: 1,
            duration: 0,
        });
        assert_eq!(positions.list.len(), Positions::MAX);
        let get = |size| {
            positions.get(&Print {
                size,
                hash: String::new(),
            })
        };
        assert_eq!(get(5), None);
        assert_eq!(get(20).unwrap().seconds, 1);
    }
}
