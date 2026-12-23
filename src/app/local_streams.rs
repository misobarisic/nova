//! The user's matched files in the stream list, and playing one of them.
//!
//! A row knows only the id of a file. Its path is looked up when it plays, so
//! no path reaches a UI model, another device or the log.
use super::own_files::FileAt;
use super::playback::DeviceFile;
use super::streams::{StreamRowFacts, stream_row_facts};
use super::*;
use nova_local_media::decide::{self, Episode};
use nova_local_media::{Folder, FolderState, Link, LocalFile, Place, TitleKind, TitleRef};
use std::cmp::Reverse;

/// The "Your files" pill among the addon labels. A control character keeps an
/// addon with that name apart.
pub(super) const PILL: &str = "\u{1}local";
/// Subtitles next to the playing file, by their place in
/// `local_play::State::subtitles`. Works only while that file plays, so an
/// addon that sends such an address gets nothing.
const SUBTITLE: &str = "nova-file:";
const SUBTITLE_LIMIT: u64 = 8 * 1024 * 1024;

/// Title, season and episode, its episode list, and the index revision.
type Asked = (TitleRef, Option<(u32, u32)>, Vec<Episode>, u64);

/// The files of the opened title. The stream list is made again several times
/// a second while something downloads, and a folder can hold 20,000 files.
#[derive(Default)]
pub(super) struct Found {
    asked: Option<Asked>,
    files: Vec<String>,
    /// Rows in the open stream list, also when a pill hides them.
    pub(super) shown: usize,
}

/// Keep the "Your files" pill in step with the rows.
pub(super) fn show_pill(state: &mut Shared, rows: usize) {
    state.local_folders.view.shown = rows;
    let at = state.stream_addons.iter().position(|label| label == PILL);
    match (at, rows > 0) {
        (None, true) => {
            state.stream_addons.insert(0, PILL.to_owned());
            // The selected pill moved one place.
            if state.stream_filter > 0 {
                state.stream_filter += 1;
            }
        }
        (Some(at), false) => {
            state.stream_addons.remove(at);
            if state.stream_filter == at + 1 {
                state.stream_filter = 0;
            } else if state.stream_filter > at + 1 {
                state.stream_filter -= 1;
            }
        }
        _ => {}
    }
}

pub(super) fn pill_text(label: &str) -> &str {
    if label == PILL {
        text::tr("Your files")
    } else {
        label
    }
}

pub(super) fn name_only(card: &StreamCardText) -> StreamCardText {
    StreamCardText {
        metadata: String::new(),
        description: String::new(),
        ..card.clone()
    }
}

/// The title of a file that was picked, for a watch party that first has to
/// accept it.
#[derive(Serialize, Deserialize)]
pub(super) struct Pick {
    pub file_id: String,
    pub media_type: String,
    pub media_id: String,
    pub episode_id: String,
}

fn codec(card: &StreamCardText) -> &'static str {
    use nova_config::stream_filters::VideoCodec;
    match card.filter_facts.codec {
        Some(VideoCodec::Hevc) => "HEVC",
        Some(VideoCodec::Avc) => "H.264",
        Some(VideoCodec::Av1) => "AV1",
        Some(VideoCodec::Vp9) => "VP9",
        _ => "",
    }
}

