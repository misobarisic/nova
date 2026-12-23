//! Settings → Your folders: the folder rows, "Needs your choice", and the page
//! where the user chooses a title for files.
use super::local_folders::{Job, file_at, shown_name};
use super::local_match::{self, Finder};
use super::own_files::OwnFile;
use super::*;
use crate::{LocalChoiceRow, LocalFolderRow, LocalFoldersBridge, LocalResultRow};
use nova_local_media::choices::{self, Pick, Print, Verdict};
use nova_local_media::decide::{Episode, EpisodeList, Search};
use nova_local_media::{
    EpisodeNo, EpisodeRef, Folder, FolderIndex, FolderState, Kind, Link, LocalFile, Parsed, Place,
    TitleKind, TitleRef, parse::show_dir, title_key,
};
use slint::ModelRc;

/// Rows on "Needs your choice". A folder of 20,000 unknown files must not make
/// a page of thousands of rows; those that are done make room for the next.
const MAX_CHOICES: usize = 100;
const MAX_RESULTS: usize = 12;
/// Prints that let the choice for a folder follow it when it moves.
const GROUP_PRINTS: usize = 3;

/// The files a title is chosen for.
#[derive(Clone, PartialEq, Eq)]
enum Target {
    /// Files of one folder that share a title: folder id, group id.
    Group(String, String),
    /// One file, from the stream list.
    File(String),
    /// The file that was opened alone and has no title.
    Opened(Box<Opened>),
}

#[derive(Clone, PartialEq, Eq)]
struct Opened {
    file: OwnFile,
    print: Print,
}

impl Opened {
    /// Choices of single files are kept under an id that no folder uses. The
    /// print finds them again, also inside a folder that is added later.
    fn choice_id(&self) -> String {
        format!("opened:{}:{}", self.print.size, self.print.hash)
    }
}

#[derive(Clone)]
struct ResultItem {
    title: TitleRef,
    poster: String,
    /// `None` while Nova looks; `Some(None)` when nobody has the list.
    episodes: Option<Option<Vec<Episode>>>,
}

struct Match {
    target: Target,
    /// The names, for the fit of each title.
    parsed: Vec<Parsed>,
    results: Vec<ResultItem>,
    /// The user picked a row, so Nova no longer picks one.
    touched: bool,
}

/// Rows made from the indexes. They change far less often than the page is
/// published while a folder is read.
#[derive(Default)]
struct Rows {
    revision: u64,
    matched: HashMap<String, usize>,
    titles: HashMap<String, Vec<TitleRef>>,
    choices: Vec<LocalChoiceRow>,
    ignored: usize,
}

#[derive(Default)]
pub(super) struct State {
    rows: Option<Rows>,
    open: Option<Match>,
    /// Counts openings and searches: an older answer is dropped.
    serial: u64,
    /// The title page was asked for before Settings shows it.
    keep_open: bool,
}

fn file_name(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

/// "The Office", or the file name when there is no title.
fn group_name(file: &LocalFile) -> String {
    if file.parsed.title.is_empty() {
        file_name(&file.rel).to_owned()
    } else {
        file.parsed.title.clone()
    }
}

/// "The Office / Season 2": the show's folder, and the season folder when all
/// files are in the same one.
fn place_name(folder: &Folder, files: &[&LocalFile]) -> String {
    let Some(first) = files.first() else {
        return shown_name(folder);
    };
    let parent = |file: &LocalFile| {
        file.rel
            .rsplit_once('/')
            .map(|(dir, _)| dir.to_owned())
            .unwrap_or_default()
    };
    let own = parent(first);
    let dir = if files.iter().all(|file| parent(file) == own) {
        own
    } else {
        show_dir(&first.rel, first.parsed.kind).to_owned()
    };
    if dir.is_empty() {
        shown_name(folder)
    } else {
        dir.replace('/', " / ")
    }
}

fn choice_note(files: usize, file: &LocalFile, titles: &[TitleRef]) -> String {
    let key = title_key(&file.parsed.title);
    let folder = file.parsed.folder_title.as_deref().map(title_key);
    let same: Vec<bool> = titles
        .iter()
        .filter(|title| {
            let own = title_key(&title.title);
            own == key || Some(&own) == folder.as_ref()
        })
        .map(|title| TitleKind::from_media_type(&title.media_type) == TitleKind::Movie)
        .collect();
    let movie = same
        .first()
        .copied()
        .filter(|first| same.iter().all(|other| other == first));
    text::video_choice_note(files, titles.len(), same.len(), movie)
}

fn read_rows(folders: &[Folder], indexes: &HashMap<String, Arc<FolderIndex>>) -> Rows {
    let mut rows = Rows::default();
    let mut choices: Vec<(String, LocalChoiceRow)> = Vec::new();
    for folder in folders {
        let Some(index) = indexes.get(&folder.id) else {
            continue;
        };
        let mut titles: Vec<TitleRef> = Vec::new();
        let mut seen = HashSet::new();
        let mut matched = 0;
        for file in &index.files {
            match &file.link {
                Link::Ignored => rows.ignored += 1,
                link => {
                    if let Some(to) = link.attached() {
                        matched += 1;
                        if seen.insert((&to.title.media_type, &to.title.title_id)) {
                            titles.push(to.title.clone());
                        }
                    }
                }
            }
        }
        rows.matched.insert(folder.id.clone(), matched);
        rows.titles.insert(folder.id.clone(), titles);
        // Files of a drive that is not there cannot be judged by their names
        // alone, and the row would do nothing the user can see.
        if folder.state == FolderState::NotConnected {
            continue;
        }
        for (group, members) in choices::groups(&folder.id, &index.files) {
            let open: Vec<&LocalFile> = members
                .iter()
                .map(|&at| &index.files[at])
                .filter(|file| matches!(file.link, Link::Suggested { .. }))
                .collect();
            let Some(first) = open.first() else { continue };
            // A phone holds hundreds of clips that belong to no title.
            if folder.place == Place::DeviceVideos && first.parsed.title.is_empty() {
                continue;
            }
            let Link::Suggested { titles } = &first.link else {
                continue;
            };
            let name = group_name(first);
            choices.push((
                name.to_lowercase(),
                LocalChoiceRow {
                    id: format!("{}:{group}", folder.id).into(),
                    name: name.into(),
                    note: choice_note(open.len(), first, titles).into(),
                },
            ));
        }
    }
    choices.sort_by(|a, b| a.0.cmp(&b.0));
    choices.truncate(MAX_CHOICES);
    rows.choices = choices.into_iter().map(|(_, row)| row).collect();
    rows
}

/// Change only the rows that differ: a new model would drop hover and focus
/// several times a second during a scan.
fn set_rows<T: Clone + PartialEq + 'static>(
    current: ModelRc<T>,
    rows: Vec<T>,
    set: impl FnOnce(ModelRc<T>),
) {
    match current.as_any().downcast_ref::<VecModel<T>>() {
        Some(model) if model.row_count() == rows.len() => {
            for (at, row) in rows.into_iter().enumerate() {
                if model.row_data(at).as_ref() != Some(&row) {
                    model.set_row_data(at, row);
                }
            }
        }
        _ => set(ModelRc::new(VecModel::from(rows))),
    }
}

