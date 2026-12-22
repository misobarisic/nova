//! From the files of a folder to titles and episodes: asks the library and the
//! enabled addons for candidates and lets `nova_local_media::decide` judge.
//!
//! Only the cleaned title of a file in an added folder is ever sent. Nothing
//! here writes to the log, because every value holds names.
use super::*;
use nova_local_media::choices::{self, Choices, Verdict};
use nova_local_media::decide::{self, Candidate, Decision, Episode, EpisodeList, Reason, Search};
use nova_local_media::{
    EpisodeRef, Ids, Kind, Link, LocalFile, Parsed, TitleIds, TitleKind, TitleRef, title_key,
};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::time::Instant;

/// Requests and time for one show, lookups by id and its episode list
/// included.
const MAX_REQUESTS: usize = 8;
const MAX_TIME: Duration = Duration::from_secs(20);
const REQUEST_TIME: Duration = Duration::from_secs(10);
const BODY_LIMIT: usize = 8 * 1024 * 1024;
const MAX_ROWS: usize = 40;
/// An episode missing from a title's list may be listed later.
const NEW_EPISODES_AFTER: u64 = 24 * 60 * 60;

/// Failed lookups of one group of files.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Lookup {
    failures: u32,
    at: u64,
}
pub(super) type Lookups = BTreeMap<String, Lookup>;
pub(super) const LOOKUPS_KEY: &str = "local_media:lookups:v1";

/// An enabled addon.
#[derive(Clone)]
pub(super) struct Source {
    pub addon: Addon,
    pub manifest: Manifest,
}

pub(super) fn sources(installed: &[Installed]) -> Vec<Source> {
    installed
        .iter()
        .filter(|addon| addon.enabled && addon.available)
        .filter_map(|addon| {
            Some(Source {
                addon: Addon::new(&addon.url).ok()?,
                manifest: addon.manifest.clone(),
            })
        })
        .collect()
}

pub(super) fn library(entries: &[LibraryEntry]) -> Vec<Candidate> {
    entries
        .iter()
        .map(|entry| Candidate {
            title: TitleRef {
                media_type: entry.type_.clone(),
                title_id: entry.id.clone(),
                title: entry.name.clone(),
                year: year(&entry.year),
                ids: TitleIds::default(),
            }
            .with_own_id(),
            aliases: Vec::new(),
        })
        .collect()
}

/// `2011` of "2011-2019".
fn year(text: &str) -> Option<u16> {
    let digits: String = text
        .trim()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    (digits.len() == 4).then(|| digits.parse().ok())?
}

/// Ids in the text form of `local-media`.
pub(super) fn typed_ids(known: nova_providers::ExternalIds) -> TitleIds {
    use nova_providers::IdNamespace as Space;
    let mut ids = TitleIds::default();
    for id in known.typed {
        let space = match id.namespace() {
            Space::Imdb => "imdb",
            Space::TmdbTv => "tmdb:tv",
            Space::TmdbMovie => "tmdb:movie",
            Space::MalAnime => "mal:anime",
            Space::AnilistAnime => "anilist:anime",
            _ => continue,
        };
        ids.insert(space, &id.value());
    }
    ids
}

fn candidate(preview: &MetaPreview, more: &HashMap<String, serde_json::Value>) -> Candidate {
    let mut fields = preview.extra.clone();
    fields.extend(more.clone());
    let mut aliases: Vec<String> = ["aliases", "aka", "akaNames"]
        .iter()
        .filter_map(|key| fields.get(*key)?.as_array())
        .flatten()
        .filter_map(|name| Some(name.as_str()?.to_owned()))
        .take(40)
        .collect();
    aliases.extend(
        preview
            .title_legacy
            .clone()
            .filter(|name| *name != preview.title()),
    );
    Candidate {
        title: TitleRef {
            media_type: preview.type_.clone(),
            title_id: preview.id.clone(),
            title: preview.title(),
            year: preview.year_str().and_then(|text| year(&text)),
            ids: typed_ids(nova_providers::normalize_external_ids(
                &fields,
                &preview.id,
                &preview.type_,
            )),
        }
        .with_own_id(),
        aliases,
    }
}

pub(super) fn episodes(videos: &[Video]) -> Vec<Episode> {
    videos
        .iter()
        .filter_map(|video| {
            Some(Episode {
                video_id: video.id.clone(),
                season: video.season.unwrap_or(1),
                number: video.episode_number()?,
                released: video.released.clone(),
            })
        })
        .collect()
}

/// What an addon says about one title.
pub(super) struct Detail {
    pub candidate: Candidate,
    /// For My Library, when the user adds the title.
    pub preview: MetaPreview,
    pub episodes: Vec<Episode>,
}

/// One search result, with what the match page shows.
#[derive(Clone)]
pub(super) struct Found {
    pub candidate: Candidate,
    pub poster: String,
}

