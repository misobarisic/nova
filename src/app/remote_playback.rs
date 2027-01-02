//! Live playback is a receiver-owned service, separate from persistent sync.
//! The UI thread serializes both roles and commands; workers only carry messages.
use super::*;
use nova_playback_api::{
    Completion, MAX_REMOTE_BOOKMARKS, MAX_REMOTE_CHAPTERS, MAX_REMOTE_LABEL_BYTES,
    MAX_REMOTE_NOTE_BYTES, MAX_REMOTE_TRACKS, MediaIdentity, PeerContext, PlaybackAction,
    PlaybackBookmark, PlaybackCapabilities, PlaybackChapter, PlaybackError, PlaybackOffer,
    PlaybackPhase, PlaybackRole, PlaybackSnapshot, PlaybackTrack, Request, Response, SessionId,
};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

mod lookups;
mod messages;
mod offers;
mod remote_controls;
mod remote_polling;
mod remote_state;

use messages::*;
pub(super) use remote_state::State;
use remote_state::*;

const REMOTE_OFFER_LIMIT: usize = 256;

/// Native IDs take precedence over aliases claimed by other episodes. A
/// confirmed alias is usable only when exactly one receiver episode claims it;
/// metadata order must never decide which episode the controller plays.
pub(super) fn remote_episode<'a>(videos: &'a [Video], requested: &str) -> Option<&'a Video> {
    if let Some(video) = videos.iter().find(|video| video.id == requested) {
        return Some(video);
    }
    let mut matches = videos.iter().filter(|video| {
        confirmed_episode_stream_ids(video)
            .iter()
            .any(|id| id == requested)
    });
    let video = matches.next()?;
    matches.next().is_none().then_some(video)
}

fn remote_entity_id(prefix: char, value: &str) -> String {
    // Tokens disclose neither addon URLs nor local scene keys. Membership is
    // rechecked against the receiver's current snapshot before every command.
    let hash = value.bytes().fold(0xcbf29ce484222325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    });
    format!("{prefix}{hash:016x}")
}

fn bounded_tracks(mut rows: Vec<PlaybackTrack>, selected: i32) -> Vec<PlaybackTrack> {
    if rows.len() > MAX_REMOTE_TRACKS {
        let selected_row = rows.iter().find(|row| row.id == selected).cloned();
        rows.truncate(MAX_REMOTE_TRACKS);
        if let Some(row) = selected_row
            && !rows.iter().any(|r| r.id == selected)
        {
            rows[MAX_REMOTE_TRACKS - 1] = row;
        }
    }
    rows
}

/// Validate against the one current receiver snapshot. Numeric native track
/// IDs are intentionally local-only: a delayed controller choice must carry
/// the opaque membership token advertised for its original source/choice.
fn validate_remote_action(
    snapshot: &PlaybackSnapshot,
    action: PlaybackAction,
) -> Result<PlaybackAction, PlaybackError> {
    use PlaybackAction::*;
    if !action.valid_payload() {
        return Err(PlaybackError::InvalidRequest);
    }
    let caps = &snapshot.capabilities;
    let supported = match &action {
        SetSleepTimer(nova_playback_api::SleepTimerMode::Episodes(_)) => {
            caps.sleep_timer && caps.sleep_timer_episodes
        }
        SetSleepTimer(_) | ExtendSleepTimer | CancelSleepTimer => caps.sleep_timer,
        QueueSkip | QueueStop | QueuePlayNow => caps.queue,
        Stop => caps.stop,
        Resume(_) | CancelResume => caps.resume,
        NextEpisode { token } | DismissNextEpisode { token } => {
            caps.next_episode && *token == snapshot.next_episode_token
        }
        TogglePause | SetPaused(_) => caps.pause,
        SeekRelative(_) | SeekAbsolute(_) => caps.seek,
        SetVolume(_) | VolumeStep(_) | SystemVolumeStep(_) => caps.volume,
        SetMuted(_) | ToggleMute => caps.mute,
        SetSpeed(_) | SpeedStep(_) | BeginSpeedPreview | ResetSpeed => caps.speed,
        EndSpeedPreview => true,
        SelectAudioTrackToken(_)
        | SelectSubtitleTrackToken(_)
        | ResetAudioTrack
        | ResetSubtitleTrack => caps.tracks,
        SelectAudioTrack(_) | SelectSubtitleTrack(_) | SelectSecondarySubtitleTrack(_) => false,
        ToggleFullscreen | SetFullscreen(_) => caps.fullscreen,
        Screenshot => caps.screenshot,
        SetDecoder(_) => caps.decoder,
        SetBrightness(_) | BrightnessStep(_) => caps.brightness,
        SeekChapter { .. } => caps.chapters,
        SetSubtitleStyle { .. } | ResetSubtitleStyle => caps.subtitle_style,
        SelectSecondarySubtitleTrackToken(_) | SetSecondarySubtitlePosition(_) => {
            caps.secondary_subtitles
        }
        SetIntroSkipMode(_) => caps.intro_skip,
        SkipSegment { token } | DismissSkipSegment { token } => {
            caps.intro_skip && !snapshot.skip_token.is_empty() && *token == snapshot.skip_token
        }
        AddBookmark { .. } | EditBookmark { .. } | DeleteBookmark { .. } | SeekBookmark { .. } => {
            caps.bookmarks
        }
        TryAnotherStream => caps.source_recovery,
        RetrySubtitleDiscovery | RefreshSubtitleTracks | CancelSubtitleDownload { .. } => {
            caps.subtitle_discovery
        }
    };
    if !supported {
        return Err(PlaybackError::Unsupported);
    }
    let track = |rows: &[PlaybackTrack], token: &str| {
        rows.iter()
            .find(|row| row.token == token)
            .map(|row| row.id)
            .ok_or(PlaybackError::InvalidRequest)
    };
    match action {
        SelectAudioTrackToken(token) => {
            Ok(SelectAudioTrack(track(&snapshot.audio_tracks, &token)?))
        }
        SelectSubtitleTrackToken(token) if token == "off" => Ok(SelectSubtitleTrack(-1)),
        SelectSubtitleTrackToken(token) => Ok(SelectSubtitleTrack(track(
            &snapshot.subtitle_tracks,
            &token,
        )?)),
        SelectSecondarySubtitleTrackToken(token) if token == "off" => {
            Ok(SelectSecondarySubtitleTrack(-1))
        }
        SelectSecondarySubtitleTrackToken(token) => Ok(SelectSecondarySubtitleTrack(track(
            &snapshot.secondary_subtitle_tracks,
            &token,
        )?)),
        SeekChapter { ref id } if !snapshot.chapters.iter().any(|row| row.id == *id) => {
            Err(PlaybackError::NotFound)
        }
        EditBookmark { ref id, .. } | DeleteBookmark { ref id } | SeekBookmark { ref id }
            if !snapshot.bookmarks.iter().any(|row| row.id == *id) =>
        {
            Err(PlaybackError::NotFound)
        }
        action => Ok(action),
    }
}

