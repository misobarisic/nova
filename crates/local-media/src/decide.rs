//! Which title a file belongs to, and which episode it is.
//!
//! Pure decisions over plain data; the app does the lookups. The steps for one
//! show or movie ([`crate::choices::group_id`] puts its files together):
//!
//! 1. A user choice wins, see [`crate::choices::Choices::find`].
//! 2. [`decide`] with everything found so far. [`Decision::Wait`] means that
//!    more has to be asked first.
//! 3. [`attach`] with the episode list of the chosen title.
//!
//! Titles are compared for equality only. A near name is a suggestion, never
//! an answer.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    parse::{Kind, Parsed, title_key},
    types::{EpisodeNo, EpisodeRef, Ids, Link, MAX_SUGGESTIONS, SameIds, TitleKind, TitleRef, Why},
};

/// One title from the library or an addon.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Candidate {
    pub title: TitleRef,
    /// Other names of the same title.
    pub aliases: Vec<String>,
}

impl Candidate {
    fn kind(&self) -> TitleKind {
        TitleKind::from_media_type(&self.title.media_type)
    }

    fn has_name(&self, key: &str) -> bool {
        std::iter::once(&self.title.title)
            .chain(&self.aliases)
            .any(|name| title_key(name) == key)
    }
}

/// How far looking for candidates got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Search {
    /// Only the library or an id was asked so far.
    Open,
    /// At least one addon did not answer.
    Failed,
    /// Library and all searches answered.
    Complete,
}

/// `Attach` is `MetadataMatch::Exact` of `providers::matching`, `Choose` covers
/// `Ambiguous` and `Missing`. All numbers are positions in the candidates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Same as `candidate`, which may stand for several rows of one title.
    Attach { candidate: usize, why: Why },
    /// "Needs your choice", best suggestions first.
    Choose {
        suggestions: Vec<usize>,
        reason: Reason,
    },
    /// Not enough is known: search, or try again later ([`retry_after`]).
    Wait,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The name holds no title. Nothing is searched for these.
    NoTitle,
    /// The file lies in a season folder but has no number.
    NoNumber,
    /// Remakes, or a movie and a series of the same name.
    Several,
    /// The name is right, the year is not.
    OtherYear,
    /// No addon knows a title with exactly this name.
    NotFound,
    /// The id in the name belongs to another title than the name.
    IdDisagrees,
    /// The only match is the one the user has undone.
    Rejected,
}

/// Seconds until failed lookups are tried again; `None` = only on "Scan now".
pub fn retry_after(failures: u32) -> Option<u64> {
    match failures {
        0 => Some(0),
        1 => Some(60 * 60),
        2 => Some(24 * 60 * 60),
        _ => None,
    }
}

/// A name the file may mean, and the year that goes with it.
struct Name {
    key: String,
    year: Option<u16>,
}

fn names(parsed: &Parsed) -> Vec<Name> {
    let mut names = Vec::new();
    let mut add = |title: &str, year: Option<u16>| {
        let key = title_key(title);
        if !key.is_empty()
            && !names
                .iter()
                .any(|name: &Name| name.key == key && name.year == year)
        {
            names.push(Name { key, year });
        }
    };
    add(&parsed.title, parsed.year);
    if let (true, Some(year)) = (parsed.loose_year, parsed.year) {
        // "Wonder Woman 1984" is a title, "Halloween 2018" a title and a year.
        add(&format!("{} {year}", parsed.title), None);
    }
    if let Some(folder) = &parsed.folder_title {
        add(folder, parsed.folder_year);
    }
    names
}

/// Titles to search for, cleaned and without duplicates. Nothing else about a
/// file needs to leave the device.
pub fn search_titles(parsed: &Parsed) -> Vec<String> {
    let mut titles = Vec::new();
    if parsed.kind != Kind::Unknown {
        titles.push(parsed.title.clone());
        if let (true, Some(year)) = (parsed.loose_year, parsed.year) {
            titles.push(format!("{} {year}", parsed.title));
        }
        titles.extend(parsed.folder_title.clone());
    }
    titles.retain(|title| !title_key(title).is_empty());
    titles
}

/// Rows that are proven to be one title.
struct Group {
    rows: Vec<usize>,
    /// Two of its rows contradict each other, so it is no single title.
    broken: bool,
}

/// The same title from two addons counts once when ids prove it, else twice.
fn group_rows(candidates: &[Candidate]) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for (at, row) in candidates.iter().enumerate() {
        if row.kind() == TitleKind::Other {
            continue;
        }
        let same = |other: &usize| {
            let other = &candidates[*other];
            other.kind() == row.kind()
                && other.title.is_same(&row.title)
                && other.title.ids.same(&row.title.ids) != SameIds::No
        };
        let mut merged = Group {
            rows: vec![at],
            broken: false,
        };
        // One row can join two groups that had no id in common before.
        let (joined, rest) = groups
            .into_iter()
            .partition::<Vec<_>, _>(|group| group.rows.iter().any(same));
        groups = rest;
        for group in joined {
            merged.rows.extend(group.rows);
            merged.broken |= group.broken;
        }
        merged.rows.sort_unstable();
        merged.broken |= merged.rows.iter().any(|&a| {
            merged.rows.iter().any(|&b| {
                a < b && candidates[a].title.ids.same(&candidates[b].title.ids) == SameIds::No
            })
        });
        groups.push(merged);
    }
    groups.sort_by_key(|group| group.rows[0]);
    groups
}