/// `Err` = no answer; its content does not matter, and must not be logged.
pub(super) type Fetch<'a> = dyn Fn(&str, Duration, usize) -> Result<Vec<u8>, ()> + 'a;

/// Answers by type and id; `None` is a title nobody knows.
type Details = HashMap<(String, String), Option<Arc<Detail>>>;

pub(super) struct Finder<'a> {
    pub sources: &'a [Source],
    /// Goes first, so that a file is attached to the title the user has.
    pub library: &'a [Candidate],
    pub fetch: &'a Fetch<'a>,
    /// Episode lists Nova already has, for when no addon answers.
    pub saved_episodes: &'a dyn Fn(&str, &str) -> Option<Vec<Video>>,
    /// False for a restricted profile: its addons are not asked.
    pub ask: bool,
    pub cancel: &'a AtomicBool,
    details: RefCell<Details>,
    requests: Cell<usize>,
    until: Cell<Instant>,
}

enum Answer {
    Attach {
        title: TitleRef,
        why: nova_local_media::Why,
        episodes: Vec<Episode>,
    },
    Choose(Link),
    /// `failed`: asked, but somebody did not answer.
    Wait {
        failed: bool,
    },
}

impl<'a> Finder<'a> {
    pub(super) fn new(
        sources: &'a [Source],
        library: &'a [Candidate],
        fetch: &'a Fetch<'a>,
        saved_episodes: &'a dyn Fn(&str, &str) -> Option<Vec<Video>>,
        ask: bool,
        cancel: &'a AtomicBool,
    ) -> Self {
        Self {
            sources,
            library,
            fetch,
            saved_episodes,
            ask,
            cancel,
            details: RefCell::default(),
            requests: Cell::new(0),
            until: Cell::new(Instant::now()),
        }
    }

    /// The limits count for one show.
    pub(super) fn next_show(&self) {
        self.requests.set(0);
        self.until.set(Instant::now() + MAX_TIME);
    }

    fn get(&self, url: &str) -> Option<Vec<u8>> {
        let left = self.until.get().saturating_duration_since(Instant::now());
        if !self.ask
            || left.is_zero()
            || self.requests.get() >= MAX_REQUESTS
            || self.cancel.load(Ordering::Acquire)
        {
            return None;
        }
        self.requests.set(self.requests.get() + 1);
        (self.fetch)(url, left.min(REQUEST_TIME), BODY_LIMIT)
            .ok()
            .filter(|body| body.len() <= BODY_LIMIT)
    }

    /// Title and episodes from the addons, or the saved episode list.
    pub(super) fn detail(&self, media_type: &str, id: &str) -> Option<Arc<Detail>> {
        let key = (media_type.to_owned(), id.to_owned());
        if let Some(known) = self.details.borrow().get(&key) {
            return known.clone();
        }
        let mut found = None;
        for source in self
            .sources
            .iter()
            .filter(|source| source.manifest.accepts("meta", media_type, id))
        {
            let Some(body) = self.get(&source.addon.meta_url(media_type, id)) else {
                continue;
            };
            let Ok(Some(item)) = Addon::parse_meta(&body) else {
                continue;
            };
            // Another title or type than asked for proves nothing.
            if !meta_matches_request(&item, media_type, id) {
                continue;
            }
            found = Some(Arc::new(Detail {
                candidate: candidate(&item.preview, &item.extra),
                episodes: episodes(&item.videos),
                preview: item.preview.clone(),
            }));
            if TitleKind::from_media_type(media_type) == TitleKind::Movie || !item.videos.is_empty()
            {
                break;
            }
        }
        // A failure is remembered for this run too: a dead addon must not
        // cost every show its full time again.
        self.details.borrow_mut().insert(key, found.clone());
        found
    }

    pub(super) fn episode_list(&self, title: &TitleRef) -> Option<Vec<Episode>> {
        if TitleKind::from_media_type(&title.media_type) == TitleKind::Movie {
            return Some(Vec::new());
        }
        self.detail(&title.media_type, &title.title_id)
            .map(|detail| detail.episodes.clone())
            .filter(|list| !list.is_empty())
            .or_else(|| {
                (self.saved_episodes)(&title.media_type, &title.title_id)
                    .map(|videos| episodes(&videos))
                    .filter(|list| !list.is_empty())
            })
    }

    /// One search catalog per addon and type, those of `kind` first.
    fn catalogs(&self, kind: TitleKind) -> Vec<(&Source, &str, &str)> {
        let mut rows: Vec<(&Source, &str, &str)> = Vec::new();
        for source in self.sources {
            for catalog in &source.manifest.catalogs {
                if TitleKind::from_media_type(&catalog.type_) == TitleKind::Other
                    || !source
                        .manifest
                        .search_catalogs(&catalog.type_)
                        .any(|known| known.id == catalog.id)
                    || rows.iter().any(|(known, type_, _)| {
                        std::ptr::eq(*known, source) && *type_ == catalog.type_
                    })
                {
                    continue;
                }
                rows.push((source, &catalog.type_, &catalog.id));
            }
        }
        rows.sort_by_key(|(_, type_, _)| TitleKind::from_media_type(type_) != kind);
        rows
    }