/// How many files the title has. `None` when that cannot be said.
fn fitting(item: &ResultItem, parsed: &[Parsed], season: Option<u32>) -> Option<usize> {
    if TitleKind::from_media_type(&item.title.media_type) == TitleKind::Movie {
        return Some(parsed.len());
    }
    let episodes = item.episodes.as_ref()?.as_ref()?;
    let list = EpisodeList::new(episodes, &parsed.iter().collect::<Vec<_>>());
    Some(
        parsed
            .iter()
            .filter(|parsed| choices::fit_picked(&item.title, season, parsed, &list).is_some())
            .count(),
    )
}

fn result_row(item: &ResultItem, parsed: &[Parsed], season: Option<u32>) -> LocalResultRow {
    let movie = TitleKind::from_media_type(&item.title.media_type) == TitleKind::Movie;
    let kind = text::tr(if movie { "Movie" } else { "Series" });
    LocalResultRow {
        title: item.title.title.clone().into(),
        note: match item.title.year {
            Some(year) => format!("{kind}, {year}"),
            None => kind.to_owned(),
        }
        .into(),
        fit: if movie {
            String::new()
        } else {
            match (&item.episodes, fitting(item, parsed, season)) {
                (Some(None), _) => text::tr("Episode list not available").to_owned(),
                (_, Some(fit)) => text::videos_fit(fit, parsed.len()),
                _ => String::new(),
            }
        }
        .into(),
        poster: Image::default(),
    }
}

fn positive(value: i32) -> Option<u32> {
    u32::try_from(value).ok().filter(|value| *value > 0)
}

impl Bridge {
    pub(super) fn wire_local_page(&self) {
        let Some(app) = self.app() else { return };
        let page = app.global::<LocalFoldersBridge>();
        macro_rules! on {
            ($callback:ident, |$bridge:ident $(, $arg:ident)*| $body:expr) => {{
                let $bridge = self.clone();
                page.$callback(move |$($arg),*| $body);
            }};
        }
        on!(on_opened, |bridge| {
            // The page is being built: it must not change under it.
            let bridge = bridge.clone();
            slint::Timer::single_shot(Duration::ZERO, move || bridge.local_page_opened());
        });
        on!(on_open_file, |bridge| bridge.open_video_file());
        on!(on_add_folder, |bridge| bridge.add_video_folder());
        on!(on_stop_scan, |bridge| bridge.stop_folder_scan());
        on!(on_toggle_actions, |bridge, id| bridge
            .toggle_folder_actions(&id));
        on!(on_scan_folder, |bridge, id| {
            bridge.toggle_folder_actions("");
            bridge.start_local_job(Job {
                folders: Some(vec![id.to_string()]),
                scan: true,
                manual: true,
            });
        });
        #[cfg(target_os = "android")]
        on!(on_allow_folder, |bridge, id| {
            bridge.toggle_folder_actions("");
            bridge.allow_video_folder(&id);
        });
        #[cfg(target_os = "android")]
        on!(on_show_device_videos, |bridge, on| {
            bridge.toggle_folder_actions("");
            bridge.show_device_videos(on);
        });
        on!(on_add_to_library, |bridge, id| {
            bridge.toggle_folder_actions("");
            bridge.add_matched_to_library(&id);
        });
        on!(on_remove_folder, |bridge, id| {
            bridge.toggle_folder_actions("");
            bridge.remove_video_folder(&id);
        });
        on!(on_show_ignored, |bridge| bridge.stop_ignoring_files());
        on!(on_open_match, |bridge, id| {
            if let Some((folder, group)) = id.split_once(':') {
                bridge.open_match(Target::Group(folder.to_owned(), group.to_owned()));
            }
        });
        on!(on_close_match, |bridge| bridge.close_match());
        on!(on_search, |bridge, query| bridge.search_match(&query));
        on!(on_pick, |bridge, row| bridge.pick_match(row));
        on!(on_step_season, |bridge, by| bridge.step_match(by, true));
        on!(on_step_episode, |bridge, by| bridge.step_match(by, false));
        on!(on_use_title, |bridge| bridge.use_match());
        on!(on_ignore_files, |bridge| bridge.ignore_match());
        on!(on_undo_match, |bridge| bridge.undo_match());
        self.publish_local_folders();
    }