/// `ids` are those of [`crate::LocalFile::title_ids`]. `wrong` are titles the
/// user has undone for this file. Put library rows first: the first row of a
/// title is the one attached.
pub fn decide(
    parsed: &Parsed,
    ids: &Ids,
    candidates: &[Candidate],
    search: Search,
    wrong: &[TitleRef],
) -> Decision {
    let names = names(parsed);
    let kind = match parsed.kind {
        Kind::Movie => TitleKind::Movie,
        Kind::Episode | Kind::Unknown => TitleKind::Series,
    };
    let ids = ids.to_title_ids(kind);
    let is_wrong = |rows: &[usize]| {
        rows.iter().any(|&row| {
            wrong
                .iter()
                .any(|wrong| wrong.is_same(&candidates[row].title))
        })
    };
    let choose = |reason| Decision::Choose {
        suggestions: suggest(&names, kind, candidates, wrong),
        reason,
    };
    if parsed.kind == Kind::Unknown {
        return choose(if names.is_empty() {
            Reason::NoTitle
        } else {
            Reason::NoNumber
        });
    }
    if names.is_empty() && ids.0.is_empty() {
        return choose(Reason::NoTitle);
    }

    let groups = group_rows(candidates);
    let has_name = |group: &Group, name: &Name| {
        group
            .rows
            .iter()
            .any(|&row| candidates[row].has_name(&name.key))
    };
    // The year is confirmed when any of the rows says the same.
    let has_year = |group: &Group, name: &Name| {
        name.year.is_none()
            || group
                .rows
                .iter()
                .any(|&row| candidates[row].title.year == name.year)
    };
    let of_kind = |group: &&Group| candidates[group.rows[0]].kind() == kind;
    let same_ids = |group: &Group| {
        let mut result = SameIds::Unknown;
        for &row in &group.rows {
            match candidates[row].title.ids.same(&ids) {
                SameIds::No => return SameIds::No,
                SameIds::Yes => result = SameIds::Yes,
                SameIds::Unknown => {}
            }
        }
        result
    };
    let named: Vec<&Group> = groups
        .iter()
        .filter(of_kind)
        .filter(|group| {
            names
                .iter()
                .any(|name| has_name(group, name) && has_year(group, name))
        })
        .collect();

    // An id, confirmed by a title that carries the same one.
    let by_id: Vec<&Group> = groups
        .iter()
        .filter(|group| same_ids(group) == SameIds::Yes)
        .collect();
    if let [group] = by_id[..] {
        if !of_kind(&group) {
            return choose(Reason::IdDisagrees);
        }
        if is_wrong(&group.rows) {
            return choose(Reason::Rejected);
        }
        if group.broken {
            return choose(Reason::Several);
        }
        // Databases often differ by a year; more is another title.
        let years_fit = names.is_empty()
            || names.iter().any(|name| {
                name.year.is_none_or(|year| {
                    group.rows.iter().any(|&row| {
                        candidates[row]
                            .title
                            .year
                            .is_none_or(|other| other.abs_diff(year) <= 1)
                    })
                })
            });
        let confirmed = names.is_empty() || names.iter().any(|name| has_name(group, name));
        let others = named.iter().any(|other| other.rows != group.rows);
        if !years_fit || (!confirmed && others) {
            return choose(Reason::IdDisagrees);
        }
        // A translated name looks just like a wrong id until the search shows
        // that no other title has this name.
        if !confirmed && search != Search::Complete {
            return Decision::Wait;
        }
        return Decision::Attach {
            candidate: group.rows[0],
            why: Why::Id,
        };
    }
    if by_id.len() > 1 {
        return choose(Reason::Several);
    }

    let by_name = !named.is_empty();
    let named: Vec<&Group> = named
        .into_iter()
        .filter(|group| same_ids(group) != SameIds::No)
        .collect();
    match named[..] {
        [] => match search {
            Search::Complete => {
                let other_year = groups
                    .iter()
                    .filter(of_kind)
                    .any(|group| names.iter().any(|name| has_name(group, name)));
                choose(if by_name {
                    Reason::IdDisagrees
                } else if other_year {
                    Reason::OtherYear
                } else {
                    Reason::NotFound
                })
            }
            Search::Open | Search::Failed => Decision::Wait,
        },
        [group] => {
            if is_wrong(&group.rows) {
                return choose(Reason::Rejected);
            }
            if group.broken {
                return choose(Reason::Several);
            }
            let candidate = group.rows[0];
            if names
                .iter()
                .any(|name| name.year.is_some() && has_name(group, name) && has_year(group, name))
            {
                return Decision::Attach {
                    candidate,
                    why: Why::TitleAndYear,
                };
            }
            // No mark for an episode, or only a running number, does not rule
            // out the other kind.
            let weak = parsed.kind == Kind::Movie || parsed.absolute.is_some();
            let other_kind = groups
                .iter()
                .filter(|group| !of_kind(group))
                .any(|group| names.iter().any(|name| has_name(group, name)));
            if weak && other_kind {
                return choose(Reason::Several);
            }
            match search {
                Search::Complete => Decision::Attach {
                    candidate,
                    why: Why::OnlyTitle,
                },
                Search::Open | Search::Failed => Decision::Wait,
            }
        }
        _ => choose(Reason::Several),
    }
}