    /// Search the enabled addons for `titles`. `Complete` only when everyone
    /// who was asked answered.
    pub(super) fn search(&self, titles: &[String], kind: TitleKind) -> (Vec<Found>, Search) {
        let catalogs = self.catalogs(kind);
        // One request stays for the episode list.
        let limit = MAX_REQUESTS.saturating_sub(self.requests.get() + 1);
        let mut rows: Vec<Found> = Vec::new();
        let mut asked = 0;
        let mut complete = true;
        for (title, (source, type_, catalog)) in titles
            .iter()
            .flat_map(|title| catalogs.iter().map(move |catalog| (title, catalog)))
            .take(limit)
        {
            asked += 1;
            let url = source
                .addon
                .catalog_url(type_, catalog, &[("search", title)]);
            let Some(found) = self
                .get(&url)
                .and_then(|body| Addon::parse_catalog(&body).ok())
            else {
                complete = false;
                continue;
            };
            for mut preview in found.into_iter().take(MAX_ROWS) {
                if preview.type_.is_empty() {
                    preview.type_ = (*type_).to_owned();
                }
                if preview.id.is_empty()
                    || rows.iter().any(|row| {
                        row.candidate.title.title_id == preview.id
                            && row.candidate.title.media_type == preview.type_
                    })
                {
                    continue;
                }
                rows.push(Found {
                    candidate: candidate(&preview, &HashMap::new()),
                    poster: preview.poster.clone().unwrap_or_default(),
                });
            }
        }
        let search = if asked > 0 && complete {
            Search::Complete
        } else {
            Search::Failed
        };
        (rows, search)
    }

    /// Titles for the ids written into a name or an `.nfo` file.
    fn by_ids(&self, ids: &Ids, kind: TitleKind) -> Vec<Candidate> {
        let types: &[&str] = match kind {
            TitleKind::Movie => &["movie"],
            _ => &["series"],
        };
        let own = ids
            .imdb
            .clone()
            .into_iter()
            .chain(ids.tmdb.map(|number| format!("tmdb:{number}")));
        own.flat_map(|id| types.iter().map(move |type_| (*type_, id.clone())))
            .filter_map(|(type_, id)| Some(self.detail(type_, &id)?.candidate.clone()))
            .collect()
    }

    fn answer(&self, parsed: &Parsed, ids: &Ids, wrong: &[TitleRef]) -> Answer {
        self.next_show();
        let kind = match parsed.kind {
            Kind::Movie => TitleKind::Movie,
            _ => TitleKind::Series,
        };
        let titles = decide::search_titles(parsed);
        let keys: Vec<String> = titles.iter().map(|title| title_key(title)).collect();
        let wanted = ids.to_title_ids(kind);
        let mut rows: Vec<Candidate> = self
            .library
            .iter()
            .filter(|row| {
                keys.contains(&title_key(&row.title.title))
                    || row.title.ids.same(&wanted) == nova_local_media::SameIds::Yes
            })
            .cloned()
            .collect();
        rows.extend(self.by_ids(ids, kind));
        let mut decision = decide::decide(parsed, ids, &rows, Search::Open, wrong);
        // A choice is better with the suggestions of a search. Files without
        // a title or a number are never searched for.
        let search = match &decision {
            Decision::Attach { .. } => false,
            Decision::Choose { reason, .. } => {
                !matches!(reason, Reason::NoTitle | Reason::NoNumber)
            }
            Decision::Wait => true,
        };
        if search {
            let (found, state) = self.search(&titles, kind);
            rows.extend(found.into_iter().map(|row| row.candidate));
            decision = decide::decide(parsed, ids, &rows, state, wrong);
        }
        match decision {
            Decision::Wait => Answer::Wait {
                failed: self.requests.get() > 0,
            },
            Decision::Choose { suggestions, .. } => {
                Answer::Choose(decide::suggested(&rows, &suggestions))
            }
            Decision::Attach { candidate, why } => {
                let mut title = rows[candidate].title.clone();
                let detail = self.detail(&title.media_type, &title.title_id);
                // More ids show the file under the title of another addon too.
                if let Some(detail) = &detail
                    && title.ids.same(&detail.candidate.title.ids) != nova_local_media::SameIds::No
                {
                    title
                        .ids
                        .0
                        .extend(detail.candidate.title.ids.0.iter().cloned());
                }
                match self.episode_list(&title) {
                    Some(episodes) => Answer::Attach {
                        title,
                        why,
                        episodes,
                    },
                    None => Answer::Wait {
                        failed: self.requests.get() > 0,
                    },
                }
            }
        }
    }
}