    fn local_page_opened(&self) {
        let keep = std::mem::take(&mut self.shared.lock().unwrap().local_folders.page.keep_open);
        if !keep {
            self.close_match();
        }
        self.toggle_folder_actions("");
        self.scan_stale_folders();
    }

    /// Show the folders as they are now. UI thread.
    pub(super) fn publish_local_folders(&self) {
        let Some(app) = self.app() else { return };
        let page = app.global::<LocalFoldersBridge>();
        let offered = !profile_policy::restricted();
        page.set_offered(offered);
        page.set_on_android(cfg!(target_os = "android"));
        page.set_device_videos(
            self.shared
                .lock()
                .unwrap()
                .local_folders
                .folders
                .iter()
                .any(|folder| folder.place == Place::DeviceVideos),
        );
        let now = now_secs();
        let (folders, choices, ignored) = {
            let mut state = self.shared.lock().unwrap();
            let state = &mut *state;
            let local = &mut state.local_folders;
            if local
                .page
                .rows
                .as_ref()
                .is_none_or(|rows| rows.revision != local.revision)
            {
                let mut rows = read_rows(&local.folders, &local.indexes);
                rows.revision = local.revision;
                local.page.rows = Some(rows);
            }
            let known: HashSet<(&str, &str)> = state
                .entries
                .iter()
                .map(|entry| (entry.type_.as_str(), entry.id.as_str()))
                .collect();
            let rows = local.page.rows.as_ref().unwrap();
            let folders: Vec<LocalFolderRow> = local
                .folders
                .iter()
                .map(|folder| {
                    let files = local
                        .indexes
                        .get(&folder.id)
                        .map_or(0, |index| index.files.len());
                    let matched = rows.matched.get(&folder.id).copied().unwrap_or(0);
                    let scanning = local.scanning(&folder.id);
                    let missing = match folder.state {
                        FolderState::NotConnected => Some("Not connected"),
                        FolderState::NoPermission => {
                            Some("Nova is not allowed to read this folder.")
                        }
                        _ => None,
                    };
                    let counts = text::video_folder_status(
                        files,
                        matched,
                        (folder.scanned_at > 0).then(|| now.saturating_sub(folder.scanned_at)),
                    );
                    let (status, note) = match missing {
                        _ if scanning => (text::video_folder_scanning(local.found), String::new()),
                        Some(status) if files > 0 => (
                            text::tr(status).to_owned(),
                            text::video_folder_missing(files),
                        ),
                        Some(status) => (text::tr(status).to_owned(), String::new()),
                        None if folder.state == FolderState::TooManyFiles => {
                            (counts, text::video_folder_large(files))
                        }
                        None => (counts, String::new()),
                    };
                    LocalFolderRow {
                        id: folder.id.clone().into(),
                        name: shown_name(folder).into(),
                        place: match &folder.place {
                            Place::Path { path } => path.to_string_lossy().into_owned(),
                            Place::Tree { uri } => nova_local_media::documents::shown_place(uri),
                            _ => String::new(),
                        }
                        .into(),
                        status: status.into(),
                        note: note.into(),
                        warning: missing.is_some() && !scanning,
                        // Only Android lets the user give access here.
                        denied: cfg!(target_os = "android")
                            && folder.state == FolderState::NoPermission,
                        scanning,
                        new_titles: rows.titles.get(&folder.id).map_or(0, |titles| {
                            titles
                                .iter()
                                .filter(|title| {
                                    !known.contains(&(
                                        title.media_type.as_str(),
                                        title.title_id.as_str(),
                                    ))
                                })
                                .count() as i32
                        }),
                    }
                })
                .collect();
            (folders, rows.choices.clone(), rows.ignored)
        };
        // Names of files have no age rating.
        let (folders, choices, ignored) = if offered {
            (folders, choices, ignored)
        } else {
            (Vec::new(), Vec::new(), 0)
        };
        let open = page.get_actions_for();
        set_rows(page.get_folders(), folders.clone(), |rows| {
            page.set_folders(rows)
        });
        set_rows(page.get_choices(), choices, |rows| page.set_choices(rows));
        page.set_ignored(text::ignored_videos(ignored).into());
        let at = folders
            .iter()
            .position(|folder| !open.is_empty() && folder.id == open && !folder.scanning);
        page.set_actions_index(at.map_or(-1, |at| at as i32));
        page.set_actions_count(at.map_or(0, |at| if folders[at].new_titles > 0 { 3 } else { 2 }));
        if !page.get_match_open() {
            page.set_kb(page.get_kb().min(page.invoke_row_count() - 1).max(0));
        }
    }