/// Same name first, then similar names, then the order of the search. The
/// right kind goes before the other one.
fn suggest(
    names: &[Name],
    kind: TitleKind,
    candidates: &[Candidate],
    wrong: &[TitleRef],
) -> Vec<usize> {
    let score = |row: &Candidate| {
        let similar = |key: &str| {
            names.iter().any(|name| {
                key.contains(&name.key) || (key.chars().count() > 3 && name.key.contains(key))
            })
        };
        let year = names
            .iter()
            .any(|name| name.year.is_some() && name.year == row.title.year);
        let same = names.iter().any(|name| row.has_name(&name.key));
        let near = similar(&title_key(&row.title.title));
        (row.kind() != kind, !same, !near, !year)
    };
    let mut rows: Vec<usize> = Vec::new();
    for (at, row) in candidates.iter().enumerate() {
        let known = rows
            .iter()
            .any(|&other| candidates[other].title.is_same(&row.title));
        if row.kind() != TitleKind::Other
            && !known
            && !wrong.iter().any(|wrong| wrong.is_same(&row.title))
        {
            rows.push(at);
        }
    }
    // Stable, so equal rows keep their order.
    rows.sort_by_cached_key(|&at| score(&candidates[at]));
    rows.truncate(MAX_SUGGESTIONS);
    rows
}

/// The candidates of a [`Decision::Choose`] as they are stored.
pub fn suggested(candidates: &[Candidate], suggestions: &[usize]) -> Link {
    Link::Suggested {
        titles: suggestions
            .iter()
            .filter_map(|&at| candidates.get(at))
            .map(|row| row.title.clone())
            .collect(),
    }
}

/// One entry of a title's episode list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Episode {
    pub video_id: String,
    /// 0 = specials.
    pub season: u32,
    pub number: u32,
    /// `2024-03-15` or `2024-03-15T02:00:00.000Z`
    pub released: Option<String>,
}

/// The episode list of a title, read for one group of files.
#[derive(Clone, Debug)]
pub struct EpisodeList<'a> {
    list: &'a [Episode],
    /// Seasons whose files count through the whole show ("S04E76").
    running: BTreeSet<u32>,
}

impl<'a> EpisodeList<'a> {
    /// `group` are all files that share the title. S02E13 in a season of 12 can
    /// be the first episode of a release that counts on, or an episode the
    /// list does not have. Only the group can tell: no file may fit directly,
    /// and one number must be clearly too high.
    pub fn new(list: &'a [Episode], group: &[&Parsed]) -> Self {
        let mut seasons: BTreeMap<u32, (bool, u32)> = BTreeMap::new();
        for parsed in group {
            if let (Some(season @ 1..), Some(span)) = (parsed.season, parsed.episodes) {
                let (direct, highest) = seasons.entry(season).or_default();
                *direct |= by_numbers(list, [(season, span.first)].into_iter()).is_some();
                *highest = (*highest).max(span.last);
            }
        }
        let size = |season| {
            list.iter()
                .filter(|episode| episode.season == season)
                .count()
        };
        let running = seasons
            .into_iter()
            .filter(|&(season, (direct, highest))| !direct && highest as usize > size(season) + 3)
            .map(|(season, _)| season)
            .collect();
        Self { list, running }
    }

    /// The episodes a name means, or `None` when the list does not have them.
    pub fn find(&self, parsed: &Parsed) -> Option<Vec<EpisodeNo>> {
        self.look_up(parsed).filter(|found| !found.is_empty())
    }

    fn look_up(&self, parsed: &Parsed) -> Option<Vec<EpisodeNo>> {
        let list = self.list;
        if let Some(date) = &parsed.date {
            return by_date(date, list);
        }
        if let (Some(season), Some(span)) = (parsed.season, parsed.episodes) {
            if !self.running.contains(&season) {
                return by_numbers(list, span.numbers().map(|number| (season, number)));
            }
            return running(list, span.numbers())
                .filter(|found| found.iter().all(|episode| episode.season == season));
        }
        let numbers = parsed.absolute?.numbers();
        let first_season = list.iter().filter(|episode| episode.season == 1).count();
        if *numbers.end() as usize <= first_season {
            return by_numbers(list, numbers.map(|number| (1, number)));
        }
        running(list, numbers)
    }
}

fn entry(episode: &Episode) -> EpisodeNo {
    EpisodeNo {
        video_id: episode.video_id.clone(),
        season: episode.season,
        number: episode.number,
    }
}

/// The first one must exist. Databases often join the two halves of a double
/// episode, so later ones may be missing.
fn by_numbers(
    list: &[Episode],
    numbers: impl Iterator<Item = (u32, u32)>,
) -> Option<Vec<EpisodeNo>> {
    let mut found = Vec::new();
    for (season, number) in numbers {
        match list
            .iter()
            .find(|episode| (episode.season, episode.number) == (season, number))
        {
            Some(episode) => found.push(entry(episode)),
            None if found.is_empty() => return None,
            None => break,
        }
    }
    Some(found)
}

/// Counts through the regular seasons, only if all of them are numbered
/// without gaps: 1, 2, 3 in every season, or going on from the season before.
fn running(list: &[Episode], numbers: std::ops::RangeInclusive<u32>) -> Option<Vec<EpisodeNo>> {
    let regular: BTreeMap<(u32, u32), &Episode> = list
        .iter()
        .rev()
        .filter(|episode| episode.season > 0)
        .map(|episode| ((episode.season, episode.number), episode))
        .collect();
    let mut last: Option<(u32, u32)> = None;
    for (count, &(season, number)) in regular.keys().enumerate() {
        let fits = match last {
            None => (season, number) == (1, 1),
            Some((before, _)) if before == season => last == Some((season, number - 1)),
            Some((before, _)) => {
                season == before + 1 && (number == 1 || number == count as u32 + 1)
            }
        };
        if !fits {
            return None;
        }
        last = Some((season, number));
    }
    numbers
        .map(|number| {
            let at = number.checked_sub(1)? as usize;
            regular.values().nth(at).map(|episode| entry(episode))
        })
        .collect()
}