fn is_lookup_request(request: &Request) -> bool {
    matches!(
        request,
        Request::Lookup(_)
            | Request::CurrentOffers { .. }
            | Request::QueueStart { .. }
            | Request::Command {
                action: PlaybackAction::QueueSkip,
                ..
            }
    )
}

fn semantic_request(request: &Request) -> Option<(&'static str, String, SessionId)> {
    let Request::Command { session, action } = request else {
        return None;
    };
    use PlaybackAction::*;
    let (name, id) = match action {
        SeekChapter { id } => ("chapter", id.clone()),
        SetSubtitleStyle { control, .. } => ("subtitle_style", control.to_string()),
        ResetSubtitleStyle => ("subtitle_style_reset", String::new()),
        SelectSecondarySubtitleTrackToken(_) => ("secondary_subtitle", String::new()),
        SetSecondarySubtitlePosition(_) => ("secondary_position", String::new()),
        SetIntroSkipMode(_) => ("intro_mode", String::new()),
        SkipSegment { token } => ("skip", token.clone()),
        DismissSkipSegment { token } => ("skip_dismiss", token.clone()),
        AddBookmark { .. } => ("bookmark_add", String::new()),
        EditBookmark { id, .. } => ("bookmark_edit", id.clone()),
        DeleteBookmark { id } => ("bookmark_delete", id.clone()),
        SeekBookmark { id } => ("bookmark_seek", id.clone()),
        TryAnotherStream => ("try_another", String::new()),
        RetrySubtitleDiscovery => ("subtitle_retry", String::new()),
        RefreshSubtitleTracks => ("subtitle_refresh", String::new()),
        CancelSubtitleDownload { .. } => ("subtitle_cancel", String::new()),
        SetDecoder(_) => ("decoder", String::new()),
        SetBrightness(_) => ("brightness", String::new()),
        _ => return None,
    };
    Some((name, id, *session))
}

static SESSION_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

static FOREGROUND: AtomicBool = AtomicBool::new(true);

pub(super) fn is_foreground() -> bool {
    FOREGROUND.load(Ordering::Acquire)
}
static BOOT: LazyLock<u64> = LazyLock::new(|| {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
});

#[cfg(any(target_os = "android", test))]
pub(crate) fn playback_foreground(active: bool) {
    FOREGROUND.store(active, Ordering::Release);
    if !active {
        profile_policy::suspend();
    }
}

impl Bridge {
    fn remote_stop_queue(&self) {
        let mut state = self.shared.lock().unwrap();
        let remote = &mut state.remote_playback;
        if remote.queue_stop_request().is_none() {
            return;
        }
        drop(state);
        self.remote_tick();
    }

    pub(super) fn remote_start_queue(&self, item_key: Option<&str>) {
        let mut state = self.shared.lock().unwrap();
        let remote = &mut state.remote_playback;
        if remote.target.is_empty() || remote.queued.len() >= 32 {
            return;
        }
        let expected_session = remote.snapshot.as_ref().and_then(|s| s.session);
        remote.queued.push_back(Request::QueueStart {
            profile_id: profiles::current_id(),
            item_key: item_key.map(str::to_owned),
            expected_session,
        });
        drop(state);
        if let Some(app) = self.app() {
            app.global::<crate::QueueBridge>().set_open(false);
            app.set_remote_controls_open(true);
        }
        self.remote_tick();
    }

    pub(super) fn remote_queue_action(&self, action: PlaybackAction) {
        if matches!(action, PlaybackAction::QueueStop) {
            self.remote_stop_queue();
            return;
        }
        let session = self
            .shared
            .lock()
            .unwrap()
            .remote_playback
            .snapshot
            .as_ref()
            .and_then(|s| s.session);
        if let Some(session) = session {
            self.queue_remote_action(session, action);
        }
    }