    /// Open or close the actions below a folder; empty closes them.
    fn toggle_folder_actions(&self, id: &str) {
        let Some(app) = self.app() else { return };
        let page = app.global::<LocalFoldersBridge>();
        let open = if page.get_actions_for() == id { "" } else { id };
        page.set_actions_for(open.into());
        page.set_remove_armed(false);
        self.publish_local_folders();
    }

    /// Put the matched titles of a folder into My Library. Only on request.
    fn add_matched_to_library(&self, folder: &str) {
        let (titles, installed) = {
            let state = self.shared.lock().unwrap();
            let titles = state
                .local_folders
                .page
                .rows
                .as_ref()
                .and_then(|rows| rows.titles.get(folder).cloned())
                .unwrap_or_default();
            (titles, state.installed.clone())
        };
        let titles: Vec<TitleRef> = titles
            .into_iter()
            .filter(|title| !self.library_contains(&title.media_type, &title.title_id))
            .collect();
        if titles.is_empty() || !self.require_profile_management() {
            return;
        }
        let bridge = self.clone();
        profiles::thread::spawn(move || {
            // Posters and descriptions come with the title's own page; without
            // an answer the title is added with its name and year.
            let previews: Vec<MetaPreview> =
                with_finder(&installed, &[], &AtomicBool::new(false), |finder| {
                    titles
                        .iter()
                        .map(|title| {
                            finder.next_show();
                            finder
                                .detail(&title.media_type, &title.title_id)
                                .map(|detail| detail.preview.clone())
                                .unwrap_or_else(|| MetaPreview {
                                    id: title.title_id.clone(),
                                    type_: title.media_type.clone(),
                                    name: title.title.clone(),
                                    release_info: title.year.map(|year| year.to_string().into()),
                                    ..Default::default()
                                })
                        })
                        .collect()
                });
            let _ = profiles::invoke_from_event_loop(move || {
                bridge.add_previews_to_library(&previews);
                bridge.publish_local_folders();
            });
        });
    }

    fn stop_ignoring_files(&self) {
        let folders = self.change_links(|choices, file, group| {
            if file.link != Link::Ignored {
                return false;
            }
            choices.stop_ignoring(&file.id, group);
            file.link = Link::None;
            true
        });
        self.start_local_job(Job {
            folders: Some(folders),
            scan: false,
            manual: false,
        });
    }

    /// Change choices and rows together, save both and show the result.
    /// Returns the folders that changed.
    fn change_links(
        &self,
        mut change: impl FnMut(&mut choices::Choices, &mut LocalFile, &str) -> bool,
    ) -> Vec<String> {
        let mut changed = Vec::new();
        {
            let mut state = self.shared.lock().unwrap();
            let local = &mut state.local_folders;
            let ids: Vec<String> = local.folders.iter().map(|row| row.id.clone()).collect();
            for id in ids {
                let Some(mut index) = local.indexes.get(&id).cloned() else {
                    continue;
                };
                let groups = choices::groups(&id, &index.files);
                let mut any = false;
                for (group, members) in groups {
                    for at in members {
                        let files = &mut Arc::make_mut(&mut index).files;
                        any |= change(&mut local.choices, &mut files[at], &group);
                    }
                }
                if any {
                    local.set_index(&id, index);
                    changed.push(id);
                }
            }
            local.choices_changed();
        }
        self.save_choices();
        for id in &changed {
            self.save_index_later(id);
        }
        self.local_files_changed();
        changed
    }

    /// "Wrong episode?" on a stream row.
    pub(super) fn open_match_for_file(&self, file: &str) {
        let Some(app) = self.app() else { return };
        if !app.global::<LocalFoldersBridge>().get_offered() {
            return;
        }
        self.shared.lock().unwrap().local_folders.page.keep_open = true;
        self.open_match(Target::File(file.to_owned()));
        app.set_modal_visible(false);
        self.modal_closed();
        app.invoke_more_bridge_settings_section_picked(21);
    }

    /// "Choose title" for a file that was opened alone.
    pub(super) fn open_match_for_opened(&self, file: OwnFile, print: Print) {
        let Some(app) = self.app() else { return };
        self.shared.lock().unwrap().local_folders.page.keep_open = true;
        self.open_match(Target::Opened(Box::new(Opened { file, print })));
        app.set_modal_visible(false);
        self.modal_closed();
        app.invoke_more_bridge_settings_section_picked(21);
    }

