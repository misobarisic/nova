//! Playing the user's own video files.
//!
//! A file without a title plays with an empty media id: no history, no
//! trackers, no statistics and no request over the network. Only its resume
//! position is kept, by a print of the content, in the profile. File names
//! never go to a log.
use super::own_files::{FileAt, OwnFile};
use super::*;
use nova_local_media::choices::{Pick, Position, Positions, Print};
use nova_local_media::{EpisodeRef, POSITIONS_KEY, TitleKind};
#[cfg(not(target_os = "android"))]
use std::path::{Path, PathBuf};

/// The file without a title that is playing now.
#[derive(Clone)]
pub(super) struct Playing {
    file: OwnFile,
    print: Print,
    position: f64,
    duration: f64,
    saved_at: u64,
    saved_position: f64,
    /// The end was reached and the next file was looked for.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    ended: bool,
}

#[derive(Default)]
pub(super) struct State {
    playing: Option<Playing>,
    /// One file dialog at a time.
    dialog_open: bool,
    /// Subtitle files next to the file that is playing.
    subtitles: Vec<FileAt>,
    /// Copies of subtitle files that the viewer added; dropping one removes it.
    #[cfg(target_os = "android")]
    added_subtitles: Vec<crate::player::SourceSubtitleFile>,
}

impl State {
    /// For the next playback.
    pub(super) fn set_subtitles(&mut self, files: Vec<FileAt>) {
        self.subtitles = files;
        #[cfg(target_os = "android")]
        self.added_subtitles.clear();
    }

    #[cfg(target_os = "android")]
    pub(super) fn keep_added_subtitle(&mut self, file: crate::player::SourceSubtitleFile) {
        self.added_subtitles.push(file);
    }

    pub(super) fn subtitles(&self) -> &[FileAt] {
        &self.subtitles
    }
}

/// What the header shows: the cleaned title, else the plain file name.
pub(super) fn shown_name(rel: &str) -> (String, String) {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let Some(parsed) = nova_local_media::parse(rel).filter(|parsed| !parsed.title.is_empty())
    else {
        return (stem.to_owned(), String::new());
    };
    let number = match (parsed.season, parsed.episodes, parsed.absolute) {
        (Some(season), Some(span), _) => format!("S{season} E{}", span.first),
        (_, _, Some(span)) => format!("E{}", span.first),
        _ => String::new(),
    };
    (parsed.title, number)
}

/// The file that follows `path` in its folder: same title, next number.
/// Reads the folder, so not on the UI thread.
#[cfg(not(target_os = "android"))]
fn next_file(path: &Path) -> Option<PathBuf> {
    use nova_local_media::{Kind, title_key};
    let number = |path: &Path| {
        let parsed = nova_local_media::parse(&own_files::near_path(path))?;
        let span = parsed.episodes.or(parsed.absolute)?;
        (parsed.kind == Kind::Episode && !parsed.title.is_empty())
            .then(|| (title_key(&parsed.title), parsed.season, span))
    };
    let (title, season, span) = number(path)?;
    let mut found: Vec<PathBuf> = std::fs::read_dir(path.parent()?)
        .ok()?
        .take(20_000)
        .filter_map(|row| Some(row.ok()?.path()))
        .filter(|file| file.is_file())
        .filter(|file| {
            number(file).is_some_and(|(other, in_season, numbers)| {
                other == title && in_season == season && numbers.first == span.last + 1
            })
        })
        .collect();
    // Two versions of one episode: always the same one.
    found.sort();
    found.into_iter().next()
}

/// Ask for one video and read its print. An error is what the user reads.
#[cfg(not(target_os = "android"))]
fn pick_video() -> Result<Option<(OwnFile, Print)>, &'static str> {
    let Some(path) = rfd::FileDialog::new()
        .set_title(text::tr("Open a video file"))
        .add_filter(text::tr("Videos"), nova_local_media::parse::EXTENSIONS)
        .pick_file()
    else {
        return Ok(None);
    };
    let file = OwnFile::from(path);
    match file.at.print() {
        Ok(print) => Ok(Some((file, print))),
        Err(_) => Err("This file could not be opened."),
    }
}