/// The title of a single file as far as this device knows it. Asks nobody:
/// opening a private video must not tell an addon about it.
#[cfg(not(target_os = "android"))]
pub(super) fn known_title(
    parsed: &Parsed,
    library: &[Candidate],
    saved_episodes: &dyn Fn(&str, &str) -> Option<Vec<Video>>,
) -> Option<EpisodeRef> {
    let cancel = AtomicBool::new(false);
    let fetch = |_: &str, _: Duration, _: usize| Err(());
    let finder = Finder::new(&[], library, &fetch, saved_episodes, false, &cancel);
    match finder.answer(parsed, &parsed.ids, &[]) {
        Answer::Attach {
            title, episodes, ..
        } => decide::fit(&title, parsed, &EpisodeList::new(&episodes, &[parsed])),
        _ => None,
    }
}

/// When titles are looked up, and whether the user asked for it.
#[derive(Clone, Copy)]
pub(super) struct Run {
    pub now: u64,
    pub manual: bool,
}

/// Give every file of a folder its title: first what the user chose, then the
/// rules. `manual` is "Scan now", which also asks again where asking failed.
/// Returns whether any row changed. `step` is called after each show that was
/// looked up.
pub(super) fn match_files(
    folder_id: &str,
    files: &mut [LocalFile],
    choices: &Choices,
    lookups: &mut Lookups,
    finder: &Finder<'_>,
    Run { now, manual }: Run,
    mut step: impl FnMut(&[LocalFile]),
) -> bool {
    let mut any = false;
    for (group, members) in choices::groups(folder_id, files) {
        if finder.cancel.load(Ordering::Acquire) {
            break;
        }
        let before: Vec<Link> = members.iter().map(|&at| files[at].link.clone()).collect();
        let mut picked: Vec<(TitleRef, Option<u32>, Vec<usize>)> = Vec::new();
        let mut automatic: Vec<(Ids, Vec<TitleRef>, Vec<usize>)> = Vec::new();
        for &at in &members {
            let verdict = choices.find(&files[at].id, &group);
            match &verdict {
                Verdict::Title { title, season } => {
                    match picked
                        .iter_mut()
                        .find(|(known, number, _)| known == *title && number == season)
                    {
                        Some((_, _, list)) => list.push(at),
                        None => picked.push(((*title).clone(), *season, vec![at])),
                    }
                    continue;
                }
                Verdict::Automatic { wrong } => {
                    let ids = files[at].title_ids();
                    match automatic
                        .iter_mut()
                        .find(|(known, undone, _)| *known == ids && undone == wrong)
                    {
                        Some((_, _, list)) => list.push(at),
                        None => automatic.push((ids, wrong.clone(), vec![at])),
                    }
                }
                Verdict::Episode(_) | Verdict::Ignored => {}
            }
            choices::apply(&verdict, &mut files[at], &EpisodeList::new(&[], &[]));
        }

        let due = manual
            || lookups.get(&group).is_none_or(|lookup| {
                decide::retry_after(lookup.failures)
                    .is_some_and(|wait| now.saturating_sub(lookup.at) >= wait)
            });
        let mut asked = false;
        let mut failed = false;
        for (title, season, list) in picked {
            let done = list.iter().all(|&at| match &files[at].link {
                Link::User { to } => to.title.is_same(&title),
                Link::Suggested { titles } => titles.first().is_some_and(|row| row.is_same(&title)),
                _ => false,
            });
            if (done && !manual) || !due {
                continue;
            }
            finder.next_show();
            asked = true;
            let Some(episodes) = finder.episode_list(&title) else {
                failed |= finder.requests.get() > 0;
                continue;
            };
            let parsed: Vec<Parsed> = list.iter().map(|&at| files[at].parsed.clone()).collect();
            let known = EpisodeList::new(&episodes, &parsed.iter().collect::<Vec<_>>());
            let verdict = Verdict::Title {
                title: &title,
                season,
            };
            for at in list {
                choices::apply(&verdict, &mut files[at], &known);
            }
        }
        for (ids, wrong, list) in automatic {
            let new = list.iter().any(|&at| files[at].link == Link::None);
            let open = list
                .iter()
                .any(|&at| matches!(files[at].link, Link::Suggested { .. }));
            let some_attached = list
                .iter()
                .any(|&at| matches!(files[at].link, Link::Auto { .. }));
            let maybe_listed = open
                && some_attached
                && lookups
                    .get(&group)
                    .is_none_or(|last| now.saturating_sub(last.at) >= NEW_EPISODES_AFTER);
            if !due || !(new || (manual && open) || maybe_listed) {
                continue;
            }
            asked = true;
            // All files of one group have the same title and year.
            match finder.answer(&files[list[0]].parsed, &ids, &wrong) {
                Answer::Wait { failed: missed } => failed |= missed,
                Answer::Choose(link) => {
                    for &at in &list {
                        // An earlier match stays: a new remake in an addon
                        // must not take away files that worked.
                        if !matches!(files[at].link, Link::Auto { .. }) {
                            files[at].link = link.clone();
                        }
                    }
                }
                Answer::Attach {
                    title,
                    why,
                    episodes,
                } => {
                    let parsed: Vec<Parsed> =
                        list.iter().map(|&at| files[at].parsed.clone()).collect();
                    let links =
                        decide::attach(&title, why, &parsed.iter().collect::<Vec<_>>(), &episodes);
                    for (&at, link) in list.iter().zip(links) {
                        if !matches!(files[at].link, Link::Auto { .. }) {
                            files[at].link = link;
                        }
                    }
                }
            }
        }
        if asked && !finder.cancel.load(Ordering::Acquire) {
            if failed {
                let lookup = lookups.entry(group).or_default();
                lookup.failures = if manual { 1 } else { lookup.failures + 1 };
                lookup.at = now;
            } else {
                // Kept with no failures: `at` says when episodes that were
                // not listed are worth another look.
                lookups.insert(
                    group,
                    Lookup {
                        failures: 0,
                        at: now,
                    },
                );
            }
        }
        if members
            .iter()
            .zip(&before)
            .any(|(&at, link)| files[at].link != *link)
        {
            any = true;
        }
        if asked {
            step(files);
        }
    }
    any
}