    /// Folder, files and group of what the title page is about.
    fn target_files(&self, target: &Target) -> Option<(Folder, Vec<LocalFile>, String, usize)> {
        let state = self.shared.lock().unwrap();
        let local = &state.local_folders;
        match target {
            Target::Group(folder, group) => {
                let folder = local.folders.iter().find(|row| row.id == *folder)?;
                let index = local.indexes.get(&folder.id)?;
                let members = choices::groups(&folder.id, &index.files).remove(group)?;
                let all = members.len();
                let files: Vec<LocalFile> = members
                    .into_iter()
                    .map(|at| &index.files[at])
                    .filter(|file| matches!(file.link, Link::Suggested { .. }))
                    .cloned()
                    .collect();
                (!files.is_empty()).then(|| (folder.clone(), files, group.clone(), all))
            }
            Target::File(id) => {
                let (folder, file) = local.file(id)?;
                let group = choices::group_id(&folder.id, file);
                let all = choices::groups(&folder.id, &local.indexes.get(&folder.id)?.files)
                    .get(&group)
                    .map_or(1, Vec::len);
                Some((folder.clone(), vec![file.clone()], group, all))
            }
            Target::Opened(opened) => {
                let rel = opened.file.rel.clone();
                let file = LocalFile {
                    id: opened.choice_id(),
                    parsed: nova_local_media::parse(&rel).unwrap_or_default(),
                    rel,
                    ..Default::default()
                };
                Some((Folder::default(), vec![file], String::new(), 1))
            }
        }
    }

    fn open_match(&self, target: Target) {
        let Some(app) = self.app() else { return };
        let page = app.global::<LocalFoldersBridge>();
        let Some((folder, files, _, all)) = self.target_files(&target) else {
            self.publish_local_folders();
            return;
        };
        let one = !matches!(target, Target::Group(..));
        page.set_can_ignore(!matches!(target, Target::Opened(_)));
        let refs: Vec<&LocalFile> = files.iter().collect();
        page.set_match_label(text::videos_in(files.len(), &place_name(&folder, &refs)).into());
        page.set_match_files(ModelRc::new(VecModel::from(
            files
                .iter()
                .take(2)
                .map(|file| SharedString::from(file_name(&file.rel)))
                .collect::<Vec<_>>(),
        )));
        page.set_match_more(text::and_more(files.len().saturating_sub(2)).into());
        // A wrong file name is no use as a search text when there is no title.
        let query = files[0].parsed.title.clone();
        page.set_match_query(query.clone().into());
        page.set_season(0);
        page.set_episode(0);
        page.set_season_offered(false);
        page.set_episode_offered(false);
        page.set_folder_offered(!one || all > 1);
        page.set_whole_folder(!one);
        page.set_can_undo(files.iter().any(|file| file.link.attached().is_some()));
        page.set_kb(0);
        self.shared.lock().unwrap().local_folders.page.open = Some(Match {
            target,
            parsed: files.iter().map(|file| file.parsed.clone()).collect(),
            results: Vec::new(),
            touched: false,
        });
        page.set_match_open(true);
        self.search_match(&query);
    }

    fn close_match(&self) {
        {
            let mut state = self.shared.lock().unwrap();
            state.local_folders.page.open = None;
            state.local_folders.page.serial += 1;
        }
        let Some(app) = self.app() else { return };
        let page = app.global::<LocalFoldersBridge>();
        if page.get_match_open() {
            page.set_match_open(false);
            page.set_searching(false);
            page.set_kb(
                page.invoke_choice_row(0)
                    .min(page.invoke_row_count() - 1)
                    .max(0),
            );
        }
        page.set_results(ModelRc::default());
    }

    /// The titles Nova already found, then a search for `query`.
    fn search_match(&self, query: &str) {
        let Some(app) = self.app() else { return };
        let page = app.global::<LocalFoldersBridge>();
        let query = query.trim().to_owned();
        let (serial, target, installed, entries) = {
            let mut state = self.shared.lock().unwrap();
            let local = &mut state.local_folders;
            let Some(open) = &mut local.page.open else {
                return;
            };
            open.results.clear();
            open.touched = false;
            let target = open.target.clone();
            local.page.serial += 1;
            (
                local.page.serial,
                target,
                state.installed.clone(),
                state.entries.clone(),
            )
        };
        page.set_selected(-1);
        page.set_results(ModelRc::default());
        page.set_search_note(text::tr("No title found.").into());
        page.set_searching(!query.is_empty());
        self.refresh_match();
        let Some((_, files, ..)) = self.target_files(&target) else {
            return;
        };
        if query.is_empty() {
            return;
        }
        // Suggestions belong to the name of the file, not to another search.
        let known: Vec<TitleRef> = match &files[0].link {
            Link::Suggested { titles } if files[0].parsed.title == query => titles.clone(),
            _ => Vec::new(),
        };
        let kind = match files[0].parsed.kind {
            Kind::Movie => TitleKind::Movie,
            _ => TitleKind::Series,
        };
        let bridge = self.clone();
        profiles::thread::spawn(move || {
            let cancel = AtomicBool::new(false);
            let library = local_match::library(&entries);
            with_finder(&installed, &library, &cancel, |finder| {
                finder.next_show();
                let (found, search) = finder.search(std::slice::from_ref(&query), kind);
                let mut results: Vec<ResultItem> = Vec::new();
                let key = title_key(&query);
                let own = library
                    .iter()
                    .filter(|row| title_key(&row.title.title) == key)
                    .map(|row| row.title.clone());
                // Posters come with the search, so its rows stand in for the
                // same title from the other lists.
                let rows = known
                    .into_iter()
                    .chain(own)
                    .map(|title| (title, String::new()))
                    .chain(
                        found
                            .into_iter()
                            .map(|row| (row.candidate.title, row.poster)),
                    );
                for (title, poster) in rows {
                    if TitleKind::from_media_type(&title.media_type) == TitleKind::Other {
                        continue;
                    }
                    let at = results.iter().position(|row| {
                        row.title.media_type == title.media_type && row.title.is_same(&title)
                    });
                    match at {
                        Some(at) if results[at].poster.is_empty() => results[at].poster = poster,
                        Some(_) => {}
                        None if results.len() < MAX_RESULTS => results.push(ResultItem {
                            episodes: (TitleKind::from_media_type(&title.media_type)
                                == TitleKind::Movie)
                                .then(|| Some(Vec::new())),
                            title,
                            poster,
                        }),
                        None => {}
                    }
                }
                let titles: Vec<TitleRef> = results.iter().map(|row| row.title.clone()).collect();
                let failed = search == Search::Failed;
                let shown = bridge.clone();
                let _ = profiles::invoke_from_event_loop(move || {
                    shown.show_results(serial, results, failed);
                });
                for (at, title) in titles.iter().enumerate() {
                    let left = {
                        let state = bridge.shared.lock().unwrap();
                        state.local_folders.page.serial != serial
                    };
                    if left {
                        return;
                    }
                    if TitleKind::from_media_type(&title.media_type) == TitleKind::Movie {
                        continue;
                    }
                    finder.next_show();
                    let episodes = finder.episode_list(title);
                    let shown = bridge.clone();
                    let _ = profiles::invoke_from_event_loop(move || {
                        shown.show_episodes(serial, at, episodes);
                    });
                }
            });
        });
    }