    fn receive_queue_start(
        &self,
        peer: PeerContext,
        key: Option<&str>,
        expected: Option<SessionId>,
        continuation: bool,
        done: Completion,
    ) {
        if (if continuation {
            key.map_or_else(
                || Err("Missing queue item".to_owned()),
                |key| self.continue_queue_from(key),
            )
        } else {
            self.start_queue(key)
        })
        .is_err()
        {
            done(Response::Error(PlaybackError::NotFound));
            return;
        }
        let Some((run_id, entry)) = self.queue_run_entry() else {
            done(Response::Error(PlaybackError::NotFound));
            return;
        };
        let video = read_episodes_cache_for(&entry.type_, &entry.series_id)
            .unwrap_or_default()
            .into_iter()
            .find(|v| v.id == entry.episode_id)
            .unwrap_or_else(|| entry.video());
        if entry.type_ != "movie"
            && (if episode_has_air_date(&video) {
                !episode_is_out(&video, today_days())
            } else {
                entry.source_preference.is_none()
            })
        {
            self.pause_queue();
            done(Response::Error(PlaybackError::NotFound));
            return;
        }
        let profile = profiles::capture();
        let bridge = self.clone();
        let owner = peer.clone();
        self.lookup_remote_streams(
            peer,
            entry.identity(),
            Box::new(move |response| {
                if !profiles::is_current(&profile)
                    || !owner.is_authorized()
                    || bridge
                        .queue_run_entry()
                        .is_none_or(|(id, current)| id != run_id || current.key() != entry.key())
                    || bridge.playback_snapshot().session != expected
                {
                    done(Response::Error(PlaybackError::StaleSession));
                    return;
                }
                let Response::Offers(offers) = response else {
                    bridge.pause_queue();
                    done(response);
                    return;
                };
                let rows: Vec<_> = {
                    let state = bridge.shared.lock().unwrap();
                    offers
                        .iter()
                        .filter_map(|offer| {
                            state
                                .remote_playback
                                .offers
                                .get(&offer.id)
                                .map(|stored| (offer.id.clone(), stored.stream.clone()))
                        })
                        .collect()
                };
                let preference = entry.source_preference.clone().or_else(|| {
                    stream_series_scope(&entry.type_, &entry.series_id)
                        .and_then(|id| bridge.last_stream.series_preference(&id, now_secs()))
                });
                let candidate = playback_end::automatic_choice_with_rules(
                    &rows.iter().map(|(_, row)| row.clone()).collect::<Vec<_>>(),
                    preference.as_ref(),
                    active_torrent_settings().enabled,
                    &bridge.effective_stream_filter_rules(),
                );
                let id = candidate.and_then(|candidate| {
                    rows.iter()
                        .find(|(_, row)| row.id == candidate.id)
                        .map(|(id, _)| id.clone())
                });
                let Some(id) = id else {
                    bridge.pause_queue();
                    done(Response::Error(PlaybackError::NotFound));
                    return;
                };
                if !profile_policy::allows_title(
                    &profiles::ProfileStore::capture(),
                    &entry.type_,
                    &entry.series_id,
                ) || bridge.sleep_timer_blocks_successor(&entry.identity())
                {
                    done(Response::Error(PlaybackError::Unavailable));
                    return;
                }
                bridge.sleep_timer_note_successor(entry.identity(), run_id);
                bridge.preserve_queue_on_close(true);
                let result = bridge.start_remote_offer(&owner, &id, expected);
                bridge.preserve_queue_on_close(false);
                done(result);
            }),
        );
    }
    fn reconcile_remote_polling_engine(&self, engine: &Arc<nova_sync::SyncEngine>) {
        let changed = self
            .shared
            .lock()
            .unwrap()
            .remote_playback
            .reconcile_polling_engine(engine);
        if !changed {
            return;
        }
        let Some(app) = self.app() else { return };
        app.set_remote_connected(false);
        app.set_remote_has_playing_devices(false);
        app.set_remote_has_ready_devices(false);
        app.set_remote_devices(Default::default());
        app.set_remote_replacement_token(SharedString::default());
        app.set_remote_offers(Default::default());
        if app.get_stream_selector_open() && self.remote_output_selected() {
            // The old lookup completion is deliberately rejected. Release its
            // loading state so Reload can start a lookup against this engine.
            app.set_streams_searching(false);
            app.set_streams(Default::default());
            app.set_stream_total(0);
            app.set_streams_hint(error_text(&PlaybackError::Unavailable).into());
        }
        if app.get_remote_devices_open() || app.get_remote_controls_open() {
            app.recover_back_focus();
        }
    }

    fn remote_control_enabled(&self) -> bool {
        self.shared
            .lock()
            .unwrap()
            .cache_settings
            .remote_control_enabled
    }