#[cfg(all(test, feature = "desktop"))]
mod tests {
    use super::*;
    use nova_local_media::Why;
    use nova_local_media::choices::{Pick, Print, group_id, groups};

    struct Title {
        type_: &'static str,
        id: &'static str,
        name: &'static str,
        year: u16,
        /// Episodes per season, from season 1.
        seasons: &'static [u32],
        aliases: &'static [&'static str],
    }

    fn series(id: &'static str, name: &'static str, year: u16, seasons: &'static [u32]) -> Title {
        Title {
            type_: "series",
            id,
            name,
            year,
            seasons,
            aliases: &[],
        }
    }

    fn movie(id: &'static str, name: &'static str, year: u16) -> Title {
        Title {
            type_: "movie",
            ..series(id, name, year, &[])
        }
    }

    fn json(title: &Title, episodes: bool) -> serde_json::Value {
        let mut row = serde_json::json!({
            "id": title.id, "type": title.type_, "name": title.name,
            "releaseInfo": title.year.to_string(), "aliases": title.aliases,
        });
        if episodes {
            let mut videos = Vec::new();
            for (at, count) in title.seasons.iter().enumerate() {
                for number in 1..=*count {
                    let season = at + 1;
                    videos.push(serde_json::json!({
                        "id": format!("{}:{season}:{number}", title.id),
                        "title": format!("Episode {number}"),
                        "season": season, "episode": number,
                    }));
                }
            }
            row["videos"] = videos.into();
        }
        row
    }

    /// One addon that knows `titles` and finds everything with the query in
    /// its name, as real ones do.
    struct World {
        titles: Vec<Title>,
        library: Vec<LibraryEntry>,
        broken: Cell<bool>,
        asked: RefCell<Vec<String>>,
        choices: Choices,
        lookups: Lookups,
        now: u64,
    }

    impl World {
        fn new(titles: Vec<Title>) -> Self {
            Self {
                titles,
                library: Vec::new(),
                broken: Cell::new(false),
                asked: RefCell::default(),
                choices: Choices::default(),
                lookups: Lookups::default(),
                now: 1_000_000,
            }
        }

        fn answer(&self, url: &str) -> Result<Vec<u8>, ()> {
            self.asked.borrow_mut().push(url.to_owned());
            if self.broken.get() {
                return Err(());
            }
            let plain = url.replace("%20", " ").replace("%3A", ":").to_lowercase();
            if let Some((_, rest)) = plain.split_once("/meta/") {
                let found = self
                    .titles
                    .iter()
                    .find(|title| rest == format!("{}/{}.json", title.type_, title.id));
                return Ok(
                    serde_json::json!({"meta": found.map(|title| json(title, true))})
                        .to_string()
                        .into_bytes(),
                );
            }
            let (_, query) = plain.split_once("search=").ok_or(())?;
            let query = title_key(query.trim_end_matches(".json"));
            let found: Vec<_> = self
                .titles
                .iter()
                .filter(|title| plain.contains(&format!("/catalog/{}/", title.type_)))
                .filter(|title| {
                    std::iter::once(&title.name)
                        .chain(title.aliases)
                        .any(|name| title_key(name).contains(&query))
                })
                .map(|title| json(title, false))
                .collect();
            Ok(serde_json::json!({"metas": found}).to_string().into_bytes())
        }

        fn run(&mut self, files: &mut [LocalFile], manual: bool) {
            let source = Source {
                addon: Addon::new("https://addon.test/manifest.json").unwrap(),
                manifest: serde_json::from_value(serde_json::json!({
                    "id": "test", "name": "Test", "version": "1.0.0",
                    "resources": ["catalog", "meta"], "types": ["movie", "series"],
                    "idPrefixes": ["tt"],
                    "catalogs": [
                        {"type": "movie", "id": "find", "name": "Find",
                         "extra": [{"name": "search", "isRequired": true}]},
                        {"type": "series", "id": "find", "name": "Find",
                         "extra": [{"name": "search", "isRequired": true}]},
                    ],
                }))
                .unwrap(),
            };
            let cancel = AtomicBool::new(false);
            let mut lookups = std::mem::take(&mut self.lookups);
            {
                let library = library(&self.library);
                let fetch = |url: &str, _: Duration, _: usize| self.answer(url);
                let saved = |_: &str, _: &str| None;
                let sources = [source];
                let finder = Finder::new(&sources, &library, &fetch, &saved, true, &cancel);
                match_files(
                    "folder",
                    files,
                    &self.choices,
                    &mut lookups,
                    &finder,
                    Run {
                        now: self.now,
                        manual,
                    },
                    |_| {},
                );
            }
            self.lookups = lookups;
        }

        fn asked(&self) -> usize {
            self.asked.borrow_mut().drain(..).count()
        }
    }

    fn files(paths: &[&str]) -> Vec<LocalFile> {
        paths
            .iter()
            .map(|rel| LocalFile {
                id: (*rel).to_owned(),
                rel: (*rel).to_owned(),
                // As long as what `print` reads.
                size: 64,
                parsed: nova_local_media::parse(rel).unwrap(),
                ..Default::default()
            })
            .collect()
    }

    /// `tt3 1x3`, `tt3` for a movie, `? tt1 tt2` for a choice.
    fn shown(file: &LocalFile) -> String {
        match &file.link {
            Link::Auto { to, .. } | Link::User { to } => {
                let mut text = to.title.title_id.clone();
                for episode in &to.episodes {
                    text += &format!(" {}x{}", episode.season, episode.number);
                }
                text
            }
            Link::Suggested { titles } => {
                let mut ids: Vec<&str> = titles.iter().map(|row| row.title_id.as_str()).collect();
                ids.insert(0, "?");
                ids.join(" ")
            }
            Link::Ignored => "ignored".into(),
            Link::None => "none".into(),
        }
    }

    fn matched(titles: Vec<Title>, path: &str) -> String {
        let mut rows = files(&[path]);
        World::new(titles).run(&mut rows, false);
        shown(&rows[0])
    }

    #[test]
    fn dangerous_names_end_as_the_users_choice() {
        let galactica = || {
            vec![
                series("tt0077001", "Battlestar Galactica", 1978, &[24]),
                series("tt0407362", "Battlestar Galactica", 2003, &[13, 20]),
            ]
        };
        assert_eq!(
            matched(galactica(), "Battlestar Galactica S01E01.mkv"),
            "? tt0077001 tt0407362"
        );
        assert_eq!(
            matched(galactica(), "Battlestar Galactica (2003)/Season 2/2x03.mkv"),
            "tt0407362 2x3"
        );

        let office = || {
            vec![
                series("tt0290978", "The Office", 2001, &[6, 6]),
                series("tt0386676", "The Office", 2005, &[6, 22, 25]),
            ]
        };
        assert_eq!(
            matched(office(), "The Office/Season 2/The Office - 2x01.mkv"),
            "? tt0290978 tt0386676"
        );

        let halloween = || {
            vec![
                movie("tt0077651", "Halloween", 1978),
                movie("tt1502407", "Halloween", 2018),
            ]
        };
        assert_eq!(
            matched(halloween(), "Halloween.mkv"),
            "? tt0077651 tt1502407"
        );
        assert_eq!(matched(halloween(), "Halloween.2018.mkv"), "tt1502407");

        let who = || {
            vec![
                series("tt0056751", "Doctor Who", 1963, &[42]),
                series("tt0436992", "Doctor Who", 2005, &[13]),
            ]
        };
        assert_eq!(
            matched(who(), "Doctor.Who.S01E01.mkv"),
            "? tt0056751 tt0436992"
        );

        let dune = || {
            vec![
                movie("tt0087182", "Dune", 1984),
                movie("tt1160419", "Dune", 2021),
            ]
        };
        assert_eq!(matched(dune(), "Dune.mkv"), "? tt0087182 tt1160419");
        assert_eq!(matched(dune(), "Dune.1984.720p.mkv"), "tt0087182");
        // One year off is another title until somebody says otherwise.
        assert!(matched(dune(), "Dune.2020.mkv").starts_with('?'));

        // Titles that only contain the name are suggestions at most.
        assert_eq!(
            matched(
                vec![
                    series("tt9000001", "Good Omens: Behind the Scenes", 2019, &[6]),
                    series("tt1869454", "Good Omens", 2019, &[6, 6]),
                ],
                "Good.Omens.S01E03.1080p.mkv"
            ),
            "tt1869454 1x3"
        );
        assert_eq!(
            matched(
                vec![series(
                    "tt9000001",
                    "Good Omens: Behind the Scenes",
                    2019,
                    &[6]
                )],
                "Good.Omens.S01E03.1080p.mkv"
            ),
            "? tt9000001"
        );

        let japanese = "[SubsPlease] Sousou no Frieren - 08 (1080p).mkv";
        let mut frieren = series("tt22248376", "Frieren: Beyond Journey's End", 2023, &[28]);
        frieren.aliases = &["Sousou no Frieren"];
        assert_eq!(matched(vec![frieren], japanese), "tt22248376 1x8");
        // Nothing is said about the other name: no guess.
        assert_eq!(
            matched(
                vec![series(
                    "tt22248376",
                    "Frieren: Beyond Journey's End",
                    2023,
                    &[28]
                )],
                japanese
            ),
            "?"
        );
    }

    #[test]
    fn title_in_the_library_does_not_end_the_search() {
        let mut world = World::new(vec![
            series("tt0077001", "Battlestar Galactica", 1978, &[24]),
            series("tt0407362", "Battlestar Galactica", 2003, &[13]),
        ]);
        world.library.push(LibraryEntry {
            id: "tt0077001".into(),
            type_: "series".into(),
            name: "Battlestar Galactica".into(),
            year: "1978".into(),
            poster_url: String::new(),
            background_url: String::new(),
            genres: Vec::new(),
            description: String::new(),
            categories: Vec::new(),
            watch_status: WatchStatus::Auto,
            imported_tracking_status: None,
            added_at_secs: 0,
        });
        let mut rows = files(&["Battlestar Galactica S01E01.mkv"]);
        world.run(&mut rows, false);
        assert_eq!(shown(&rows[0]), "? tt0077001 tt0407362");
    }

    #[test]
    fn half_of_the_files_must_fit() {
        let wrong = || vec![series("tt0000101", "Pilot Show", 2010, &[2])];
        let mut rows = files(&[
            "Pilot Show/Pilot Show S01E01.mkv",
            "Pilot Show/Pilot Show S03E07.mkv",
            "Pilot Show/Pilot Show S03E08.mkv",
        ]);
        World::new(wrong()).run(&mut rows, false);
        assert!(rows.iter().all(|row| shown(row) == "? tt0000101"));

        // One unknown special does not spoil the season.
        let mut rows = files(&[
            "Pilot Show/Pilot Show S01E01.mkv",
            "Pilot Show/Pilot Show S01E02.mkv",
            "Pilot Show/Pilot Show S01E03.mkv",
        ]);
        World::new(wrong()).run(&mut rows, false);
        let all: Vec<String> = rows.iter().map(shown).collect();
        assert_eq!(all, ["tt0000101 1x1", "tt0000101 1x2", "? tt0000101"]);
    }

    #[test]
    fn only_the_title_is_asked_for_and_not_again_at_once() {
        let mut world = World::new(vec![series("tt0000101", "Pilot Show", 2010, &[2])]);
        let mut rows = files(&[
            "Private/Pilot Show/Pilot.Show.S01E01.1080p-GROUP.mkv",
            "Private/Pilot Show/Pilot.Show.S01E02.1080p-GROUP.mkv",
        ]);
        world.run(&mut rows, false);
        assert_eq!(shown(&rows[1]), "tt0000101 1x2");
        let asked = world.asked.borrow().join("\n");
        assert!(!asked.contains("GROUP") && !asked.contains("Private") && !asked.contains("mkv"));
        assert!(world.asked() <= MAX_REQUESTS, "one show, not one per file");
        world.run(&mut rows, false);
        assert_eq!(world.asked(), 0, "nothing new, nothing to ask");
    }

    #[test]
    fn failed_search_waits_and_tries_again_later() {
        let mut world = World::new(vec![series("tt0000101", "Pilot Show", 2010, &[2])]);
        let mut rows = files(&["Pilot.Show.S01E01.mkv"]);
        world.broken.set(true);
        world.run(&mut rows, false);
        assert_eq!(shown(&rows[0]), "none", "no answer is not an answer");
        assert!(world.asked() > 0);
        world.broken.set(false);
        world.now += 60;
        world.run(&mut rows, false);
        assert_eq!(world.asked(), 0, "too early");
        world.now += 60 * 60;
        world.run(&mut rows, false);
        assert_eq!(shown(&rows[0]), "tt0000101 1x1");

        // "Scan now" does not wait.
        let mut rows = files(&["Pilot.Show.S01E01.mkv"]);
        world.lookups.clear();
        world.broken.set(true);
        world.run(&mut rows, false);
        world.broken.set(false);
        world.run(&mut rows, true);
        assert_eq!(shown(&rows[0]), "tt0000101 1x1");
    }

    fn print(byte: u8) -> Print {
        Print::read(&mut std::io::Cursor::new(vec![byte; 64])).unwrap()
    }

    #[test]
    fn choice_survives_a_scan_and_a_move() {
        let mut world = World::new(vec![
            series("tt0290978", "The Office", 2001, &[6, 6]),
            series("tt0386676", "The Office", 2005, &[6, 22]),
        ]);
        let paths = [
            "The Office/Season 2/The Office - 2x01.mkv",
            "The Office/Season 2/The Office - 2x02.mkv",
        ];
        let mut rows = files(&paths);
        world.run(&mut rows, false);
        let title = match &rows[0].link {
            Link::Suggested { titles } => titles[1].clone(),
            _ => panic!("not a choice"),
        };
        let group = group_id("folder", &rows[0]);
        world.choices.pick_group(
            &group,
            Pick::Title {
                title,
                season: None,
            },
            vec![print(1)],
        );
        world.run(&mut rows, false);
        assert_eq!(shown(&rows[1]), "tt0386676 2x2");
        assert!(matches!(rows[1].link, Link::User { .. }));

        // A new scan starts without links, and "Scan now" asks for everything.
        let mut rows = files(&paths);
        world.run(&mut rows, true);
        assert_eq!(shown(&rows[1]), "tt0386676 2x2");
        // A new file of the same show follows the choice.
        let mut rows = files(&[paths[0], paths[1], "The Office/The Office - 2x03.mkv"]);
        world.run(&mut rows, false);
        assert_eq!(shown(&rows[2]), "tt0386676 2x3");

        // The folder was renamed.
        let mut moved = files(&[
            "Comedy/The Office/Season 2/The Office - 2x01.mkv",
            "Comedy/The Office/Season 2/The Office - 2x02.mkv",
        ]);
        assert!(
            world
                .choices
                .follow_moves(&[("folder", &moved)], |_, file| Ok(print(
                    if file.rel.contains("2x01") { 1 } else { 2 }
                )))
        );
        world.run(&mut moved, false);
        assert_eq!(shown(&moved[1]), "tt0386676 2x2");
        assert_eq!(groups("folder", &moved).len(), 1);
    }

    #[test]
    fn single_file_gets_only_a_title_that_is_certain() {
        let library = |rows: &[(&str, &str, u16)]| -> Vec<Candidate> {
            rows.iter()
                .map(|(id, name, year)| Candidate {
                    title: TitleRef {
                        media_type: "movie".into(),
                        title_id: (*id).into(),
                        title: (*name).into(),
                        year: Some(*year),
                        ..Default::default()
                    }
                    .with_own_id(),
                    aliases: Vec::new(),
                })
                .collect()
        };
        let saved = |_: &str, _: &str| None;
        let known = |path: &str, rows: &[(&str, &str, u16)]| {
            known_title(
                &nova_local_media::parse(path).unwrap(),
                &library(rows),
                &saved,
            )
            .map(|to| to.title.title_id)
        };
        let dune = [("tt0087182", "Dune", 1984)];
        assert_eq!(known("Dune.1984.mkv", &dune).as_deref(), Some("tt0087182"));
        // Without a year it can be another one, and nobody is asked.
        assert_eq!(known("Dune.mkv", &dune), None);
        assert_eq!(known("Dune.2021.mkv", &dune), None);
        assert_eq!(known("VID_20240612_181455.mp4", &dune), None);
    }

    #[test]
    fn undone_title_does_not_come_back() {
        let mut world = World::new(vec![movie("tt0087182", "Dune", 1984)]);
        let mut rows = files(&["Dune.mkv"]);
        world.run(&mut rows, false);
        let Link::Auto { to, why } = rows[0].link.clone() else {
            panic!("not matched");
        };
        assert_eq!(why, Why::OnlyTitle);
        world.choices.undo_file(&rows[0].id, &to.title, None);
        world.lookups.clear();
        world.run(&mut rows, false);
        assert!(matches!(rows[0].link, Link::Suggested { .. }));
        world.run(&mut rows, true);
        assert!(rows[0].link.attached().is_none());

        // Ignored files are never looked up.
        world.choices.pick_file(&rows[0].id, Pick::Ignore, None);
        world.asked();
        world.run(&mut rows, true);
        assert_eq!(shown(&rows[0]), "ignored");
        assert_eq!(world.asked(), 0);
    }
}