    fn show_results(&self, serial: u64, results: Vec<ResultItem>, failed: bool) {
        let Some(app) = self.app() else { return };
        let page = app.global::<LocalFoldersBridge>();
        let posters: Vec<(usize, String)> = results
            .iter()
            .enumerate()
            .filter(|(_, row)| !row.poster.is_empty())
            .map(|(at, row)| (at, row.poster.clone()))
            .collect();
        {
            let mut state = self.shared.lock().unwrap();
            let state = &mut state.local_folders.page;
            if state.serial != serial {
                return;
            }
            let Some(open) = &mut state.open else { return };
            page.set_results(ModelRc::new(VecModel::from(
                results
                    .iter()
                    .map(|row| result_row(row, &open.parsed, None))
                    .collect::<Vec<_>>(),
            )));
            open.results = results;
        }
        page.set_searching(false);
        page.set_search_note(
            text::tr(if failed {
                "Nova could not search now. Check your connection and addons."
            } else {
                "No title found."
            })
            .into(),
        );
        self.refresh_match();
        for (at, url) in posters {
            let bridge = self.clone();
            net::fetch_image(url, Some(DISPLAY_POSTER_SIDE), move |pixels| {
                let Some(pixels) = pixels else { return };
                let _ = profiles::invoke_from_event_loop(move || {
                    if bridge.shared.lock().unwrap().local_folders.page.serial != serial {
                        return;
                    }
                    let Some(app) = bridge.app() else { return };
                    let rows = app.global::<LocalFoldersBridge>().get_results();
                    if let Some(mut row) = rows.row_data(at) {
                        row.poster = Image::from_rgba8(pixels);
                        rows.set_row_data(at, row);
                    }
                });
            });
        }
    }

    fn show_episodes(&self, serial: u64, at: usize, episodes: Option<Vec<Episode>>) {
        {
            let mut state = self.shared.lock().unwrap();
            let state = &mut state.local_folders.page;
            if state.serial != serial {
                return;
            }
            if let Some(row) = state
                .open
                .as_mut()
                .and_then(|open| open.results.get_mut(at))
            {
                row.episodes = Some(episodes);
            }
        }
        self.refresh_match();
    }

    fn pick_match(&self, row: i32) {
        let Some(app) = self.app() else { return };
        let page = app.global::<LocalFoldersBridge>();
        if let Some(open) = &mut self.shared.lock().unwrap().local_folders.page.open {
            open.touched = true;
        }
        if page.get_selected() != row {
            page.set_selected(row);
            page.set_season(0);
            page.set_episode(0);
        }
        self.refresh_match();
    }

    /// Season and episode go through what the chosen title has; 0 is "as in
    /// the name".
    fn step_match(&self, by: i32, season: bool) {
        let Some(app) = self.app() else { return };
        let page = app.global::<LocalFoldersBridge>();
        let mut values: Vec<i32> = {
            let state = self.shared.lock().unwrap();
            let Some(episodes) = state
                .local_folders
                .page
                .open
                .as_ref()
                .and_then(|open| open.results.get(page.get_selected().max(0) as usize))
                .and_then(|row| row.episodes.as_ref()?.as_ref())
            else {
                return;
            };
            episodes
                .iter()
                .filter(|row| season || row.season as i32 == page.get_season())
                .map(|row| if season { row.season } else { row.number } as i32)
                .collect()
        };
        values.push(0);
        values.sort_unstable();
        values.dedup();
        let now = if season {
            page.get_season()
        } else {
            page.get_episode()
        };
        let at = values.iter().position(|value| *value == now).unwrap_or(0) as i32;
        let next = values[(at + by).clamp(0, values.len() as i32 - 1) as usize];
        if season {
            page.set_season(next);
            page.set_episode(0);
        } else {
            page.set_episode(next);
        }
        self.refresh_match();
    }