/// Exactly one episode of that day.
fn by_date(date: &str, list: &[Episode]) -> Option<Vec<EpisodeNo>> {
    let mut found = list.iter().filter(|episode| {
        episode
            .released
            .as_deref()
            .is_some_and(|released| released_on(released, date))
    });
    match (found.next(), found.next()) {
        (Some(episode), None) => Some(vec![entry(episode)]),
        _ => None,
    }
}

/// Files are named by the local day, lists give UTC: an American evening show
/// is out at "03-16T03:00Z" on the 15th. Early hours therefore fit two days,
/// which leaves daily shows without a clear answer.
fn released_on(released: &str, date: &str) -> bool {
    if released.get(..10) == Some(date) {
        return true;
    }
    let early = released.get(10..13).is_some_and(|hour| {
        hour.starts_with('T') && hour[1..].parse::<u32>().is_ok_and(|hour| hour < 12)
    }) && !released[10..].starts_with("T00:00:00");
    early && released.get(..10).and_then(day_before).as_deref() == Some(date)
}

fn day_before(date: &str) -> Option<String> {
    let mut parts = date.splitn(3, '-').map(|part| part.parse::<u32>().ok());
    let (year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let (year, month, day) = match (month, day) {
        (_, 2..) => (year, month, day - 1),
        (1, _) => (year.checked_sub(1)?, 12, 31),
        (3, _) => (year, 2, 28 + u32::from(leap)),
        (5 | 7 | 10 | 12, _) => (year, month - 1, 30),
        _ => (year, month.checked_sub(1)?, 31),
    };
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

/// Links for all files of one group once their title is known. `list` is empty
/// for movies. Files whose number is not in the list go to "Needs your choice"
/// with this title as the suggestion, and when less than half of them fit, all
/// do: that is the best sign of a wrong show.
pub fn attach(title: &TitleRef, why: Why, files: &[&Parsed], list: &[Episode]) -> Vec<Link> {
    let list = EpisodeList::new(list, files);
    let found: Vec<Option<EpisodeRef>> = files
        .iter()
        .map(|parsed| fit(title, parsed, &list))
        .collect();
    let fits = found.iter().flatten().count();
    let accept = fits * 2 >= files.len();
    found
        .into_iter()
        .map(|found| match found {
            Some(to) if accept => Link::Auto { to, why },
            _ => Link::Suggested {
                titles: vec![title.clone()],
            },
        })
        .collect()
}

/// One file under a title, without judging the title. Used for what the user
/// picked; `None` means that the episode has to be picked too.
pub fn fit(title: &TitleRef, parsed: &Parsed, list: &EpisodeList<'_>) -> Option<EpisodeRef> {
    let episodes = match TitleKind::from_media_type(&title.media_type) {
        TitleKind::Movie => Vec::new(),
        _ => list.find(parsed)?,
    };
    Some(EpisodeRef {
        title: title.clone(),
        episodes,
    })
}

/// Whether a file belongs to an opened episode (or movie, with `episode` as
/// `None`), also when the title was opened under another id. Never by name.
/// `list` is the opened title's own episode list.
pub fn shows_under(
    file: &EpisodeRef,
    opened: &TitleRef,
    episode: Option<(u32, u32)>,
    list: &[Episode],
) -> bool {
    let kind = TitleKind::from_media_type(&opened.media_type);
    if kind != TitleKind::from_media_type(&file.title.media_type) {
        return false;
    }
    let same_id = file.title.title_id == opened.title_id && !opened.title_id.is_empty();
    if !same_id && file.title.ids.same(&opened.ids) != SameIds::Yes {
        return false;
    }
    match episode {
        None => file.episodes.is_empty(),
        Some((season, number)) => {
            let listed = same_id
                || list
                    .iter()
                    .any(|entry| (entry.season, entry.number) == (season, number));
            listed
                && file
                    .episodes
                    .iter()
                    .any(|own| (own.season, own.number) == (season, number))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse;

    fn row(kind: &str, id: &str, title: &str, year: u16) -> Candidate {
        Candidate {
            title: TitleRef {
                media_type: kind.into(),
                title_id: id.into(),
                title: title.into(),
                year: (year > 0).then_some(year),
                ..TitleRef::default()
            }
            .with_own_id(),
            aliases: Vec::new(),
        }
    }

    fn series(id: &str, title: &str, year: u16) -> Candidate {
        row("series", id, title, year)
    }

    fn movie(id: &str, title: &str, year: u16) -> Candidate {
        row("movie", id, title, year)
    }

    /// The id that was attached, or what happened instead.
    fn run(path: &str, rows: &[Candidate], search: Search, wrong: &[TitleRef]) -> String {
        let parsed = parse(path).unwrap();
        match decide(&parsed, &parsed.ids, rows, search, wrong) {
            Decision::Attach { candidate, why } => {
                format!("{} {why:?}", rows[candidate].title.title_id)
            }
            Decision::Choose { reason, .. } => format!("{reason:?}"),
            Decision::Wait => "Wait".into(),
        }
    }

    fn done(path: &str, rows: &[Candidate]) -> String {
        run(path, rows, Search::Complete, &[])
    }

    #[test]
    fn title_and_year() {
        let dune = [movie("tt1", "Dune", 1984), movie("tt2", "Dune", 2021)];
        assert_eq!(done("Dune (2021).mkv", &dune), "tt2 TitleAndYear");
        assert_eq!(done("Dune (1984).mkv", &dune), "tt1 TitleAndYear");
        assert_eq!(done("Dune (2020).mkv", &dune), "OtherYear");
        assert_eq!(done("Dune.mkv", &dune), "Several");
        // A clear hit does not have to wait for slow or broken addons.
        assert_eq!(
            run("Dune (2021).mkv", &dune, Search::Failed, &[]),
            "tt2 TitleAndYear"
        );
        assert_eq!(
            run("Dune (2021).mkv", &dune, Search::Open, &[]),
            "tt2 TitleAndYear"
        );
        // A row without a year proves nothing.
        assert_eq!(
            done("Dune (2021).mkv", &[movie("tt2", "Dune", 0)]),
            "OtherYear"
        );
    }

    #[test]
    fn title_without_year_needs_all_answers() {
        let one = [series("tt1", "Severance", 2022)];
        let path = "Severance.S01E01.mkv";
        assert_eq!(done(path, &one), "tt1 OnlyTitle");
        assert_eq!(run(path, &one, Search::Open, &[]), "Wait");
        assert_eq!(run(path, &one, Search::Failed, &[]), "Wait");
        assert_eq!(done(path, &[]), "NotFound");
        // Offline is no reason to ask the user.
        assert_eq!(run(path, &[], Search::Failed, &[]), "Wait");
    }

    #[test]
    fn known_danger_cases() {
        let galactica = [
            series("tt1", "Battlestar Galactica", 1978),
            series("tt2", "Battlestar Galactica", 2003),
        ];
        assert_eq!(
            done("Battlestar Galactica S01E01.mkv", &galactica),
            "Several"
        );
        assert_eq!(
            done(
                "Battlestar Galactica (2003)/Season 1/01 - 33.mkv",
                &galactica
            ),
            "tt2 TitleAndYear"
        );
        // Only the old one is in the library: the search must still run.
        let path = "Battlestar Galactica S01E01.mkv";
        assert_eq!(run(path, &galactica[..1], Search::Open, &[]), "Wait");

        let office = [
            series("tt1", "The Office", 2001),
            series("tt2", "The Office", 2005),
        ];
        assert_eq!(done("The Office S03E01.mkv", &office), "Several");
        assert_eq!(
            done("The Office (2005)/Season 3/3x01.mkv", &office),
            "tt2 TitleAndYear"
        );
        assert_eq!(
            done(
                "The Office (US) [imdbid-tt2]/Season 03/The Office S03E01.mkv",
                &office
            ),
            "Several",
            "tt2 is too short for an id"
        );

        let halloween = [
            movie("tt1", "Halloween", 1978),
            movie("tt2", "Halloween", 2018),
        ];
        assert_eq!(
            done("Halloween.2018.1080p.mkv", &halloween),
            "tt2 TitleAndYear"
        );
        assert_eq!(done("Halloween.mkv", &halloween), "Several");

        let who = [
            series("tt1", "Doctor Who", 1963),
            series("tt2", "Doctor Who", 2005),
        ];
        assert_eq!(done("Doctor.Who.2005.S01E01.mkv", &who), "tt2 TitleAndYear");
        assert_eq!(done("Doctor.Who.S01E01.mkv", &who), "Several");

        // Titles that only contain the name are not the title.
        let omens = [
            series("tt1", "Good Omens: Behind the Scenes", 2019),
            series("tt2", "The Making of Good Omens", 2019),
            series("tt3", "Good Omens", 2019),
        ];
        assert_eq!(done("Good.Omens.S01E03.mkv", &omens), "tt3 OnlyTitle");
        assert_eq!(done("Good.Omens.S01E03.mkv", &omens[..2]), "NotFound");

        let mut frieren = series("tt1", "Frieren: Beyond Journey's End", 2023);
        let japanese = "[SubsPlease] Sousou no Frieren - 08 (1080p).mkv";
        assert_eq!(done(japanese, std::slice::from_ref(&frieren)), "NotFound");
        frieren.aliases = vec!["葬送のフリーレン".into(), "Sousou no Frieren".into()];
        assert_eq!(
            done(japanese, std::slice::from_ref(&frieren)),
            "tt1 OnlyTitle"
        );
        assert_eq!(
            done("葬送のフリーレン 第08話.mkv", &[frieren]),
            "tt1 OnlyTitle"
        );
    }

    #[test]
    fn movie_or_series() {
        let fargo = [movie("tt1", "Fargo", 1996), series("tt2", "Fargo", 2014)];
        assert_eq!(done("Fargo.mkv", &fargo), "Several");
        assert_eq!(done("Fargo (1996).mkv", &fargo), "tt1 TitleAndYear");
        assert_eq!(done("Fargo.S01E01.mkv", &fargo), "tt2 OnlyTitle");
        // A running number is weak: this could be the eighth film.
        assert_eq!(done("Fargo - 08.mkv", &fargo), "Several");
        assert_eq!(done("Fargo.S01E01.mkv", &fargo[..1]), "NotFound");
        // Other types never count.
        let manga = [
            row("manga", "x", "Severance", 2022),
            series("tt1", "Severance", 2022),
        ];
        assert_eq!(done("Severance.S01E01.mkv", &manga), "tt1 OnlyTitle");
        assert_eq!(
            done(
                "Severance.S01E01.mkv",
                &[row("anime", "kitsu:1", "Severance", 2022)]
            ),
            "kitsu:1 OnlyTitle"
        );
    }

    #[test]
    fn years_that_belong_to_the_title() {
        let rows = [
            movie("tt1", "Wonder Woman", 2017),
            movie("tt2", "Wonder Woman 1984", 2020),
        ];
        assert_eq!(done("Wonder Woman 1984.mkv", &rows), "tt2 OnlyTitle");
        assert_eq!(
            done("Wonder.Woman.1984.2020.mkv", &rows),
            "tt2 TitleAndYear"
        );
        assert_eq!(done("Wonder Woman (1984).mkv", &rows), "OtherYear");
        let parsed = parse("Wonder Woman 1984.mkv").unwrap();
        assert_eq!(
            search_titles(&parsed),
            ["Wonder Woman", "Wonder Woman 1984"]
        );
    }

    #[test]
    fn folder_name_helps_only_without_contradiction() {
        let path = "Avatar The Last Airbender/Season 1/Avatar - 1x09.mkv";
        let right = series("tt1", "Avatar: The Last Airbender", 2005);
        assert_eq!(done(path, std::slice::from_ref(&right)), "tt1 OnlyTitle");
        assert_eq!(
            done(path, &[right, series("tt2", "Avatar", 2010)]),
            "Several"
        );
    }

    #[test]
    fn ids_beat_names_but_not_silently() {
        let path = "Dune (2021) [tt0000002].mkv";
        let right = movie("tt0000002", "Dune", 2021);
        assert_eq!(
            run(path, std::slice::from_ref(&right), Search::Open, &[]),
            "tt0000002 Id"
        );
        // One year off is normal between databases.
        assert_eq!(
            done(path, &[movie("tt0000002", "Dune", 2020)]),
            "tt0000002 Id"
        );
        assert_eq!(
            done(path, &[movie("tt0000002", "Dune", 1984)]),
            "IdDisagrees"
        );
        // Another title has the name.
        let rows = [
            movie("tt0000002", "Fringe", 2021),
            movie("tt0000003", "Dune", 2021),
        ];
        assert_eq!(done(path, &rows), "IdDisagrees");
        assert_eq!(run(path, &rows[..1], Search::Open, &[]), "Wait");
        // A translated name: nobody else has it.
        assert_eq!(
            done("Dina (2021) [tt0000002].mkv", std::slice::from_ref(&right)),
            "tt0000002 Id"
        );
        // The id is a movie, the file an episode.
        assert_eq!(
            done("Dune [tt0000002]/Season 1/01.mkv", &[right]),
            "IdDisagrees"
        );
        // Only an id.
        let bare = [movie("tt0111161", "The Shawshank Redemption", 1994)];
        assert_eq!(done("tt0111161.mkv", &bare), "tt0111161 Id");
        assert_eq!(done("tt0111161.mkv", &[]), "NotFound");
        // A title that is known to have another id is not taken by name.
        assert_eq!(
            done(path, &[movie("tt0000009", "Dune", 2021)]),
            "IdDisagrees"
        );
        // TMDB numbers movies and series separately.
        let rows = [
            row("series", "tmdb:5", "Heat", 1995),
            row("movie", "tmdb:5", "Heat", 1995),
        ];
        assert_eq!(done("Heat (1995) {tmdb-5}.mkv", &rows), "tmdb:5 Id");
    }

    #[test]
    fn rows_of_one_title_count_once_when_ids_prove_it() {
        let tt = series("tt1", "Dark", 2017);
        let mut tmdb = series("tmdb:7", "Dark", 2018);
        let path = "Dark.S01E01.mkv";
        assert_eq!(done(path, &[tt.clone(), tmdb.clone()]), "Several");
        tmdb.title.ids.insert("imdb", "tt1");
        assert_eq!(done(path, &[tt.clone(), tmdb.clone()]), "tt1 OnlyTitle");
        assert_eq!(done(path, &[tt.clone(), tt.clone()]), "tt1 OnlyTitle");
        // Either year confirms.
        assert_eq!(
            done("Dark (2018)/S01/01.mkv", &[tt.clone(), tmdb]),
            "tt1 TitleAndYear"
        );
        // A third row joins two that had nothing in common.
        let mal = series("mal:3", "Dark", 2017);
        let mut mal = mal;
        mal.title.ids.insert("mal:anime", "3");
        let mut both = series("x", "Dark", 2017);
        both.title.ids.insert("mal:anime", "3");
        both.title.ids.insert("imdb", "tt1");
        assert_eq!(done(path, &[tt.clone(), mal.clone()]), "Several");
        assert_eq!(
            done(path, &[tt.clone(), mal.clone(), both.clone()]),
            "tt1 OnlyTitle"
        );
        // The chain ends in a contradiction.
        mal.title.ids.insert("imdb", "tt9");
        assert_eq!(done(path, &[tt, mal]), "Several");
    }

    #[test]
    fn undone_titles_stay_away() {
        let one = [series("tt1", "Dark", 2017)];
        let wrong = [one[0].title.clone()];
        assert_eq!(
            run("Dark.S01E01.mkv", &one, Search::Complete, &wrong),
            "Rejected"
        );
        // The other remake is not taken just because one was wrong.
        let two = [one[0].clone(), series("tt2", "Dark", 2020)];
        assert_eq!(
            run("Dark.S01E01.mkv", &two, Search::Complete, &wrong),
            "Several"
        );
        assert_eq!(
            run("Dark (2020)/S01/01.mkv", &two, Search::Complete, &wrong),
            "tt2 TitleAndYear"
        );
        let parsed = parse("Dark.S01E01.mkv").unwrap();
        assert_eq!(
            decide(&parsed, &Ids::default(), &two, Search::Complete, &wrong),
            Decision::Choose {
                suggestions: vec![1],
                reason: Reason::Several
            }
        );
    }

    #[test]
    fn suggestions_are_sorted_and_few() {
        let mut rows = vec![
            movie("tt1", "Severance", 2006),
            series("tt2", "Something Else", 2001),
            series("tt3", "Severance: The Podcast", 2024),
            row("manga", "x", "Severance", 2000),
        ];
        rows.extend((10..20).map(|id| series(&format!("tt{id}"), "Severance", 2000 + id)));
        let parsed = parse("Severance.S01E01.mkv").unwrap();
        let Decision::Choose { suggestions, .. } =
            decide(&parsed, &Ids::default(), &rows, Search::Complete, &[])
        else {
            panic!("attached");
        };
        assert_eq!(suggestions, [4, 5, 6, 7, 8]);
        let Decision::Choose { suggestions, .. } =
            decide(&parsed, &Ids::default(), &rows[..4], Search::Complete, &[])
        else {
            panic!("attached");
        };
        assert_eq!(suggestions, [2, 1, 0]);
        let Link::Suggested { titles } = suggested(&rows, &suggestions) else {
            panic!("no suggestions");
        };
        assert_eq!(titles[0].title_id, "tt3");
    }

    #[test]
    fn names_without_use() {
        let rows = [series("tt1", "Severance", 2022)];
        assert_eq!(done("Episode 04.mkv", &rows), "NoTitle");
        assert_eq!(done("Severance/Season 1/bonus talk.mkv", &rows), "NoNumber");
        assert!(search_titles(&parse("VID_20240612_181455.mp4").unwrap()).is_empty());
        assert_eq!(retry_after(1), Some(3600));
        assert_eq!(retry_after(3), None);
    }

    fn list(seasons: &[(u32, std::ops::RangeInclusive<u32>)]) -> Vec<Episode> {
        seasons
            .iter()
            .flat_map(|(season, numbers)| numbers.clone().map(move |number| (*season, number)))
            .map(|(season, number)| Episode {
                video_id: format!("{season}:{number}"),
                season,
                number,
                released: None,
            })
            .collect()
    }

    fn found(path: &str, list: &[Episode]) -> String {
        let parsed = parse(path).unwrap();
        match EpisodeList::new(list, &[&parsed]).find(&parsed) {
            Some(found) => {
                let ids: Vec<_> = found.into_iter().map(|episode| episode.video_id).collect();
                ids.join(" ")
            }
            None => "-".into(),
        }
    }

    #[test]
    fn episode_numbers() {
        let show = list(&[(0, 1..=2), (1, 1..=12), (2, 1..=12), (3, 1..=10)]);
        assert_eq!(found("A.S02E03.mkv", &show), "2:3");
        assert_eq!(found("A.S02E13.mkv", &show), "-");
        assert_eq!(found("A.S02E11-E12.mkv", &show), "2:11 2:12");
        // The database has the double episode as one.
        assert_eq!(found("A.S02E12-E13.mkv", &show), "2:12");
        assert_eq!(found("A - 08.mkv", &show), "1:8");
        assert_eq!(found("A - 12-13.mkv", &show), "1:12 2:1");
        assert_eq!(found("A - 25.mkv", &show), "3:1");
        assert_eq!(found("A - 35.mkv", &show), "-");
        // Too close to the end to know.
        assert_eq!(found("A.S02E15.mkv", &show), "-");
        assert_eq!(found("A.S02E16.mkv", &show), "2:4");
        assert_eq!(found("A.S03E34.mkv", &show), "3:10");
        assert_eq!(found("A.S02E34.mkv", &show), "-", "34 lands in season 3");
        // Specials only by exact number.
        assert_eq!(found("A OVA 2.mkv", &show), "0:2");
        assert_eq!(found("A OVA 3.mkv", &show), "-");
        assert_eq!(found("A OVA 1.mkv", &list(&[(1, 1..=12)])), "-");
        assert_eq!(found("A - 00.mkv", &show), "-");
        assert_eq!(found("A.S01E01.mkv", &[]), "-");
        assert_eq!(found("Heat (1995).mkv", &show), "-");
    }

    #[test]
    fn running_numbers_need_a_list_without_gaps() {
        // Numbers that go on through the seasons.
        let on = list(&[(1, 1..=61), (2, 62..=77), (3, 78..=91)]);
        assert_eq!(found("One Piece - 70.mkv", &on), "2:70");
        assert_eq!(found("One Piece S02E70.mkv", &on), "2:70");
        let gap = list(&[(1, 1..=12), (2, 1..=5), (2, 7..=12)]);
        assert_eq!(found("A - 15.mkv", &gap), "-");
        assert_eq!(found("A - 05.mkv", &gap), "1:5");
        assert_eq!(found("A - 15.mkv", &list(&[(1, 1..=12), (3, 1..=12)])), "-");
        assert_eq!(found("A - 15.mkv", &list(&[(2, 1..=20)])), "-");
        // Order and repeated rows do not matter.
        let mut mixed = list(&[(2, 1..=12), (1, 1..=12)]);
        mixed.extend(list(&[(1, 1..=1)]));
        mixed.reverse();
        assert_eq!(found("A - 14.mkv", &mixed), "2:2");
        let last = list(&[(u32::MAX, u32::MAX - 1..=u32::MAX)]);
        assert_eq!(found("A - 14.mkv", &last), "-");
    }

    #[test]
    fn dates() {
        let on = |days: &[&str]| -> Vec<Episode> {
            days.iter()
                .enumerate()
                .map(|(at, day)| Episode {
                    video_id: at.to_string(),
                    season: 29,
                    number: at as u32,
                    released: Some((*day).into()),
                })
                .collect()
        };
        let file = "The.Daily.Show.2024.03.15.mkv";
        assert_eq!(found(file, &on(&["2024-03-14", "2024-03-15"])), "1");
        assert_eq!(
            found(
                file,
                &on(&["2024-03-15T00:00:00.000Z", "2024-03-16T00:00:00.000Z"])
            ),
            "0"
        );
        assert_eq!(found(file, &on(&["2024-03-15", "2024-03-15"])), "-");
        // Out at 23:00 in New York, which is the next day in UTC.
        assert_eq!(
            found(
                file,
                &on(&["2024-03-09T03:00:00.000Z", "2024-03-16T03:00:00.000Z"])
            ),
            "1"
        );
        // Every day at that hour: 15 or 16 cannot be told apart.
        assert_eq!(
            found(
                file,
                &on(&["2024-03-15T03:00:00.000Z", "2024-03-16T03:00:00.000Z"])
            ),
            "-"
        );
        assert_eq!(found(file, &on(&["", "x", "2024-03-15é"])), "2");
        for (day, before) in [
            ("2024-03-01", "2024-02-29"),
            ("2023-03-01", "2023-02-28"),
            ("2024-01-01", "2023-12-31"),
            ("2024-08-01", "2024-07-31"),
            ("2024-05-01", "2024-04-30"),
            ("2024-05-20", "2024-05-19"),
        ] {
            assert_eq!(day_before(day).as_deref(), Some(before));
        }
    }

    #[test]
    fn half_of_the_files_must_fit() {
        let title = series("tt1", "Dark", 2017).title;
        let show = list(&[(1, 1..=2)]);
        let files: Vec<Parsed> = [
            "Dark.S01E01.mkv",
            "Dark.S01E02.mkv",
            "Dark.S01E03.mkv",
            "Dark.S01E04.mkv",
            "Dark.S01E05.mkv",
        ]
        .iter()
        .map(|path| parse(path).unwrap())
        .collect();
        let attached = |files: &[Parsed]| {
            let files: Vec<&Parsed> = files.iter().collect();
            let links = attach(&title, Why::OnlyTitle, &files, &show);
            links
                .iter()
                .filter(|link| link.attached().is_some())
                .count()
        };
        assert_eq!(attached(&files[..4]), 2);
        assert_eq!(attached(&files), 0);
        // S02E13 to E24 count on from season 1, unless S02E01 is there too.
        let show = list(&[(1, 1..=12), (2, 1..=12)]);
        let count = |numbers: &[u32]| {
            let files: Vec<Parsed> = numbers
                .iter()
                .map(|number| parse(&format!("Dark.S02E{number:02}.mkv")).unwrap())
                .collect();
            let files: Vec<&Parsed> = files.iter().collect();
            attach(&title, Why::OnlyTitle, &files, &show)
                .iter()
                .map(|link| link.attached().map_or(0, |to| to.episodes[0].number))
                .collect::<Vec<u32>>()
        };
        assert_eq!(count(&[13, 14, 24]), [1, 2, 12]);
        assert_eq!(count(&[1, 2, 13, 16]), [1, 2, 0, 0]);
        assert_eq!(count(&[13]), [0]);
        // Movies have no list.
        let heat = parse("Heat (1995).mkv").unwrap();
        let links = attach(
            &movie("tt1", "Heat", 1995).title,
            Why::TitleAndYear,
            &[&heat],
            &[],
        );
        assert_eq!(links[0].attached().unwrap().episodes, []);
    }

    #[test]
    fn titles_opened_under_another_id() {
        let mut title = series("tt1", "Dark", 2017).title;
        title.ids.insert("tmdb:tv", "7");
        let show = list(&[(1, 1..=2)]);
        let file = fit(
            &title,
            &parse("Dark.S01E02.mkv").unwrap(),
            &EpisodeList::new(&show, &[]),
        )
        .unwrap();
        let other = series("tmdb:7", "Dark (DE)", 2017).title;
        assert!(shows_under(&file, &title, Some((1, 2)), &[]));
        assert!(!shows_under(&file, &title, Some((1, 1)), &show));
        assert!(shows_under(&file, &other, Some((1, 2)), &show));
        // The other list numbers its episodes differently.
        assert!(!shows_under(
            &file,
            &other,
            Some((1, 2)),
            &list(&[(1, 1..=1)])
        ));
        // Never by name.
        assert!(!shows_under(
            &file,
            &series("kitsu:1", "Dark", 2017).title,
            Some((1, 2)),
            &show
        ));
        assert!(!shows_under(
            &file,
            &movie("tt1", "Dark", 2017).title,
            None,
            &[]
        ));
    }
}