#[cfg(target_os = "android")]
use own_files::pick_video;

fn positions() -> Positions {
    background_json::read(POSITIONS_KEY).unwrap_or_default()
}

impl Bridge {
    pub(super) fn setup_local_play(&self) {
        let Some(app) = self.app() else { return };
        let bridge = self.clone();
        app.global::<crate::MoreBridge>()
            .on_open_file(move || bridge.open_video_file());
        #[cfg(target_os = "android")]
        own_files::setup();
        self.publish_open_file();
    }

    /// Show `message` (English) for a few seconds over the current page.
    pub(super) fn file_notice(&self, message: &str) {
        if let Some(app) = self.app() {
            let more = app.global::<crate::MoreBridge>();
            // Empty first: the same text twice must restart its timer.
            more.set_file_notice(SharedString::default());
            more.set_file_notice(text::tr(message).into());
        }
    }

    /// A file without a title has no age rating, so restricted profiles are
    /// neither offered this nor allowed to do it.
    pub(super) fn publish_open_file(&self) {
        self.publish_local_folders();
        if let Some(app) = self.app() {
            app.global::<crate::MoreBridge>()
                .set_open_file_offered(!profile_policy::restricted());
        }
    }

    pub(super) fn open_video_file(&self) {
        if profile_policy::entry_blocked() || profile_policy::restricted() {
            return;
        }
        if self.party_active() {
            self.file_notice("Choose a title first to watch this together.");
            return;
        }
        if std::mem::replace(
            &mut self.shared.lock().unwrap().local_play.dialog_open,
            true,
        ) {
            return;
        }
        let bridge = self.clone();
        crate::app::profiles::thread::spawn(move || {
            // Reading the print can wait for a slow drive, so it stays here.
            let read = pick_video();
            let _ = crate::app::profiles::invoke_from_event_loop(move || {
                bridge.shared.lock().unwrap().local_play.dialog_open = false;
                // A dialog can outlive its application window.
                let current = super::bridge::with_global_bridge(|current| {
                    Arc::ptr_eq(&current.runtime, &bridge.runtime)
                }) == Some(true);
                if !current {
                    return;
                }
                match read {
                    Ok(Some((file, print))) => {
                        bridge.play_opened(file, print);
                    }
                    Ok(None) => {}
                    Err(message) => bridge.file_notice(message),
                }
            });
        });
    }

    /// A file that belongs to a title counts for it; otherwise it plays
    /// without one. Asks neither the user nor an addon.
    pub(super) fn play_opened(&self, file: OwnFile, print: Print) -> bool {
        match self.title_of_file(&file, &print) {
            Some(to) => self.play_file_as(file, &print, &to),
            None => self.play_unmatched(file, print),
        }
    }

    /// What is known about an opened file: its match in one of the user's
    /// folders, a title chosen for the same content earlier, or one in the
    /// library that its name clearly means.
    fn title_of_file(&self, opened: &OwnFile, print: &Print) -> Option<EpisodeRef> {
        let library = {
            let state = self.shared.lock().unwrap();
            let local = &state.local_folders;
            for folder in &local.folders {
                let file = local.indexes.get(&folder.id).and_then(|index| {
                    index
                        .files
                        .iter()
                        .find(|file| local_folders::is_file_at(folder, file, &opened.at))
                });
                if let Some(file) = file {
                    // Its folder knows better than the name alone.
                    return file.link.attached().cloned();
                }
            }
            for choice in local.choices.files.values() {
                if let Pick::Episode { to } = &choice.pick
                    && choice.prints.contains(print)
                {
                    return Some(to.clone());
                }
            }
            local_match::library(&state.entries)
        };
        let parsed = nova_local_media::parse(&opened.rel)?;
        local_match::known_title(&parsed, &library, &|media_type, id| {
            read_episodes_cache_for(media_type, id)
        })
    }