fn name(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

fn card(folder: &Folder, file: &LocalFile) -> StreamCardText {
    let name = name(&file.rel);
    // The name goes through the same reader as an addon's release text.
    let mut card = stream_card_text(&addons::Stream {
        name: Some(name.to_owned()),
        ..Default::default()
    });
    let mut languages: Vec<String> = file
        .subs
        .iter()
        .filter_map(|sub| sub.language.as_deref())
        .map(str::to_uppercase)
        .collect();
    languages.sort();
    languages.dedup();
    let facts = [codec(&card).to_owned(), text::file_subtitles(&languages)];
    card.title = name.to_owned();
    card.metadata = if folder.place == Place::DeviceVideos {
        text::tr("On this device").to_owned()
    } else {
        text::on_this_device(&folder.name)
    };
    card.description = facts
        .into_iter()
        .filter(|fact| !fact.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    card.size = text::stream_size(file.size);
    card.listing_bytes = Some(file.size);
    card.filter_facts.bytes = Some(file.size);
    card
}

/// The badge comes from the file name only: a folder called "4K" says
/// nothing about one file.
pub(super) fn row_facts(card: &StreamCardText) -> StreamRowFacts {
    let mut facts = stream_row_facts(&name_only(card));
    facts.addon = card.metadata.clone();
    if !card.description.is_empty() {
        facts.meta = format!("{} · {}", facts.meta, card.description);
    }
    facts
}

fn opened(media_type: &str, media_id: &str) -> TitleRef {
    TitleRef {
        media_type: media_type.to_owned(),
        title_id: media_id.to_owned(),
        ids: local_match::typed_ids(tracking::current_source_ids(media_type, media_id)),
        ..TitleRef::default()
    }
    .with_own_id()
}

const SHOW_IN_FOLDER: &str = "Show in folder";

pub(super) fn action_icon(action: &str) -> &'static str {
    if action == SHOW_IN_FOLDER {
        "M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"
    } else {
        // Pencil.
        "M4 20h4L19 9l-4-4L4 16zM13 7l4 4"
    }
}

/// The file manager opens; nothing is changed. The cause of a failure could
/// hold the path, so it is not logged.
#[cfg(not(target_os = "android"))]
fn show_in_folder(file: &std::path::Path) {
    #[cfg(target_os = "windows")]
    let command = {
        use std::os::windows::process::CommandExt;
        let mut select = std::ffi::OsString::from("/select,\"");
        select.push(file);
        select.push("\"");
        let mut command = std::process::Command::new("explorer");
        command.raw_arg(select);
        command
    };
    #[cfg(not(target_os = "windows"))]
    let command = {
        let Some(folder) = file.parent() else { return };
        let mut command = std::process::Command::new("xdg-open");
        command.arg(folder);
        command
    };
    let mut command = command;
    let opened = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    if opened.is_err() {
        eprintln!("nova: could not open the file manager");
    }
}

#[cfg(target_os = "android")]
fn show_in_folder(_file: &std::path::Path) {}

impl Bridge {
    /// Files for one movie or episode, best picture first. `videos` is the
    /// opened title's own episode list. Empty when the profile may not see
    /// the title.
    pub(super) fn local_files_for(
        &self,
        media_type: &str,
        media_id: &str,
        episode_id: &str,
        videos: &[Video],
    ) -> Vec<(Folder, LocalFile)> {
        if self.shared.lock().unwrap().local_folders.folders.is_empty() {
            return Vec::new();
        }
        let owner = profiles::ProfileStore::capture();
        if profile_policy::entry_blocked()
            || !profile_policy::allows_addon(&owner, "local")
            || !profile_policy::allows_title(&owner, media_type, media_id)
        {
            return Vec::new();
        }
        let episode = match TitleKind::from_media_type(media_type) {
            TitleKind::Movie => None,
            TitleKind::Series => {
                let Some(video) = videos.iter().find(|video| video.id == episode_id) else {
                    return Vec::new();
                };
                let Some(number) = video.episode_number() else {
                    return Vec::new();
                };
                Some((video.season.unwrap_or(1), number))
            }
            TitleKind::Other => return Vec::new(),
        };
        let title = opened(media_type, media_id);
        let list = local_match::episodes(videos);
        let mut state = self.shared.lock().unwrap();
        let state = &mut state.local_folders;
        let asked = (title, episode, list, state.revision);
        if state.view.asked.as_ref() != Some(&asked) {
            let (title, episode, list, _) = &asked;
            let mut files: Vec<(Reverse<u16>, Reverse<u64>, String)> = state
                .indexes
                .values()
                .flat_map(|index| &index.files)
                .filter(|file| {
                    file.link
                        .attached()
                        .is_some_and(|to| decide::shows_under(to, title, *episode, list))
                })
                .map(|file| {
                    let facts = stream_filters::stream_facts(&addons::Stream {
                        name: Some(name(&file.rel).to_owned()),
                        ..Default::default()
                    });
                    (
                        Reverse(facts.height.unwrap_or(0)),
                        Reverse(file.mtime),
                        file.id.clone(),
                    )
                })
                .collect();
            files.sort();
            state.view.files = files.into_iter().map(|(_, _, id)| id).collect();
            state.view.asked = Some(asked);
        }
        let state = &*state;
        state
            .view
            .files
            .iter()
            .filter_map(|id| state.file(id))
            // A drive that is not connected keeps its index, not its rows.
            .filter(|(folder, _)| {
                !matches!(
                    folder.state,
                    FolderState::NotConnected | FolderState::NoPermission
                )
            })
            .map(|(folder, file)| (folder.clone(), file.clone()))
            .collect()
    }

    /// Rows for the opened title's stream list.
    pub(super) fn local_rows_for_modal(&self) -> Vec<StreamUi> {
        let (media_type, media_id, episode_id, videos) = {
            let state = self.shared.lock().unwrap();
            if state.local_folders.folders.is_empty() {
                return Vec::new();
            }
            let Some(modal) = &state.modal_item else {
                return Vec::new();
            };
            (
                modal.type_.clone(),
                modal.id.clone(),
                modal.request_id.clone(),
                modal.videos.clone(),
            )
        };
        self.local_rows(&media_type, &media_id, &episode_id, &videos)
    }

    /// A row of the opened title was picked.
    pub(super) fn play_local_row(&self, file_id: String) {
        let pick = {
            let state = self.shared.lock().unwrap();
            state.modal_item.as_ref().map(|modal| Pick {
                file_id,
                media_type: modal.type_.clone(),
                media_id: modal.id.clone(),
                episode_id: modal.request_id.clone(),
            })
        };
        if let Some(pick) = pick {
            self.play_local(&pick);
        }
    }

    pub(super) fn local_rows(
        &self,
        media_type: &str,
        media_id: &str,
        episode_id: &str,
        videos: &[Video],
    ) -> Vec<StreamUi> {
        self.local_files_for(media_type, media_id, episode_id, videos)
            .into_iter()
            .map(|(folder, file)| {
                let card = card(&folder, &file);
                StreamUi {
                    id: format!("local:{}", file.id),
                    choice_id: Some(stream_choice_identity(
                        "",
                        media_type,
                        episode_id,
                        &addons::Stream {
                            url: Some(format!("nova-local:{}", file.id)),
                            ..Default::default()
                        },
                    )),
                    owner_url: String::new(),
                    display: format!("{}\n{}", card.title, card.metadata),
                    card,
                    source: StreamSource::Local { file_id: file.id },
                    addon: PILL.to_owned(),
                    download: None,
                }
            })
            .collect()
    }

    /// The same rows for a paired device that controls this one: neither the
    /// name of the file nor the folder.
    pub(super) fn local_offers(
        &self,
        media_type: &str,
        media_id: &str,
        episode_id: &str,
    ) -> Vec<StreamUi> {
        let videos = read_episodes_cache_for(media_type, media_id).unwrap_or_default();
        let mut rows = self.local_rows(media_type, media_id, episode_id, &videos);
        for row in &mut rows {
            let quality = row_facts(&row.card).quality;
            row.display = [quality.as_str(), codec(&row.card)]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            row.card.title.clone_from(&row.display);
            row.card.metadata.clear();
            row.addon = text::tr("On this device").to_owned();
        }
        rows
    }

    /// Files of the next episode, for playing on by itself.
    pub(super) fn local_rows_for_next(
        &self,
        media_type: &str,
        media_id: &str,
        next: &Video,
    ) -> Vec<StreamUi> {
        if self.shared.lock().unwrap().local_folders.folders.is_empty() {
            return Vec::new();
        }
        let mut videos = read_episodes_cache_for(media_type, media_id).unwrap_or_default();
        if !videos.iter().any(|video| video.id == next.id) {
            videos.push(next.clone());
        }
        let mut rows = self.local_rows(media_type, media_id, &next.id, &videos);
        // It starts without asking, so it must be there now.
        rows.retain(|row| match &row.source {
            StreamSource::Local { file_id } => self
                .local_file_at(file_id)
                .is_some_and(|at| at.may_be_there()),
            _ => false,
        });
        rows
    }

    fn local_file_at(&self, file_id: &str) -> Option<FileAt> {
        let state = self.shared.lock().unwrap();
        let (folder, file) = state.local_folders.file(file_id)?;
        local_folders::file_at(folder, file)
    }

    /// A paired device chose one of the user's own files here.
    pub(super) fn play_remote_local(&self, file_id: String) {
        let media = self
            .shared
            .lock()
            .unwrap()
            .remote_playback
            .start_context
            .clone();
        if let Some(media) = media {
            self.play_local(&Pick {
                file_id,
                media_type: media.media_type,
                media_id: media.title_id,
                episode_id: media.episode_id,
            });
        }
    }

    /// The menu of a row after "Play". A restricted profile must not get to
    /// the other files, neither here nor in the file manager.
    pub(super) fn local_row_actions(&self) -> Vec<&'static str> {
        if profile_policy::restricted() {
            return Vec::new();
        }
        let movie = self
            .shared
            .lock()
            .unwrap()
            .modal_item
            .as_ref()
            .is_some_and(|modal| TitleKind::from_media_type(&modal.type_) == TitleKind::Movie);
        let mut actions = vec![if movie {
            "Wrong title?"
        } else {
            "Wrong episode?"
        }];
        // Android has no one file manager to show a file in.
        if cfg!(not(target_os = "android")) {
            actions.push(SHOW_IN_FOLDER);
        }
        actions
    }

    pub(super) fn local_row_action(&self, file_id: &str, action: i32) {
        let actions = self.local_row_actions();
        let Some(action) = usize::try_from(action - 1)
            .ok()
            .and_then(|at| actions.get(at))
        else {
            return;
        };
        if *action != SHOW_IN_FOLDER {
            self.open_match_for_file(file_id);
            return;
        }
        let Some(FileAt::Path(path)) = self.local_file_at(file_id) else {
            return;
        };
        if path.is_file() {
            show_in_folder(&path);
        } else {
            self.local_file_gone(None);
        }
    }

    /// Play a matched file as an episode or movie. The title is the opened
    /// one, which can have another id than the one the file was matched to.
    pub(super) fn play_local(&self, pick: &Pick) -> bool {
        if !self
            .shared
            .lock()
            .unwrap()
            .remote_playback
            .can_play_locally()
        {
            return false;
        }
        let videos = self.local_pick_videos(pick);
        // Asked again: the match, the profile or the drive can have changed.
        let Some((folder, file)) = self
            .local_files_for(&pick.media_type, &pick.media_id, &pick.episode_id, &videos)
            .into_iter()
            .find(|(_, file)| file.id == pick.file_id)
        else {
            self.local_file_gone(None);
            return false;
        };
        let Some(at) = local_folders::file_at(&folder, &file).filter(FileAt::may_be_there) else {
            self.local_file_gone(Some(folder.id));
            return false;
        };
        let to = match &file.link {
            Link::Auto { to, .. } | Link::User { to } => to,
            _ => return false,
        };
        let title = {
            let state = self.shared.lock().unwrap();
            state
                .modal_item
                .as_ref()
                .filter(|modal| modal.id == pick.media_id && modal.type_ == pick.media_type)
                .map(|modal| modal.name.clone())
        }
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| to.title.title.clone());
        let (subtitles, tracks) = file
            .subs
            .iter()
            .filter(|sub| sub.size <= SUBTITLE_LIMIT)
            .filter_map(|sub| {
                let at = local_folders::file_at(
                    &folder,
                    &LocalFile {
                        rel: sub.rel.clone(),
                        doc: sub.doc.clone(),
                        ..LocalFile::default()
                    },
                )?;
                Some((at, sub.language.clone()))
            })
            .enumerate()
            .map(|(index, (at, language))| {
                let url = format!("{SUBTITLE}{index}");
                (at, crate::player::SourceSubtitle { url, language })
            })
            .unzip::<FileAt, _, Vec<_>, Vec<_>>();
        let Ok(party_id) = serde_json::to_string(pick) else {
            return false;
        };
        self.play_device_file(DeviceFile {
            title,
            media_type: pick.media_type.clone(),
            media_id: pick.media_id.clone(),
            request_id: pick.episode_id.clone(),
            at,
            is_episode: TitleKind::from_media_type(&pick.media_type) == TitleKind::Series,
            preference: Some(StreamPreference::from_local(&name_only(&card(
                &folder, &file,
            )))),
            party_id: format!("local:{party_id}"),
            videos,
            download: None,
            subtitles: tracks,
            resume: None,
            subtitle_files: subtitles,
        })
    }

    /// The opened title's list; a paired controller or the next episode comes
    /// without an open details page.
    fn local_pick_videos(&self, pick: &Pick) -> Vec<Video> {
        let open = {
            let state = self.shared.lock().unwrap();
            state
                .modal_item
                .as_ref()
                .filter(|modal| modal.id == pick.media_id && modal.type_ == pick.media_type)
                .map(|modal| modal.videos.clone())
        };
        open.filter(|videos| !videos.is_empty())
            .or_else(|| read_episodes_cache_for(&pick.media_type, &pick.media_id))
            .unwrap_or_default()
    }

    /// Downloads and own files that a watch party accepted.
    pub(super) fn play_party_file(&self, id: &str) {
        match id
            .strip_prefix("local:")
            .and_then(|pick| serde_json::from_str::<Pick>(pick).ok())
        {
            Some(pick) => {
                self.play_local(&pick);
            }
            None => self.play_download(id),
        }
    }

    fn local_file_gone(&self, folder: Option<String>) {
        self.set_stream_hint(Some(StreamHint::Fixed("This file is no longer there.")));
        self.start_local_job(local_folders::Job {
            folders: folder.map(|id| vec![id]),
            scan: true,
            manual: false,
        });
    }

    /// `None` when `url` is not one of the playing file's own subtitles.
    pub(super) fn local_subtitle(&self, url: &str) -> Option<Result<Vec<u8>, String>> {
        use std::io::Read;
        let index = url.strip_prefix(SUBTITLE)?;
        let at = index.parse::<usize>().ok().and_then(|index| {
            self.shared
                .lock()
                .unwrap()
                .local_play
                .subtitles()
                .get(index)
                .cloned()
        });
        // No path or cause in the message: it can reach the log.
        let failed = || "this subtitle file could not be read".to_owned();
        let Some(at) = at else {
            return Some(Err(failed()));
        };
        let mut bytes = Vec::new();
        Some(
            at.open()
                .and_then(|file| file.take(SUBTITLE_LIMIT + 1).read_to_end(&mut bytes))
                .map(|_| bytes)
                .map_err(|_| failed()),
        )
    }
}