    pub(super) fn wire_remote_playback(&self) {
        let Some(app) = self.app() else { return };
        let b = self.clone();
        app.on_remote_device_refresh(move || b.refresh_playback_devices());
        let b = self.clone();
        app.on_remote_device_open(move |id| b.open_remote_controls(id.as_str()));
        let b = self.clone();
        app.on_remote_device_selected(move |id| b.select_playback_output(id.as_str()));
        let b = self.clone();
        app.on_remote_device_close(move || b.remote_disconnect());
        let b = self.clone();
        app.on_remote_action(move |action, value, token| {
            b.remote_ui_action(action.as_str(), value, token.as_str())
        });
        let b = self.clone();
        app.on_remote_semantic_action(move |name, value, id, text, session| {
            b.remote_semantic_action(
                name.as_str(),
                value,
                id.as_str(),
                text.as_str(),
                session.as_str(),
            );
        });
        let b = self.clone();
        app.on_remote_controls_visual_closed(move || b.remote_controls_visual_closed());
        let b = self.clone();
        app.on_remote_stream_picked(move |index| {
            b.remote_stream_selected(index.max(0) as usize);
        });
        let b = self.clone();
        app.on_remote_replacement_confirmed(move |token, accept| {
            b.confirm_remote_replacement(token.as_str(), accept)
        });
    }

    pub(super) fn attach_playback_service(&self, engine: &Arc<nova_sync::SyncEngine>) {
        if !self.remote_control_enabled() {
            engine.set_playback_handler(None);
            return;
        }
        let bridge = self.clone();
        engine.set_playback_handler(Some(Arc::new(move |peer, request, done| {
            let bridge = bridge.clone();
            // Completion drops if the app event loop has shut down; the transport
            // times out. A headless job never installs this adapter.
            let _ = crate::app::profiles::invoke_from_event_loop(move || {
                bridge.receive_playback_request(peer, request, done)
            });
        })));
    }

    /// Revoke queued receiver work immediately without stopping local playback
    /// or the independent sync service. Reattaching advances the adapter epoch,
    /// so work accepted before an opt-out cannot become valid after re-enabling.
    pub(super) fn remote_control_policy_changed(&self, enabled: bool) {
        if let Some(engine) = nova_sync::engine() {
            if enabled {
                self.attach_playback_service(&engine);
            } else {
                engine.set_playback_handler(None);
            }
        }
        if !enabled {
            let release = {
                let mut state = self.shared.lock().unwrap();
                let remote = &mut state.remote_playback;
                remote.offers.clear();
                let release = remote
                    .preview_owner
                    .as_deref()
                    .is_some_and(|owner| owner != "local");
                if release {
                    remote.preview_owner = None;
                    remote.preview_seen = None;
                }
                release
            };
            if release {
                let _ = self.execute_playback_action(PlaybackAction::EndSpeedPreview);
            }
        }
    }