    /// Play an opened file as this movie or episode.
    pub(super) fn play_file_as(&self, file: OwnFile, print: &Print, to: &EpisodeRef) -> bool {
        // Checked again: the profile may have changed in the meantime.
        if profile_policy::entry_blocked() || profile_policy::restricted() {
            return false;
        }
        if self.party_active() {
            self.file_notice("Choose a title first to watch this together.");
            return false;
        }
        self.save_file_position(true);
        let title = &to.title;
        let movie = TitleKind::from_media_type(&title.media_type) == TitleKind::Movie;
        let request_id = match to.episodes.first() {
            Some(episode) if !movie => episode.video_id.clone(),
            _ => title.title_id.clone(),
        };
        let watched = self
            .shared
            .lock()
            .unwrap()
            .progress
            .contains_key(&progress_map_key(&title.title_id, &request_id));
        // Watched for a while before its title was chosen.
        let resume = (!watched)
            .then(|| {
                positions()
                    .get(print)
                    .map(|position| position.seconds as f64)
            })
            .flatten();
        self.play_device_file(playback::DeviceFile {
            title: title.title.clone(),
            media_type: title.media_type.clone(),
            media_id: title.title_id.clone(),
            request_id,
            at: file.at,
            is_episode: !movie,
            preference: None,
            party_id: String::new(),
            videos: read_episodes_cache_for(&title.media_type, &title.title_id).unwrap_or_default(),
            download: None,
            subtitles: Vec::new(),
            resume,
            subtitle_files: Vec::new(),
        })
    }

    /// "Choose title" in the player. Returns whether a file without a title
    /// is playing.
    pub(super) fn choose_title_for_file(&self) -> bool {
        let Some(playing) = self.shared.lock().unwrap().local_play.playing.clone() else {
            return false;
        };
        if self
            .execute_playback_action(nova_playback_api::PlaybackAction::Stop)
            .is_ok()
        {
            self.open_match_for_opened(playing.file, playing.print);
        }
        true
    }

    /// The next file of the same show when this one is over.
    #[cfg(not(target_os = "android"))]
    fn play_next_file(&self) {
        let at = {
            let mut state = self.shared.lock().unwrap();
            if !state.cache_settings.auto_next_episode {
                return;
            }
            let Some(playing) = state.local_play.playing.as_mut() else {
                return;
            };
            if std::mem::replace(&mut playing.ended, true) {
                return;
            }
            playing.file.at.clone()
        };
        let FileAt::Path(path) = &at else { return };
        let path = path.clone();
        let bridge = self.clone();
        profiles::thread::spawn(move || {
            let next = next_file(&path).and_then(|next| {
                let next = OwnFile::from(next);
                let print = next.at.print().ok()?;
                Some((next, print))
            });
            let Some((next, print)) = next else { return };
            let _ = profiles::invoke_from_event_loop(move || {
                // Closed, or somebody went back to watch the end again.
                let still = bridge.player.playback_readiness().ended
                    && bridge
                        .shared
                        .lock()
                        .unwrap()
                        .local_play
                        .playing
                        .as_ref()
                        .is_some_and(|playing| playing.file.at == at);
                if still {
                    bridge.play_unmatched(next, print);
                }
            });
        });
    }

    /// The one file that was picked says nothing about its neighbours.
    #[cfg(target_os = "android")]
    fn play_next_file(&self) {}

