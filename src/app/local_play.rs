//! Playing the user's own video files.
//!
//! A file without a title plays with an empty media id: no history, no
//! trackers, no statistics and no request over the network. Only its resume
//! position is kept, by a print of the content, in the profile. File names
//! never go to a log.
use super::*;
use nova_local_media::POSITIONS_KEY;
use nova_local_media::choices::{Position, Positions, Print};
use std::path::{Path, PathBuf};

/// The file without a title that is playing now.
#[derive(Clone)]
pub(super) struct Playing {
    print: Print,
    position: f64,
    duration: f64,
    saved_at: u64,
    saved_position: f64,
}

#[derive(Default)]
pub(super) struct State {
    playing: Option<Playing>,
    /// One file dialog at a time.
    dialog_open: bool,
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

/// The parser wants a relative path. The two folders above a file can hold
/// the show's name and the season; more would only add noise.
#[cfg(not(target_os = "android"))]
fn near_path(path: &Path) -> String {
    let mut parts: Vec<_> = path
        .components()
        .rev()
        .take(3)
        .filter_map(|part| match part {
            std::path::Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    parts.reverse();
    parts.join("/")
}

fn positions() -> Positions {
    read_json(POSITIONS_KEY).unwrap_or_default()
}

impl Bridge {
    pub(super) fn setup_local_play(&self) {
        let Some(app) = self.app() else { return };
        let bridge = self.clone();
        app.global::<crate::MoreBridge>()
            .on_open_file(move || bridge.open_video_file());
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
        if let Some(app) = self.app() {
            app.global::<crate::MoreBridge>().set_open_file_offered(
                cfg!(not(target_os = "android")) && !profile_policy::restricted(),
            );
        }
    }

    #[cfg(target_os = "android")]
    pub(super) fn open_video_file(&self) {}

    #[cfg(not(target_os = "android"))]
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
            let picked = rfd::FileDialog::new()
                .set_title(text::tr("Open a video file"))
                .add_filter(text::tr("Videos"), nova_local_media::parse::EXTENSIONS)
                .pick_file();
            // Reading the print can wait for a slow drive, so it stays here.
            let read = picked.map(|path| {
                let print = std::fs::File::open(&path)
                    .and_then(|mut file| Print::read(&mut file))
                    .ok();
                (path, print)
            });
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
                    Some((path, Some(print))) => bridge.play_unmatched(path, print),
                    Some((_, None)) => bridge.file_notice("This file could not be opened."),
                    None => {}
                }
            });
        });
    }

    /// Play a file that belongs to no title.
    #[cfg(not(target_os = "android"))]
    pub(super) fn play_unmatched(&self, path: PathBuf, print: Print) -> bool {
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
        let (title, number) = shown_name(&near_path(&path));
        let Some(request) = self.begin_file_playback(title, number, resume) else {
            return false;
        };
        self.shared.lock().unwrap().local_play.playing = Some(Playing {
            print,
            position: 0.0,
            duration: 0.0,
            saved_at: now_secs(),
            saved_position: 0.0,
        });
        self.open_requested_stream(
            request,
            path.to_string_lossy().into_owned(),
            Vec::new(),
            Vec::new(),
        )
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
        write_json(POSITIONS_KEY, &positions);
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
        bridge.play_unmatched(file.clone(), print_of(&file));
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
        bridge.play_unmatched(moved.clone(), print_of(&moved));
        assert_eq!(resume(), Some(125.0));
        // Closed before the first picture: the old position stays.
        bridge.finish_playback_request();
        assert_eq!(positions().get(&print_of(&file)).unwrap().seconds, 125);

        // Watched to the end: the next time starts over.
        bridge.play_unmatched(file.clone(), print_of(&file));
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
        assert!(!bridge.play_unmatched(file.clone(), print_of(&file)));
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