    /// A held preview has one input owner. Local release cannot cancel a
    /// remote hold, and a disconnected old connection cannot cancel a new one.
    pub(super) fn prepare_speed_preview(
        &self,
        action: &PlaybackAction,
        peer: Option<&PeerContext>,
    ) -> Result<bool, String> {
        if !matches!(
            action,
            PlaybackAction::BeginSpeedPreview | PlaybackAction::EndSpeedPreview
        ) {
            return Ok(true);
        }
        let owner = peer.map(|p| p.peer_id.as_str()).unwrap_or("local");
        let epoch = peer.map(|p| p.requester_epoch).unwrap_or(0);
        let connection = peer.map(|p| p.connection_id).unwrap_or(0);
        let mut state = self.shared.lock().unwrap();
        let r = &mut state.remote_playback;
        let matches = r.preview_owner.as_deref() == Some(owner)
            && r.preview_epoch == epoch
            && r.preview_connection == connection;
        if *action == PlaybackAction::BeginSpeedPreview {
            // A current authenticated connection from the same paired owner
            // can reclaim its hold before the old connection's cleanup runs.
            // End and cleanup still require the exact original lease.
            if r.preview_owner
                .as_deref()
                .is_some_and(|current| current != owner)
            {
                return Err("Speed preview belongs to another input".into());
            }
            if !self.app().is_some_and(|app| app.get_playback_started()) {
                return Err("Playback has not started".into());
            }
            r.preview_owner = Some(owner.into());
            r.preview_epoch = epoch;
            r.preview_connection = connection;
            r.preview_seen = peer.map(|_| Instant::now());
            Ok(true)
        } else if matches || (peer.is_none() && r.preview_owner.is_none()) {
            r.preview_owner = None;
            r.preview_seen = None;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// The app went to the background (screen off, another app). Keep the
    /// remote controls and their target open so returning resumes them: drop
    /// only the connection, transient holds and requests in flight. Polling
    /// pauses with the UI timer and restarts on its own when Nova returns.
    #[cfg(any(target_os = "android", test))]
    pub(super) fn remote_suspend(&self) {
        self.suspend_profile_management();
        let _ = self.execute_playback_action(PlaybackAction::EndSpeedPreview);
        let peers = {
            let mut state = self.shared.lock().unwrap();
            state.remote_playback.preview_owner = None;
            state.remote_playback.preview_seen = None;
            state.remote_playback.suspend_controller()
        };
        if let Some(app) = self.app() {
            app.set_remote_loading(false);
            if app.get_remote_controls_open() {
                self.show_remote_connecting(&app);
            }
        }
        if let Some(engine) = nova_sync::engine() {
            for peer in &peers {
                engine.disconnect_playback(peer);
            }
        }
    }

    /// The controls have no live connection but are still trying to get one.
    fn show_remote_connecting(&self, app: &AppWindow) {
        let lost = self
            .shared
            .lock()
            .unwrap()
            .remote_playback
            .snapshot
            .is_some();
        app.set_remote_connected(false);
        app.set_remote_error(SharedString::default());
        app.set_remote_loading(!lost);
        app.set_remote_reconnecting(lost);
    }

    pub(super) fn playback_closed(&self) {
        self.shared.lock().unwrap().remote_playback.ended();
    }

    /// Party ownership supersedes any old local or paired-controller hold.
    pub(super) fn release_speed_preview_for_party(&self) {
        {
            let mut state = self.shared.lock().unwrap();
            state.remote_playback.preview_owner = None;
            state.remote_playback.preview_seen = None;
        }
        let _ = self.execute_playback_action(PlaybackAction::EndSpeedPreview);
    }

    fn playback_snapshot(&self) -> PlaybackSnapshot {
        let Some(app) = self.app() else {
            return PlaybackSnapshot::default();
        };
        let skip_token = self.intro_skip_offer_token().unwrap_or_default();
        let source = self.player.screenshot_session();
        let source_offers = self.current_playback_identity().is_some();
        let state = self.shared.lock().unwrap();
        // Wait for a local profile choice before exposing its playback state.
        if !state.cache_settings.remote_control_enabled || app.get_profiles_require_selection() {
            return PlaybackSnapshot::default();
        }
        let remote = &state.remote_playback;
        let started = app.get_playback_started();
        let active = remote.session.is_some();
        let ready = FOREGROUND.load(Ordering::Acquire)
            && remote.role != Role::Remote
            && !state.party.active();
        let tracks = |model: slint::ModelRc<crate::TrackRow>, audio, selected| {
            let rows = model
                .iter()
                .enumerate()
                .filter(|(index, row)| *index < MAX_REMOTE_TRACKS || row.index == selected)
                .map(|(_, row)| {
                    let online = self
                        .player
                        .online_subtitle(row.index)
                        .map(|s| s.url)
                        .unwrap_or_default();
                    PlaybackTrack {
                        id: row.index,
                        token: remote_entity_id(
                            't',
                            &format!(
                                "{source}:{audio}:{}:{}:{}:{online}",
                                row.index, row.title, row.lang
                            ),
                        ),
                        label: remote_display_text(
                            &format!("{} {}", row.title, row.lang),
                            MAX_REMOTE_LABEL_BYTES,
                        )
                        .replace('\n', " "),
                    }
                })
                .collect();
            bounded_tracks(rows, selected)
        };
        let audio_track = self.player.selected_track_id(true);
        let subtitle_track = self.player.selected_track_id(false);
        let secondary_track = app
            .get_secondary_sub_tracks()
            .iter()
            .find(|row| row.selected)
            .map_or(-1, |row| row.index);
        let duration = (app.get_duration() as f64).max(0.0);
        let valid_time = |position: f64| {
            position.is_finite() && position >= 0.0 && (duration <= 0.0 || position <= duration)
        };
        let chapters = app
            .get_player_chapters()
            .iter()
            .filter(|row| valid_time(f64::from(row.position)))
            .take(MAX_REMOTE_CHAPTERS + 1)
            .map(|row| PlaybackChapter {
                id: format!("c{:016x}", f64::from(row.position).to_bits()),
                label: remote_display_text(row.title.as_str(), MAX_REMOTE_LABEL_BYTES)
                    .replace('\n', " "),
                time: f64::from(row.position),
            })
            .collect::<Vec<_>>();
        let bookmarks = app
            .get_scene_bookmarks()
            .iter()
            .filter(|row| valid_time(f64::from(row.position)))
            .take(MAX_REMOTE_BOOKMARKS + 1)
            .map(|row| PlaybackBookmark {
                id: remote_entity_id('b', row.id.as_str()),
                note: remote_display_text(row.note.as_str(), MAX_REMOTE_NOTE_BYTES)
                    .replace('\n', " "),
                time: f64::from(row.position),
            })
            .collect::<Vec<_>>();
        #[cfg(target_os = "android")]
        let volume = android_player::player_volume() as f64;
        #[cfg(not(target_os = "android"))]
        let volume = app.get_volume() as f64;
        let unnamed_file = state
            .playback_intent
            .as_ref()
            .is_some_and(|intent| intent.context.own_file && intent.context.media_id.is_empty());
        PlaybackSnapshot {
            sleep_timer: state
                .sleep_timer
                .snapshot(crate::player::elapsed_realtime_ms()),
            ready,
            role: if remote.role == Role::Remote {
                PlaybackRole::Remote
            } else {
                PlaybackRole::Local
            },
            session: remote.session,
            // The name of the user's own file stays on this device.
            title: if unnamed_file {
                text::tr("A video file").to_owned()
            } else {
                remote_display_text(app.get_player_show_title().as_str(), 512).replace('\n', " ")
            },
            episode: if unnamed_file {
                String::new()
            } else {
                remote_display_text(app.get_player_episode_title().as_str(), 512).replace('\n', " ")
            },
            phase: if !active {
                PlaybackPhase::Idle
            } else if self.player.playback_failed() {
                PlaybackPhase::Failed
            } else if !started {
                PlaybackPhase::Loading
            } else if app.get_is_paused() {
                PlaybackPhase::Paused
            } else {
                PlaybackPhase::Playing
            },
            paused: app.get_is_paused(),
            time: app.get_position() as f64,
            duration: app.get_duration() as f64,
            volume,
            muted: app.get_muted(),
            speed: self.player.effective_playback_speed() as f64,
            fullscreen: app.get_is_fullscreen(),
            audio_tracks: tracks(app.get_audio_tracks(), true, audio_track),
            subtitle_tracks: tracks(app.get_sub_tracks(), false, subtitle_track),
            audio_track,
            subtitle_track,
            secondary_subtitle_tracks: tracks(
                app.get_secondary_sub_tracks(),
                false,
                secondary_track,
            ),
            secondary_subtitle_track: secondary_track,
            secondary_subtitle_position: app.get_secondary_subtitle_position_index(),
            subtitle_style: std::array::from_fn(|i| {
                app.get_effective_subtitle_style()
                    .row_data(i)
                    .unwrap_or_default() as f64
            }),
            chapters_truncated: chapters.len() > MAX_REMOTE_CHAPTERS,
            bookmarks_truncated: bookmarks.len() > MAX_REMOTE_BOOKMARKS,
            chapters: chapters.into_iter().take(MAX_REMOTE_CHAPTERS).collect(),
            bookmarks: bookmarks.into_iter().take(MAX_REMOTE_BOOKMARKS).collect(),
            bookmark_notice: remote_display_text(app.get_scene_bookmark_notice().as_str(), 512)
                .replace('\n', " "),
            intro_skip_mode: app.get_intro_skip_override_index(),
            skip_segment_kind: app.get_skip_segment_kind(),
            skip_token,
            subtitle_addon_status: app.get_subtitle_addon_status(),
            decoder: app.get_decoder_selected().clamp(0, 2),
            brightness: app.get_player_brightness() as f64,
            automatic_recovery: app.get_automatic_stream_recovery_visible(),
            resume_prompt: app.get_resume_prompt_visible(),
            next_episode_prompt: app.get_next_episode_visible(),
            next_episode_token: app.get_next_episode_token().to_string(),
            next_episode_media: state.playback.as_ref().and_then(|p| {
                if !app.get_next_episode_visible()
                    || p.series_id.len() > 1024
                    || p.next_episode_id.len() > 1024
                {
                    return None;
                }
                let video = state
                    .modal_item
                    .as_ref()
                    .filter(|m| m.id == p.series_id)
                    .map(|m| &m.videos)
                    .unwrap_or(&remote.receiver_videos)
                    .iter()
                    .find(|v| v.id == p.next_episode_id)?;
                Some(MediaIdentity {
                    media_type: "series".into(),
                    title_id: p.series_id.clone(),
                    episode_id: video.id.clone(),
                    title: remote_display_text(app.get_player_show_title().as_str(), 512)
                        .replace('\n', " "),
                    episode: remote_display_text(&stream_episode_context_label(video), 512),
                })
            }),
            screenshot_busy: app.get_screenshot_busy(),
            screenshot_saved: remote.screenshot_saved,
            screenshot_failed: remote.screenshot_failed,
            capabilities: PlaybackCapabilities {
                queue: state.watch_queue.active(),
                sleep_timer: active && app.get_player_open(),
                sleep_timer_episodes: active
                    && state
                        .playback
                        .as_ref()
                        .and_then(|p| p.history.as_ref())
                        .is_some_and(|history| history.type_ == "series"),
                pause: started,
                seek: started,
                volume: started,
                mute: started,
                speed: started,
                tracks: started,
                fullscreen: active && !cfg!(target_os = "android"),
                screenshot: started && !app.get_screenshot_busy(),
                stop: active,
                resume: app.get_resume_prompt_visible(),
                next_episode: app.get_next_episode_visible(),
                chapters: started && app.get_player_chapters().row_count() > 0,
                subtitle_style: started,
                secondary_subtitles: started && source_offers,
                intro_skip: started,
                bookmarks: started && source_offers,
                source_recovery: active && app.get_try_another_stream_available(),
                source_offers: active && source_offers,
                subtitle_discovery: started,
                decoder: started
                    && cfg!(any(
                        target_os = "android",
                        target_os = "windows",
                        target_os = "linux"
                    )),
                brightness: started && cfg!(target_os = "android"),
            },
            queue: state.watch_queue.status(
                &profiles::current_id(),
                if app.get_auto_next_preview() {
                    app.get_auto_next_seconds().max(0) as u32
                } else {
                    0
                },
            ),
            revision: remote.sequence,
        }
    }

    fn receive_playback_request(&self, peer: PeerContext, request: Request, done: Completion) {
        // Revocation and disconnection cleanup only releases this controller's
        // held preview, and must still run after its authority has expired.
        if matches!(request, Request::ReleasePreview) {
            let owned = {
                let mut state = self.shared.lock().unwrap();
                if state.remote_playback.preview_owner.as_deref() == Some(&peer.peer_id)
                    && (peer.requester_epoch == 0
                        || state.remote_playback.preview_epoch == peer.requester_epoch)
                    && (peer.connection_id == 0
                        || state.remote_playback.preview_connection == peer.connection_id)
                {
                    state.remote_playback.preview_owner = None;
                    state.remote_playback.preview_seen = None;
                    true
                } else {
                    false
                }
            };
            if owned {
                let _ = self.execute_playback_action(PlaybackAction::EndSpeedPreview);
            }
            done(Response::Accepted);
            return;
        }
        if !peer.is_authorized() || !self.remote_control_enabled() {
            done(Response::Error(PlaybackError::Unauthorized));
            return;
        }
        if !FOREGROUND.load(Ordering::Acquire) || self.app().is_none() {
            done(Response::Error(PlaybackError::Unavailable));
            return;
        }
        if self.app().is_some_and(|app| {
            app.get_profiles_require_selection() || app.global::<crate::MoreBridge>().get_pin_open()
        }) {
            let locked = profile_policy::entry_blocked()
                || self
                    .app()
                    .is_some_and(|app| app.global::<crate::MoreBridge>().get_pin_open());
            done(Response::Error(if locked {
                PlaybackError::Failed("profile_locked".into())
            } else {
                PlaybackError::Unavailable
            }));
            return;
        }
        if !matches!(request, Request::Snapshot)
            && (self.party_active() || self.shared.lock().unwrap().casting.reserved())
        {
            done(Response::Error(PlaybackError::Busy));
            return;
        }
        if !request.valid_payload() {
            done(Response::Error(PlaybackError::InvalidRequest));
            return;
        }
        match request {
            Request::Snapshot => {
                let mut state = self.shared.lock().unwrap();
                if state.remote_playback.preview_owner.as_deref() == Some(&peer.peer_id)
                    && state.remote_playback.preview_epoch == peer.requester_epoch
                    && state.remote_playback.preview_connection == peer.connection_id
                {
                    state.remote_playback.preview_seen = Some(Instant::now());
                }
                drop(state);
                done(Response::Snapshot(self.playback_snapshot()));
            }
            Request::QueueStop {
                profile_id,
                run_id,
                expected_session,
            } => {
                let snapshot = self.playback_snapshot();
                if profile_id != profiles::current_id() {
                    done(Response::Error(PlaybackError::Unavailable));
                    return;
                }
                if snapshot.session != expected_session
                    || snapshot
                        .queue
                        .as_ref()
                        .is_none_or(|queue| queue.run_id != run_id)
                {
                    done(Response::Error(PlaybackError::StaleSession));
                    return;
                }
                self.stop_queue();
                done(Response::Snapshot(self.playback_snapshot()));
            }
            Request::QueueStart {
                profile_id,
                item_key,
                expected_session,
            } => {
                if profile_id != profiles::current_id() {
                    done(Response::Error(PlaybackError::Unavailable));
                    return;
                }
                if self.playback_snapshot().session != expected_session {
                    done(Response::Error(PlaybackError::StaleSession));
                    return;
                }
                self.receive_queue_start(peer, item_key.as_deref(), expected_session, false, done);
            }
            Request::Lookup(media) => self.lookup_remote_streams(peer, media, done),
            Request::Start {
                offer_id,
                expected_session,
            } => done(self.start_remote_offer(&peer, &offer_id, expected_session)),
            Request::CurrentOffers { session } => {
                self.lookup_current_remote_streams(peer, session, done)
            }
            Request::Command { session, action } => {
                let snapshot = self.playback_snapshot();
                if snapshot.session != Some(session) {
                    done(Response::Error(PlaybackError::StaleSession));
                    return;
                }
                if !snapshot.ready {
                    done(Response::Error(PlaybackError::Busy));
                    return;
                }
                let action = match self.resolve_remote_action(&snapshot, action) {
                    Ok(action) => action,
                    Err(error) => {
                        done(Response::Error(error));
                        return;
                    }
                };
                if matches!(action, PlaybackAction::QueueSkip) {
                    if let Some(next) = self.queue_successor() {
                        self.queue_skip_cursor(&next.key());
                        self.receive_queue_start(
                            peer,
                            Some(&next.key()),
                            Some(session),
                            true,
                            done,
                        );
                    } else {
                        self.stop_queue();
                        done(Response::Snapshot(self.playback_snapshot()));
                    }
                    return;
                }
                done(
                    match self.dispatch_playback_action_from(action, Some(&peer)) {
                        Ok(()) => Response::Accepted,
                        Err(_) => Response::Error(PlaybackError::Failed(String::new())),
                    },
                );
            }
            Request::ReleasePreview => unreachable!("handled before authority check"),
        }
    }

    fn resolve_remote_action(
        &self,
        snapshot: &PlaybackSnapshot,
        action: PlaybackAction,
    ) -> Result<PlaybackAction, PlaybackError> {
        let action = validate_remote_action(snapshot, action)?;
        // Scene IDs contain local media keys; only the opaque token crosses
        // the connection. Resolve it again at acceptance, never by row index.
        let resolve = |token: &str| {
            self.app().and_then(|app| {
                app.get_scene_bookmarks()
                    .iter()
                    .find(|row| remote_entity_id('b', row.id.as_str()) == token)
                    .map(|row| row.id.to_string())
            })
        };
        Ok(match action {
            PlaybackAction::EditBookmark { id, note } => PlaybackAction::EditBookmark {
                id: resolve(&id).ok_or(PlaybackError::NotFound)?,
                note,
            },
            PlaybackAction::DeleteBookmark { id } => PlaybackAction::DeleteBookmark {
                id: resolve(&id).ok_or(PlaybackError::NotFound)?,
            },
            PlaybackAction::SeekBookmark { id } => PlaybackAction::SeekBookmark {
                id: resolve(&id).ok_or(PlaybackError::NotFound)?,
            },
            action => action,
        })
    }

    fn queue_remote_action(&self, session: SessionId, action: PlaybackAction) {
        if !action.valid_payload() {
            return;
        }
        let mut state = self.shared.lock().unwrap();
        // A bounded command queue preserves order without replay on reconnect.
        let r = &mut state.remote_playback;
        if r.role != Role::Remote
            || r.target.is_empty()
            || r.snapshot.as_ref().and_then(|s| s.session) != Some(session)
        {
            return;
        }
        r.interacting_until = Some(Instant::now() + Duration::from_secs(1));
        if matches!(
            action,
            PlaybackAction::SeekAbsolute(_)
                | PlaybackAction::SeekRelative(_)
                | PlaybackAction::Stop
                | PlaybackAction::Resume(_)
                | PlaybackAction::CancelResume
        ) {
            r.scene_resume = None;
        }
        // Only consecutive slider updates commute. Searching further back
        // could move a new absolute seek before an intervening relative seek,
        // or a new speed before ResetSpeed, reversing the user's final intent.
        if matches!(
            action,
            PlaybackAction::SeekAbsolute(_)
                | PlaybackAction::SetVolume(_)
                | PlaybackAction::SetSpeed(_)
        ) && let Some(old) = r.queued.back_mut()
            && matches!(old, Request::Command { session: old_session, action: old_action } if *old_session == session && std::mem::discriminant(old_action) == std::mem::discriminant(&action))
        {
            *old = Request::Command { session, action };
            drop(state);
            self.remote_tick();
            return;
        }
        if action == PlaybackAction::EndSpeedPreview {
            // Releasing before Begin has left the queue cancels that Begin.
            // Sending End first and then Begin would leave a permanent hold.
            r.queued.retain(|request| !matches!(request, Request::Command { session: held_session, action: PlaybackAction::BeginSpeedPreview } if *held_session == session));
        }
        let critical = matches!(
            action,
            PlaybackAction::Stop | PlaybackAction::EndSpeedPreview | PlaybackAction::CancelResume
        );
        if critical {
            if action == PlaybackAction::Stop {
                r.queued.clear();
            }
            if r.queued.len() >= 32 {
                r.queued.pop_back();
            }
            r.queued.push_front(Request::Command { session, action });
        } else if r.queued.len() < 32 {
            r.queued.push_back(Request::Command { session, action });
        } else {
            let metadata = semantic_request(&Request::Command { session, action });
            drop(state);
            if let Some((name, id, session)) = metadata {
                self.publish_remote_semantic_ack(name, &id, session, false);
            }
            return;
        }
        drop(state);
        self.remote_tick();
    }

    /// Refresh presentation only: a locale change must not reconnect or mutate
    /// receiver state, capabilities, prompts, or queued actions.
    pub(super) fn refresh_remote_language_text(&self) {
        let Some(app) = self.app() else { return };
        let rows = app
            .get_remote_devices()
            .iter()
            .map(|mut row| {
                row.status = text::tr(if row.ready {
                    "Available"
                } else {
                    "Open Nova to connect"
                })
                .into();
                row
            })
            .collect::<Vec<_>>();
        app.set_remote_devices(Rc::new(VecModel::from(rows)).into());
        let snapshot = self.shared.lock().unwrap().remote_playback.snapshot.clone();
        if let Some(snapshot) = snapshot {
            app.set_remote_phase(remote_phase_text(&snapshot).into());
            app.set_remote_prompt(remote_prompt_text(&snapshot).into());
        }
        if app.get_remote_devices_open() || app.get_remote_controls_open() {
            app.recover_back_focus();
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(all(test, feature = "desktop"))]
#[path = "remote_playback_tests.rs"]
mod integration_tests;

#[cfg(test)]
#[path = "remote_polling_tests.rs"]
mod polling_tests;

#[cfg(test)]
mod offer_hint_tests {
    use super::*;

    #[test]
    fn backgrounding_keeps_the_remote_target_and_clears_work_in_flight() {
        let mut state = State {
            target: "receiver".into(),
            in_flight: true,
            lookup_in_flight: true,
            generation: 7,
            ..State::default()
        };
        state.queued.push_back(Request::Snapshot);
        state.interacting_until = Some(Instant::now());
        assert_eq!(state.suspend_controller(), ["receiver"]);
        assert_eq!(state.target, "receiver");
        assert!(!state.in_flight && !state.lookup_in_flight);
        assert!(state.queued.is_empty() && state.interacting_until.is_none());
        assert_ne!(state.generation, 7, "late responses must be dropped");
    }

    #[test]
    fn offer_hints_round_trip_inside_bounded_opaque_ids() {
        for hint in [OfferHint::None, OfferHint::LastUsed, OfferHint::Recommended] {
            let id = format!("{}:{}{}", u64::MAX, u64::MAX, hint.suffix());
            assert!(id.len() <= 64, "controllers reject longer offer IDs");
            assert_eq!(offer_hint(&id), hint);
        }
        // Older receivers send bare IDs.
        assert_eq!(offer_hint("1700000000:12"), OfferHint::None);
    }
}