    /// Play a file that belongs to no title.
    pub(super) fn play_unmatched(&self, file: OwnFile, print: Print) -> bool {
        // Checked again: the profile may have changed while the dialog was open.
        if profile_policy::entry_blocked() || profile_policy::restricted() {
            return false;
        }
        if self.party_active() {
            self.file_notice("Choose a title first to watch this together.");
            return false;
        }
        // The same file may be playing: keep where it is now.
        self.save_file_position(true);
        let resume = positions()
            .get(&print)
            .map(|position| position.seconds as f64);
        // The player gets the path, the state keeps it for "Choose title".
        let (title, number) = shown_name(&file.rel);
        let Some(request) = self.begin_file_playback(title, number, resume) else {
            return false;
        };
        self.shared.lock().unwrap().local_play.playing = Some(Playing {
            file: file.clone(),
            print,
            position: 0.0,
            duration: 0.0,
            saved_at: now_secs(),
            saved_position: 0.0,
            ended: false,
        });
        self.open_requested_stream(request, file.at.for_player(), Vec::new(), Vec::new())
    }

    /// Timer tick of the player: remember where a file without a title is.
    pub(super) fn note_file_position(&self, position: f64, duration: f64, paused: bool) {
        let due = {
            let mut state = self.shared.lock().unwrap();
            let Some(playing) = state.local_play.playing.as_mut() else {
                return;
            };
            playing.position = position;
            playing.duration = duration;
            let moved = (position - playing.saved_position).abs() > 0.001;
            moved
                && (paused
                    || now_secs().saturating_sub(playing.saved_at) >= PROGRESS_SAVE_INTERVAL_SECS)
        };
        if due {
            self.save_file_position(false);
        }
        if self.player.playback_readiness().ended {
            self.play_next_file();
        }
    }

    /// Write the last position; `ended` also forgets the file.
    pub(super) fn save_file_position(&self, ended: bool) {
        let playing = {
            let mut state = self.shared.lock().unwrap();
            let Some(playing) = state.local_play.playing.as_mut() else {
                return;
            };
            let unsaved = (playing.position - playing.saved_position).abs() > 0.001;
            playing.saved_at = now_secs();
            playing.saved_position = playing.position;
            let copy = playing.clone();
            if ended {
                state.local_play.playing = None;
            }
            if !unsaved {
                return;
            }
            copy
        };
        let mut positions = positions();
        if resumable_position(playing.position, playing.duration, false) {
            positions.set(Position {
                print: playing.print,
                seconds: playing.position as u64,
                duration: playing.duration.max(0.0) as u64,
            });
        } else {
            // Watched to the end, or back at the start: begin again next time.
            positions.remove(&playing.print);
        }
        // This runs every 30 s while the video plays.
        background_json::write(POSITIONS_KEY, &positions);
    }
}

#[cfg(all(test, feature = "desktop"))]
mod tests {
    use super::*;

    #[test]
    fn header_uses_the_cleaned_name_and_the_folder() {
        assert_eq!(
            shown_name("Severance/Season 1/03 - In Perpetuity.mkv"),
            ("Severance".into(), "S1 E3".into())
        );
        assert_eq!(
            shown_name("Dune.Part.Two.2024.2160p.mkv"),
            ("Dune Part Two".into(), String::new())
        );
        // A camera file has no title: its own name is all there is.
        assert_eq!(
            shown_name("DCIM/VID_20240612_181455.mp4"),
            ("VID_20240612_181455".into(), String::new())
        );
    }

    fn print_of(path: &Path) -> Print {
        Print::read(&mut std::fs::File::open(path).unwrap()).unwrap()
    }