    /// Everything on the title page that follows from the selection.
    fn refresh_match(&self) {
        let Some(app) = self.app() else { return };
        let page = app.global::<LocalFoldersBridge>();
        let season = positive(page.get_season());
        let state = self.shared.lock().unwrap();
        let Some(open) = &state.local_folders.page.open else {
            return;
        };
        let rows = page.get_results();
        for (at, item) in open.results.iter().enumerate() {
            let picked = page.get_selected() == at as i32;
            let fit = result_row(item, &open.parsed, season.filter(|_| picked)).fit;
            if let Some(mut row) = rows.row_data(at)
                && row.fit != fit
            {
                row.fit = fit;
                rows.set_row_data(at, row);
            }
        }
        // Preselect the only title that has everything. With two of them the
        // user decides.
        if !open.touched
            && page.get_selected() < 0
            && open.results.iter().all(|item| item.episodes.is_some())
        {
            let mut full =
                open.results.iter().enumerate().filter(|(_, item)| {
                    fitting(item, &open.parsed, None) == Some(open.parsed.len())
                });
            if let (Some((at, _)), None) = (full.next(), full.next()) {
                page.set_selected(at as i32);
            }
        }
        let Some(item) = usize::try_from(page.get_selected())
            .ok()
            .and_then(|at| open.results.get(at))
        else {
            page.set_can_use(false);
            page.set_season_offered(false);
            page.set_episode_offered(false);
            return;
        };
        let movie = TitleKind::from_media_type(&item.title.media_type) == TitleKind::Movie;
        let listed = matches!(&item.episodes, Some(Some(_)));
        let fit = fitting(item, &open.parsed, season);
        let one = open.parsed.len() == 1;
        let whole = fit.is_some_and(|fit| fit == open.parsed.len());
        page.set_season_offered(
            !movie
                && listed
                && (season.is_some() || !whole || !matches!(open.target, Target::Group(..))),
        );
        page.set_episode_offered(!movie && listed && one && season.is_some());
        page.set_can_use(movie || fit.is_some_and(|fit| fit > 0) || page.get_episode() > 0);
    }

    fn use_match(&self) {
        let Some(app) = self.app() else { return };
        let page = app.global::<LocalFoldersBridge>();
        let season = positive(page.get_season());
        let episode = positive(page.get_episode());
        let whole = page.get_whole_folder() && page.get_folder_offered() && episode.is_none();
        let (target, title, episodes) = {
            let state = self.shared.lock().unwrap();
            let Some(open) = &state.local_folders.page.open else {
                return;
            };
            let Some(item) = usize::try_from(page.get_selected())
                .ok()
                .and_then(|at| open.results.get(at))
            else {
                return;
            };
            (
                open.target.clone(),
                item.title.clone(),
                item.episodes.clone().flatten().unwrap_or_default(),
            )
        };
        let Some((_, files, group, _)) = self.target_files(&target) else {
            self.close_match();
            return;
        };
        let parsed: Vec<Parsed> = if whole {
            // Numbers that count on through the seasons show only in the group.
            let state = self.shared.lock().unwrap();
            let local = &state.local_folders;
            local
                .file(&files[0].id)
                .and_then(|(folder, _)| {
                    let index = local.indexes.get(&folder.id)?;
                    let members = choices::groups(&folder.id, &index.files).remove(&group)?;
                    Some(
                        members
                            .into_iter()
                            .map(|at| index.files[at].parsed.clone())
                            .collect(),
                    )
                })
                .unwrap_or_default()
        } else {
            files.iter().map(|file| file.parsed.clone()).collect()
        };
        let list = EpisodeList::new(&episodes, &parsed.iter().collect::<Vec<_>>());
        let ids: HashSet<&str> = files.iter().map(|file| file.id.as_str()).collect();
        // One exact episode, chosen by hand.
        let exact = season.zip(episode).and_then(|(season, number)| {
            let row = episodes
                .iter()
                .find(|row| row.season == season && row.number == number)?;
            Some(EpisodeRef {
                title: title.clone(),
                episodes: vec![EpisodeNo {
                    video_id: row.video_id.clone(),
                    season,
                    number,
                }],
            })
        });
        if let Target::Opened(opened) = target {
            let to = exact.or_else(|| choices::fit_picked(&title, season, &parsed[0], &list));
            self.close_match();
            if let Some(to) = to {
                self.use_title_for_opened(*opened, to);
            }
            return;
        }
        self.change_links(|choices, file, own| {
            if whole {
                if *own != group {
                    return false;
                }
                // Earlier picks for this title page's own files give way.
                if ids.contains(file.id.as_str()) {
                    choices.files.remove(&file.id);
                }
                choices.pick_group(
                    own,
                    Pick::Title {
                        title: title.clone(),
                        season,
                    },
                    Vec::new(),
                );
                let verdict = choices.find(&file.id, own);
                if matches!(verdict, Verdict::Title { .. }) {
                    choices::apply(&verdict, file, &list);
                }
                return true;
            }
            if !ids.contains(file.id.as_str()) {
                return false;
            }
            let Some(to) = exact
                .clone()
                .or_else(|| choices::fit_picked(&title, season, &file.parsed, &list))
            else {
                return false;
            };
            choices.pick_file(&file.id, Pick::Episode { to: to.clone() }, None);
            file.link = Link::User { to };
            true
        });
        self.close_match();
        self.add_prints(files, group, whole);
    }