    #[test]
    fn file_without_a_title_keeps_only_its_position() {
        const ROOT: &str = "NOVA_LOCAL_PLAY_TEST_ROOT";
        let Some(root) = std::env::var_os(ROOT) else {
            let root = std::env::temp_dir().join(format!(
                "nova-local-play-{}-{}",
                std::process::id(),
                nova_config::now_ms()
            ));
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .env(ROOT, &root)
                .args([
                    "--exact",
                    "app::local_play::tests::file_without_a_title_keeps_only_its_position",
                    "--nocapture",
                ])
                .output()
                .unwrap();
            let complete = root.join("complete").is_file();
            let _ = std::fs::remove_dir_all(&root);
            assert!(
                output.status.success() && complete,
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            // The log can be shared, so it never holds a file name.
            for bytes in [&output.stdout, &output.stderr] {
                assert!(!String::from_utf8_lossy(bytes).contains("Private"));
            }
            return;
        };
        let root = PathBuf::from(root);
        i_slint_backend_testing::init_integration_test_with_system_time();
        storage::init_at(&root);
        profiles::initialize().unwrap();
        let folder = root.join("videos");
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("Private.Holiday.S01E02.mkv");
        std::fs::write(&file, vec![7u8; 200_000]).unwrap();

        let app = AppWindow::new().unwrap();
        let player = crate::player::Player::setup(&app);
        let bridge = Bridge::new(
            app.as_weak(),
            Arc::new(AtomicU64::new(0)),
            player,
            DownloadCoordinator::new(root.join("downloads")),
        );
        let resume = || {
            let state = bridge.shared.lock().unwrap();
            let context = &state.playback_intent.as_ref().unwrap().context;
            assert!(context.own_file);
            assert!(context.media_id.is_empty());
            assert!(state.playback.is_none(), "nothing to track");
            assert!(state.progress.is_empty(), "no history");
            assert!(state.addon_subtitles.pending == 0, "nothing is asked for");
            context.file_resume()
        };
        let watch = |position: f32, duration: f32| {
            app.set_player_open(true);
            app.set_playback_started(true);
            app.set_duration(duration);
            app.set_position(position);
            bridge.note_player_progress_from_ui();
        };

        // There is no video output here; the request shows what would play.
        bridge.play_unmatched(file.clone().into(), print_of(&file));
        assert_eq!(resume(), None);
        assert_eq!(app.get_player_show_title(), "Private Holiday");
        assert_eq!(app.get_player_episode_title(), "S1 E2");
        assert!(bridge.current_playback_identity().is_none());
        watch(125.0, 1000.0);
        bridge.finish_playback_request();
        assert_eq!(positions().get(&print_of(&file)).unwrap().seconds, 125);
        assert_eq!(read_json::<serde_json::Value>("episode_progress"), None);

        // Same content under another name continues.
        let moved = folder.join("other.mkv");
        std::fs::copy(&file, &moved).unwrap();
        bridge.play_unmatched(moved.clone().into(), print_of(&moved));
        assert_eq!(resume(), Some(125.0));
        // Closed before the first picture: the old position stays.
        bridge.finish_playback_request();
        assert_eq!(positions().get(&print_of(&file)).unwrap().seconds, 125);

        // Watched to the end: the next time starts over.
        bridge.play_unmatched(file.clone().into(), print_of(&file));
        watch(990.0, 1000.0);
        bridge.finish_playback_request();
        assert!(positions().get(&print_of(&file)).is_none());

        // Nova only reads.
        assert_eq!(std::fs::read(&file).unwrap(), vec![7u8; 200_000]);

        let owner = profiles::ProfileStore::capture();
        let set_restricted = |restricted| {
            let policy = profile_policy::ProfilePolicy {
                pin: "0012".into(),
                restricted,
                ..Default::default()
            };
            let policy = serde_json::to_string(&policy).unwrap();
            owner.write(profile_policy::KEY, &policy).unwrap();
        };
        set_restricted(true);
        assert!(!bridge.play_unmatched(file.clone().into(), print_of(&file)));
        assert!(bridge.shared.lock().unwrap().playback_intent.is_none());
        bridge.publish_open_file();
        assert!(
            !app.global::<crate::MoreBridge>().get_open_file_offered(),
            "a restricted profile is not offered it"
        );
        set_restricted(false);
        bridge.publish_open_file();
        assert!(app.global::<crate::MoreBridge>().get_open_file_offered());
        std::fs::write(root.join("complete"), []).unwrap();
    }
}