    /// Remember the title and go on with the file where it was.
    fn use_title_for_opened(&self, opened: Opened, to: EpisodeRef) {
        {
            let mut state = self.shared.lock().unwrap();
            let local = &mut state.local_folders;
            local.choices.pick_file(
                &opened.choice_id(),
                Pick::Episode { to: to.clone() },
                Some(opened.print.clone()),
            );
            local.choices_changed();
        }
        self.save_choices();
        self.play_file_as(opened.file, &opened.print, &to);
    }

    fn ignore_match(&self) {
        let Some((files, group)) = self.open_target() else {
            return;
        };
        let ids: HashSet<&str> = files.iter().map(|file| file.id.as_str()).collect();
        self.change_links(|choices, file, _| {
            if !ids.contains(file.id.as_str()) {
                return false;
            }
            choices.pick_file(&file.id, Pick::Ignore, None);
            file.link = Link::Ignored;
            true
        });
        self.close_match();
        self.add_prints(files, group, false);
    }

    /// Back to automatic matching, without the title that was wrong.
    fn undo_match(&self) {
        let Some((files, group)) = self.open_target() else {
            return;
        };
        let ids: HashSet<&str> = files.iter().map(|file| file.id.as_str()).collect();
        let folders = self.change_links(|choices, file, own| {
            if !ids.contains(file.id.as_str()) {
                return false;
            }
            let Some(to) = file.link.attached().cloned() else {
                return false;
            };
            // The title of the whole folder would come back at once.
            if matches!(choices.find(&file.id, own), Verdict::Title { .. }) {
                choices.undo_group(own, &to.title, Vec::new());
            }
            choices.undo_file(&file.id, &to.title, None);
            file.link = Link::None;
            true
        });
        self.close_match();
        // Look now, not when a failed lookup would be tried again.
        self.shared
            .lock()
            .unwrap()
            .local_folders
            .lookups
            .remove(&group);
        self.add_prints(files, group, false);
        self.start_local_job(Job {
            folders: Some(folders),
            scan: false,
            manual: false,
        });
    }

    fn open_target(&self) -> Option<(Vec<LocalFile>, String)> {
        let target = self
            .shared
            .lock()
            .unwrap()
            .local_folders
            .page
            .open
            .as_ref()?
            .target
            .clone();
        let (_, files, group, _) = self.target_files(&target)?;
        Some((files, group))
    }

    /// Prints let a choice follow its files. Reading them can wait for a slow
    /// drive, so the choice works before they are there.
    fn add_prints(&self, files: Vec<LocalFile>, group: String, whole: bool) {
        let bridge = self.clone();
        std::thread::spawn(move || {
            let limit = if whole { GROUP_PRINTS } else { usize::MAX };
            let prints: Vec<(String, Print)> = files
                .iter()
                .take(limit)
                .filter_map(|file| {
                    let at = {
                        let state = bridge.shared.lock().unwrap();
                        let (folder, file) = state.local_folders.file(&file.id)?;
                        file_at(folder, file)?
                    };
                    Some((file.id.clone(), at.print().ok()?))
                })
                .collect();
            {
                let mut state = bridge.shared.lock().unwrap();
                let local = &mut state.local_folders;
                if whole {
                    if let Some(choice) = local.choices.groups.get_mut(&group) {
                        choice.prints = prints.into_iter().map(|(_, print)| print).collect();
                    }
                } else {
                    for (id, print) in prints {
                        if let Some(choice) = local.choices.files.get_mut(&id) {
                            choice.prints = vec![print];
                        }
                    }
                }
                local.choices_changed();
            }
            bridge.save_choices();
        });
    }
}

#[cfg(all(test, feature = "desktop"))]
impl Bridge {
    /// Series results without a search, each with the same episode numbers.
    pub(super) fn test_results(&self, ids: &[&str], episodes: &[Video]) {
        let serial = {
            let mut state = self.shared.lock().unwrap();
            state.local_folders.page.serial += 1;
            state.local_folders.page.serial
        };
        let results = ids
            .iter()
            .map(|id| ResultItem {
                title: TitleRef {
                    media_type: "series".into(),
                    title_id: (*id).into(),
                    title: "Mystery".into(),
                    ..Default::default()
                }
                .with_own_id(),
                poster: String::new(),
                episodes: Some(Some(local_match::episodes(episodes))),
            })
            .collect();
        self.show_results(serial, results, false);
    }
}

/// A finder that asks the enabled addons.
fn with_finder<T>(
    installed: &[Installed],
    library: &[nova_local_media::decide::Candidate],
    cancel: &AtomicBool,
    run: impl FnOnce(&Finder<'_>) -> T,
) -> T {
    let sources = local_match::sources(installed);
    let fetch = |url: &str, time: Duration, limit: usize| {
        net::fetch_metadata_bytes(url, time, limit).map_err(|_| ())
    };
    let saved = |media_type: &str, id: &str| read_episodes_cache_for(media_type, id);
    run(&Finder::new(
        &sources,
        library,
        &fetch,
        &saved,
        !profile_policy::restricted(),
        cancel,
    ))
}
