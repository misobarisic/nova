//! Ephemeral end-of-episode offer; selecting a source remains explicit.
use super::*;

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

pub(super) fn new_session() -> u64 {
    NEXT_SESSION.fetch_add(1, Ordering::Relaxed)
}

fn near_prefetch(position: f64, duration: f64) -> bool {
    position.is_finite()
        && duration.is_finite()
        && duration > 0.0
        && position >= duration - 120.0_f64.min(duration * 0.1) - 30.0_f64.min(duration * 0.05)
}

fn near_end(position: f64, duration: f64) -> bool {
    position.is_finite()
        && duration.is_finite()
        && duration > 0.0
        && position >= duration - 120.0_f64.min(duration * 0.1)
}

// A successor is relative to the playing episode, never to watched history.
// Don't leap over an unaired in-scope successor to offer a later episode.
pub(super) fn successor<'a>(
    series_id: &str,
    videos: &'a [Video],
    current: &str,
    today: i64,
) -> Option<&'a Video> {
    let policy = nova_config::progress::active_progress_policy(series_id);
    // The footer, the banner and the end menu ask this on every 250 ms tick;
    // each answer grouped and sorted the whole episode list under the shared
    // lock. Same list, episode, day and policy: reuse. The list is compared by
    // what decides the answer, as a refresh can correct a date in place.
    let key = SuccessorKey {
        series: series_id.to_owned(),
        current: current.to_owned(),
        today,
        videos: schedule_fingerprint(videos),
        policy: policy.clone(),
    };
    let remembered = SUCCESSOR.with(|memo| {
        memo.borrow()
            .as_ref()
            .filter(|(old, _)| *old == key)
            .map(|(_, found)| found.clone())
    });
    if let Some(found) = remembered {
        return match found {
            Some((index, id)) => videos.get(index).filter(|v| v.id == id),
            None => None,
        };
    }
    let next = successor_uncached(videos, current, today, &policy);
    let found = next.map(|next| {
        let index = videos
            .iter()
            .position(|v| std::ptr::eq(v, next))
            .unwrap_or_default();
        (index, next.id.clone())
    });
    SUCCESSOR.with(|memo| *memo.borrow_mut() = Some((key, found)));
    next
}

/// Every field of the list that `successor_uncached` reads.
fn schedule_fingerprint(videos: &[Video]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    videos.len().hash(&mut hasher);
    for video in videos {
        (
            &video.id,
            video.season,
            video.episode_number(),
            &video.released,
        )
            .hash(&mut hasher);
    }
    hasher.finish()
}

#[derive(PartialEq)]
struct SuccessorKey {
    series: String,
    current: String,
    today: i64,
    videos: u64,
    policy: nova_config::progress::ProgressPolicy,
}

type SuccessorMemo = Option<(SuccessorKey, Option<(usize, String)>)>;

thread_local! {
    static SUCCESSOR: std::cell::RefCell<SuccessorMemo> = const { std::cell::RefCell::new(None) };
}

fn successor_uncached<'a>(
    videos: &'a [Video],
    current: &str,
    today: i64,
    policy: &nova_config::progress::ProgressPolicy,
) -> Option<&'a Video> {
    // Absolute-numbered episodes (no season) form their own bucket after the
    // numbered seasons, so such shows still get a successor.
    let mut unseasoned: Vec<&Video> = videos.iter().filter(|v| v.season.is_none()).collect();
    unseasoned.sort_by_key(|v| v.episode_number().unwrap_or(u32::MAX));
    let ordered: Vec<_> = ordered_seasons(videos)
        .into_iter()
        .flat_map(|season| season_episodes(videos, season))
        .chain(unseasoned)
        .filter(|v| v.id == current || v.episode_number().is_some_and(|n| n > 0))
        .collect();
    let index = ordered.iter().position(|v| v.id == current)?;
    let next = *ordered
        .iter()
        .skip(index + 1)
        .find(|v| policy.includes(&v.id, v.season))?;
    episode_is_out(next, today).then_some(next)
}

thread_local! {
    // TV Up Next "Play now": the opened picker (episode, stream search
    // generation) whose results should start on their own. UI thread only;
    // any new search, pick or navigation outdates it.
    static PLAY_NOW: std::cell::RefCell<Option<(String, u64)>> = const { std::cell::RefCell::new(None) };
}

// Any manual pick outdates a pending Play now.
pub(super) fn cancel_play_now() {
    PLAY_NOW.with(|armed| armed.borrow_mut().take());
}

fn token(session: u64, episode: &str) -> String {
    format!("{session}:{episode}")
}

fn footer_token(session: u64, source: u64, profile: u64, episode: &str) -> String {
    format!("footer:{session}:{source}:{profile}:{episode}")
}

// Only existing inventory is inspected here. Availability never discovers a
// source or starts a player, and remains independent of the timed banner.
fn footer_successor(state: &Shared, today: i64) -> Option<(u64, String, String)> {
    if !state.remote_playback.can_play_locally() || state.casting.active || state.casting.loading {
        return None;
    }
    let playing = state
        .playback
        .as_ref()
        .filter(|playing| playing.session != 0)?;
    let intent = state
        .playback_intent
        .as_ref()
        .filter(|intent| intent.local_successor_source(&playing.series_id, &playing.episode_id))?;
    if state.party.active() && !intent.party_bound_to(&state.party) {
        return None;
    }
    let modal = state
        .modal_item
        .as_ref()
        .filter(|modal| modal.id == playing.series_id && modal.type_ != "movie")?;
    let next = successor(&modal.id, &modal.videos, &playing.episode_id, today)?;
    modal
        .seasons
        .iter()
        .any(|season| Some(*season) == next.season)
        .then(|| (playing.session, playing.series_id.clone(), next.id.clone()))
}

impl Bridge {
    pub(super) fn clear_next_episode_prompt(&self) {
        self.shared.lock().unwrap().stream_prefetch_live_session = None;
        if let Some(app) = self.app() {
            Self::hide_next_episode_prompt(&app);
            Self::hide_next_episode_button(&app);
        }
    }

    // The source lookup intentionally starts before this offer. Hiding its UI
    // must not revoke the still-eligible playback session's speculative work.
    fn hide_next_episode_prompt(app: &AppWindow) {
        app.set_next_episode_visible(false);
        app.set_next_episode_token(SharedString::default());
        app.global::<crate::PlayerOsdBridge>()
            .set_next_episode_still(Image::default());
    }

    // The Up Next card / next-episode banner still: the successor's own
    // thumbnail under the player's episode-artwork choice (Settings → Home,
    // like the loading screen). Off, missing or spoiler-hidden leaves the
    // card text-only. The image arrives once per offer, never per tick.
    fn load_next_episode_still(&self, app: &AppWindow, offer_token: &str, next: &Video) {
        app.global::<crate::PlayerOsdBridge>()
            .set_next_episode_still(Image::default());
        let url = {
            let state = self.shared.lock().unwrap();
            let hidden = state
                .modal_item
                .as_ref()
                .is_some_and(|modal| spoiler::hidden(&state, &modal.type_, &modal.id, &next.id));
            if !state.cache_settings.player_episode_artwork || hidden {
                return;
            }
            next.thumbnail.clone().filter(|url| !url.is_empty())
        };
        let Some(url) = url else { return };
        let bridge = self.clone();
        let expected = offer_token.to_string();
        net::fetch_image(url, ImageUse::EpisodeThumbnail, move |pixels| {
            let Some(pixels) = pixels else { return };
            let _ = profiles::invoke_from_event_loop(move || {
                let Some(app) = bridge.app() else { return };
                // A later offer (or a hidden one) must not get this image.
                if app.get_next_episode_visible()
                    && app.get_next_episode_token().as_str() == expected
                {
                    app.global::<crate::PlayerOsdBridge>()
                        .set_next_episode_still(Image::from_rgba8(pixels));
                }
            });
        });
    }

    fn hide_next_episode_button(app: &AppWindow) {
        app.set_next_episode_button_available(false);
        app.set_next_episode_button_token(SharedString::default());
    }

    fn refresh_next_episode_button(&self, app: &AppWindow) {
        if !app.get_player_open()
            || !app.get_playback_started()
            || app.get_profiles_require_selection()
            || profile_policy::entry_blocked()
            || self.player.awaiting_start_confirmation()
            || self.player.playback_failed()
        {
            Self::hide_next_episode_button(app);
            return;
        }
        let offer = footer_successor(&self.shared.lock().unwrap(), today_days());
        if let Some((session, _, episode)) = offer {
            app.set_next_episode_button_token(
                footer_token(
                    session,
                    self.player.screenshot_session(),
                    profiles::capture().epoch,
                    &episode,
                )
                .into(),
            );
            app.set_next_episode_button_available(true);
        } else {
            Self::hide_next_episode_button(app);
        }
    }

    pub(super) fn refresh_next_episode_prompt(&self) {
        let Some(app) = self.app() else { return };
        self.refresh_next_episode_button(&app);
        self.refresh_next_episode_prefetch(&app);
        if !app.get_player_open()
            || !app.get_playback_started()
            || !near_end(app.get_position() as f64, app.get_duration() as f64)
        {
            Self::hide_next_episode_prompt(&app);
            return;
        }
        let offer = {
            let mut state = self.shared.lock().unwrap();
            let next = state.playback.as_ref().and_then(|playing| {
                if playing.session == 0 || playing.next_episode_dismissed {
                    return None;
                }
                let videos = state
                    .modal_item
                    .as_ref()
                    .filter(|m| m.id == playing.series_id)
                    .map(|m| &m.videos)?;
                // Detached receivers have inventory but no local source-picker
                // context. Only offer actions that choose_next_episode can run.
                successor(
                    &playing.series_id,
                    videos,
                    &playing.episode_id,
                    today_days(),
                )
                .cloned()
            });
            next.and_then(|next| {
                let playing = state.playback.as_mut()?;
                playing.next_episode_id.clone_from(&next.id);
                Some((playing.session, next))
            })
        };
        let Some((session, next)) = offer else {
            Self::hide_next_episode_prompt(&app);
            return;
        };
        let offer_token = token(session, &next.id);
        if app.get_next_episode_token().as_str() != offer_token {
            self.load_next_episode_still(&app, &offer_token, &next);
        }
        app.set_next_episode_token(offer_token.into());
        app.set_next_episode_title(episode_row_label(&next).into());
        app.set_next_episode_context(episode_badge(&next).into());
        app.set_next_episode_visible(true);
    }

    fn refresh_next_episode_prefetch(&self, app: &AppWindow) {
        let eligible = app.get_player_open()
            && app.get_playback_started()
            && !app.get_is_paused()
            && self.player.can_prefetch_streams();
        let request = {
            let mut state = self.shared.lock().unwrap();
            state.stream_prefetch_live_session =
                if eligible && state.cache_settings.prefetch_next_episode_streams {
                    state
                        .playback
                        .as_ref()
                        .filter(|p| {
                            !p.next_episode_dismissed
                                && state
                                    .modal_item
                                    .as_ref()
                                    .is_some_and(|m| m.id == p.series_id)
                        })
                        .map(|p| p.session)
                } else {
                    None
                };
            if !state.cache_settings.prefetch_next_episode_streams {
                if let Some(playing) = state.playback.as_mut() {
                    playing.next_episode_prefetched = None;
                }
                return;
            }
            if !eligible {
                if let Some(playing) = state.playback.as_mut() {
                    playing.next_episode_prefetched = None;
                }
                return;
            }
            if !near_prefetch(app.get_position() as f64, app.get_duration() as f64) {
                return;
            }
            let Some(playing) = state.playback.as_ref() else {
                return;
            };
            if playing.session == 0 || playing.next_episode_dismissed {
                return;
            }
            let Some(modal) = state
                .modal_item
                .as_ref()
                .filter(|m| m.id == playing.series_id)
            else {
                return;
            };
            let Some(next) = successor(&modal.id, &modal.videos, &playing.episode_id, today_days())
            else {
                return;
            };
            let key = stream_prefetch::PlaybackKey {
                session: playing.session,
                series: playing.series_id.clone(),
                episode: next.id.clone(),
                settings: nova_providers::plugin_settings::settings_generation(),
                owners: state
                    .installed
                    .iter()
                    .filter(|a| a.enabled && a.available)
                    .map(|a| (a.url.clone(), a.generation))
                    .collect(),
            };
            let playing = state.playback.as_mut().unwrap();
            if playing.next_episode_prefetched.as_ref() == Some(&key) {
                return;
            }
            playing.next_episode_prefetched = Some(key.clone());
            (key.episode, key.session)
        };
        self.prefetch_episode_streams(request.0, request.1);
    }

    pub(super) fn dismiss_next_episode(&self, offer_token: &str) {
        let mut state = self.shared.lock().unwrap();
        if let Some(p) = state.playback.as_mut()
            && p.session > 0
            && token(p.session, &p.next_episode_id) == offer_token
        {
            p.next_episode_dismissed = true;
            state.stream_prefetch_live_session = None;
            drop(state);
            if let Some(app) = self.app() {
                Self::hide_next_episode_prompt(&app);
                self.refresh_next_episode_button(&app);
            }
        }
    }

    /// TV Up Next "Play now" (tv.html): the same validated handoff as Choose
    /// streams, then the picker's results start the stream Nova would choose
    /// for automatic next (filters, then the series' remembered source
    /// family, else the top row). No usable stream leaves the list open.
    pub(super) fn play_next_episode_now(&self, offer_token: &str) {
        PLAY_NOW.with(|armed| armed.borrow_mut().take());
        let next = self
            .shared
            .lock()
            .unwrap()
            .playback
            .as_ref()
            .map(|playing| playing.next_episode_id.clone());
        self.choose_next_episode_streams(offer_token);
        // Watch parties keep their own source agreement; only an ordinary
        // local picker for the offered episode is armed.
        let Some(next) = next.filter(|id| !id.is_empty()) else {
            return;
        };
        // A refused handoff leaves the picker on the playing episode.
        if self.party_active() {
            return;
        }
        let generation = {
            let state = self.shared.lock().unwrap();
            if state
                .modal_item
                .as_ref()
                .is_none_or(|modal| modal.request_id != next)
            {
                return;
            }
            state.stream_generation
        };
        PLAY_NOW.with(|armed| *armed.borrow_mut() = Some((next, generation)));
        // Cached snapshots can complete the search before arming.
        self.resolve_play_now();
    }

    /// Called whenever the picker's stream search settles a response.
    pub(super) fn resolve_play_now(&self) {
        let Some((episode, generation)) = PLAY_NOW.with(|armed| armed.borrow().clone()) else {
            return;
        };
        if self.app().is_none_or(|app| app.get_player_open()) {
            cancel_play_now();
            return;
        }
        let rules = self.effective_stream_filter_rules();
        let pick = {
            let state = self.shared.lock().unwrap();
            let current = state.stream_generation == generation
                && state
                    .modal_item
                    .as_ref()
                    .is_some_and(|modal| modal.request_id == episode);
            if !current {
                drop(state);
                PLAY_NOW.with(|armed| armed.borrow_mut().take());
                return;
            }
            if !state.stream_pending.is_empty() {
                return;
            }
            let preference = state
                .modal_item
                .as_ref()
                .and_then(|modal| stream_series_scope(&modal.type_, &modal.id))
                .and_then(|id| {
                    self.last_stream
                        .series_preference(&id, nova_config::now_secs())
                });
            super::playback_end::automatic_choice_with_rules(
                &state.streams,
                preference.as_ref(),
                active_torrent_settings().enabled,
                &rules,
            )
            .and_then(|row| state.streams.iter().position(|shown| shown.id == row.id))
        };
        cancel_play_now();
        if let Some(index) = pick {
            self.stream_picked(index);
        }
    }

    pub(super) fn choose_next_episode_streams(&self, offer_token: &str) {
        let Some(app) = self.app() else { return };
        let footer = offer_token.starts_with("footer:");
        if !app.get_player_open() || !app.get_playback_started() {
            return;
        }
        let selection = if footer {
            if !app.get_next_episode_button_available()
                || app.get_next_episode_button_token().as_str() != offer_token
                || app.get_profiles_require_selection()
                || profile_policy::entry_blocked()
                || self.player.awaiting_start_confirmation()
                || self.player.playback_failed()
            {
                return;
            }
            footer_successor(&self.shared.lock().unwrap(), today_days()).and_then(
                |(session, series, episode)| {
                    (footer_token(
                        session,
                        self.player.screenshot_session(),
                        profiles::capture().epoch,
                        &episode,
                    ) == offer_token)
                        .then_some((series, episode))
                },
            )
        } else {
            if !app.get_next_episode_visible()
                || !near_end(app.get_position() as f64, app.get_duration() as f64)
            {
                return;
            }
            let state = self.shared.lock().unwrap();
            state.playback.as_ref().and_then(|p| {
                if p.session == 0
                    || p.next_episode_dismissed
                    || token(p.session, &p.next_episode_id) != offer_token
                {
                    return None;
                }
                let modal = state.modal_item.as_ref().filter(|m| m.id == p.series_id)?;
                let next = successor(&modal.id, &modal.videos, &p.episode_id, today_days())?;
                (next.id == p.next_episode_id
                    && modal
                        .seasons
                        .iter()
                        .any(|season| Some(*season) == next.season))
                .then(|| (p.series_id.clone(), next.id.clone()))
            })
        };
        let Some((series, episode)) = selection else {
            return;
        };
        if self.party_active() {
            self.party_next_episode(&series, &episode);
            return;
        }
        super::progress_projection::hold_pages_for_successor();
        // Cache the latest values before close resets the player properties.
        // The normal close callback finalizes history and torrent/brightness state.
        self.note_player_progress_from_ui();
        // Series continuation keeps an armed sleep timer, as automatic next
        // does. The grant only covers this close; the picker is asynchronous.
        self.sleep_timer_note_successor(
            nova_playback_api::MediaIdentity {
                media_type: "series".into(),
                title_id: series.clone(),
                episode_id: episode.clone(),
                ..Default::default()
            },
            0,
        );
        self.player
            .with_preserved_fullscreen_on_close(|| app.invoke_close_player());
        self.sleep_timer_finish_successor_close();
        // Stop returns a party participant to the room. A valid Next action
        // continues directly into its local source picker instead.
        app.set_party_page_open(false);
        self.release_catalog_detail_for_native_successor();
        self.episode_streams_by_id(&series, &episode);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(id: &str, season: u32, number: u32) -> Video {
        Video {
            id: id.into(),
            season: Some(season),
            episode: Some(number),
            ..Default::default()
        }
    }

    #[test]
    fn timing_is_last_two_minutes_capped_at_ten_percent() {
        assert!(!near_end(1319.0, 1440.0));
        assert!(near_end(1320.0, 1440.0));
        assert!(!near_end(539.0, 600.0));
        assert!(near_end(540.0, 600.0));
        assert!(near_end(1440.0, 1440.0));
        for (pos, dur) in [
            (0.0, 0.0),
            (-1.0, 10.0),
            (f64::NAN, 10.0),
            (5.0, f64::INFINITY),
        ] {
            assert!(!near_end(pos, dur));
        }
    }

    #[test]
    fn prefetch_leads_prompt_by_thirty_seconds_bounded_for_short_episodes() {
        assert!(!near_prefetch(1289.0, 1440.0));
        assert!(near_prefetch(1290.0, 1440.0));
        assert!(!near_end(1290.0, 1440.0));
        assert!(!near_prefetch(84.0, 100.0));
        assert!(near_prefetch(85.0, 100.0));
        assert!(!near_end(85.0, 100.0));
        for (pos, dur) in [(0.0, 0.0), (f64::NAN, 100.0), (5.0, f64::INFINITY)] {
            assert!(!near_prefetch(pos, dur));
        }
    }

    #[test]
    fn successor_follows_current_across_seasons_and_ignores_specials() {
        let videos = vec![
            video("s2e1", 2, 1),
            video("s1e2", 1, 2),
            video("special", 0, 1),
            video("s1e1", 1, 1),
        ];
        assert_eq!(successor("test", &videos, "s1e1", 0).unwrap().id, "s1e2");
        assert_eq!(successor("test", &videos, "s1e2", 0).unwrap().id, "s2e1");
        for id in ["s2e1", "special", "missing"] {
            assert!(successor("test", &videos, id, 0).is_none());
        }
    }

    #[test]
    fn absolute_numbered_episodes_without_a_season_have_a_successor() {
        let unseasoned = |id: &str, number| Video {
            id: id.into(),
            episode: Some(number),
            ..Default::default()
        };
        let videos = vec![
            unseasoned("e2", 2),
            unseasoned("e1", 1),
            unseasoned("e3", 3),
        ];
        assert_eq!(successor("test", &videos, "e1", 0).unwrap().id, "e2");
        assert_eq!(successor("test", &videos, "e2", 0).unwrap().id, "e3");
        assert!(successor("test", &videos, "e3", 0).is_none());
    }

    #[test]
    fn unaired_successor_blocks_offer_but_missing_date_is_available() {
        let mut videos = vec![video("one", 1, 1), video("two", 1, 2), video("three", 1, 3)];
        videos[1].released = Some("2099-01-01".into());
        assert!(successor("test", &videos, "one", today_days()).is_none());
        videos[1].released = None;
        assert_eq!(
            successor("test", &videos, "one", today_days()).unwrap().id,
            "two"
        );
        // A postponed or renumbered episode is noticed too.
        videos[1].released = Some("2099-01-01".into());
        assert!(successor("test", &videos, "one", today_days()).is_none());
        videos[1].episode = Some(4);
        assert_eq!(
            successor("test", &videos, "one", today_days()).unwrap().id,
            "three"
        );
    }

    #[test]
    fn sessions_distinguish_reopening_the_same_episode() {
        assert_ne!(token(new_session(), "same"), token(new_session(), "same"));
    }

    #[test]
    #[cfg(feature = "desktop")]
    fn banner_lifecycle_and_navigation_finalize_the_old_episode() {
        // Slint and redb have process-global initialization. Never let this
        // test write real user history or interfere with other app tests.
        const ROOT: &str = "NOVA_NEXT_EPISODE_TEST_ROOT";
        let Some(root) = std::env::var_os(ROOT) else {
            let root = std::env::temp_dir().join(format!(
                "nova-next-{}-{}",
                std::process::id(),
                nova_config::now_ms()
            ));
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .env(ROOT, &root)
                .args(["--exact", "app::next_episode::tests::banner_lifecycle_and_navigation_finalize_the_old_episode", "--nocapture"])
                .output().unwrap();
            let _ = fs::remove_dir_all(&root);
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };
        let root = PathBuf::from(root);
        i_slint_backend_testing::init_integration_test_with_mock_time();
        storage::init_at(&root);
        let app = AppWindow::new().unwrap();
        let player = crate::player::Player::setup(&app);
        let bridge = Bridge::new(
            app.as_weak(),
            Arc::new(AtomicU64::new(0)),
            player,
            DownloadCoordinator::new(root.join("downloads")),
        );
        let videos = (1..=55)
            .map(|n| video(&format!("episode-{n}"), 1, n))
            .collect();
        bridge.shared.lock().unwrap().modal_item = Some(ModalItem {
            details: Default::default(),
            open_token: Arc::new(()),
            pending_watch_now: None,
            episodes_loading: false,
            id: "series".into(),
            type_: "series".into(),
            request_id: "episode-50".into(),
            videos,
            season_backdrops: HashMap::new(),
            seasons: vec![1],
            season_index: 0,
            episode_page: 0,
            name: "Series".into(),
            year: String::new(),
            poster_url: String::new(),
            background_url: String::new(),
            logo_url: String::new(),
            description: String::new(),
            genres: vec![],
        });
        bridge.shared.lock().unwrap().playback = Some(PlaybackTarget {
            session: new_session(),
            series_id: "series".into(),
            episode_id: "episode-50".into(),
            ..Default::default()
        });
        let close_bridge = bridge.clone();
        #[cfg(not(target_os = "android"))]
        let close_app = app.as_weak();
        app.on_close_player(move || {
            close_bridge.player.close();
            #[cfg(not(target_os = "android"))]
            assert!(
                close_app.upgrade().unwrap().window().is_fullscreen(),
                "native close callback must retain next-episode fullscreen"
            );
            close_bridge.clear_next_episode_prompt();
            close_bridge.note_player_progress_from_ui();
        });
        app.set_player_open(true);
        app.set_duration(1440.0);
        app.set_position(1320.0);
        bridge.refresh_next_episode_prompt();
        assert!(!app.get_next_episode_visible(), "loading cannot offer next");
        app.set_playback_started(true);
        app.set_is_paused(false);
        app.set_position(1290.0);
        bridge.refresh_next_episode_prompt();
        assert!(
            !app.get_next_episode_visible(),
            "prefetch precedes the offer"
        );
        // Repeated preprompt polls hide the UI while preserving the worker's
        // eligibility to store its response before the banner appears.
        bridge.refresh_next_episode_prompt();
        {
            let mut state = bridge.shared.lock().unwrap();
            let playing = state.playback.as_ref().unwrap();
            assert_eq!(state.stream_prefetch_live_session, Some(playing.session));
            assert_eq!(playing.episode_id, "episode-50");
            assert_eq!(
                playing.next_episode_prefetched.as_ref().unwrap().episode,
                "episode-51"
            );
            assert_eq!(state.modal_item.as_ref().unwrap().request_id, "episode-50");
            state.cache_settings.prefetch_next_episode_streams = false;
        }
        bridge.refresh_next_episode_prompt();
        {
            let mut state = bridge.shared.lock().unwrap();
            assert!(
                state
                    .playback
                    .as_ref()
                    .unwrap()
                    .next_episode_prefetched
                    .is_none()
            );
            assert!(state.stream_prefetch_live_session.is_none());
            state.cache_settings.prefetch_next_episode_streams = true;
        }
        app.set_position(1320.0);
        bridge.refresh_next_episode_prompt();
        assert!(app.get_next_episode_visible());
        // Receiver inventory alone cannot execute the local source-picker action.
        let modal = bridge.shared.lock().unwrap().modal_item.take().unwrap();
        bridge
            .shared
            .lock()
            .unwrap()
            .remote_playback
            .receiver_videos = modal.videos.clone();
        bridge.refresh_next_episode_prompt();
        assert!(!app.get_next_episode_visible());
        bridge.shared.lock().unwrap().modal_item = Some(modal);
        bridge.refresh_next_episode_prompt();
        assert!(app.get_next_episode_visible());
        let old_token = app.get_next_episode_token();
        bridge.dismiss_next_episode(old_token.as_str());
        app.set_position(200.0);
        bridge.refresh_next_episode_prompt();
        app.set_position(1320.0);
        bridge.refresh_next_episode_prompt();
        assert!(!app.get_next_episode_visible(), "dismiss survives seeking");
        {
            let mut state = bridge.shared.lock().unwrap();
            let p = state.playback.as_mut().unwrap();
            p.session = new_session();
            p.next_episode_dismissed = false;
        }
        bridge.refresh_next_episode_prompt();
        assert!(app.get_next_episode_visible());
        bridge.choose_next_episode_streams(old_token.as_str());
        assert!(
            app.get_player_open(),
            "stale action cannot close a new session"
        );
        app.set_position(200.0);
        bridge.refresh_next_episode_prompt();
        assert!(!app.get_next_episode_visible());
        app.set_position(1321.0);
        bridge.refresh_next_episode_prompt();
        let current_token = app.get_next_episode_token();
        app.set_episode_filter("no matches".into());
        app.window().set_fullscreen(true);
        app.set_is_fullscreen(true);
        // A stale/missing season mapping must keep the current EOF player.
        let seasons = bridge
            .shared
            .lock()
            .unwrap()
            .modal_item
            .as_mut()
            .unwrap()
            .seasons
            .clone();
        bridge
            .shared
            .lock()
            .unwrap()
            .modal_item
            .as_mut()
            .unwrap()
            .seasons
            .clear();
        bridge.choose_next_episode_streams(current_token.as_str());
        assert!(app.get_player_open());
        assert!(app.window().is_fullscreen());
        bridge
            .shared
            .lock()
            .unwrap()
            .modal_item
            .as_mut()
            .unwrap()
            .seasons = seasons;
        bridge.choose_next_episode_streams(current_token.as_str());
        assert!(
            app.window().is_fullscreen(),
            "the next source picker retains fullscreen"
        );
        assert!(!app.get_player_open());
        assert!(!app.get_next_episode_visible());
        assert_eq!(app.get_episode_filter(), "");
        let state = bridge.shared.lock().unwrap();
        let modal = state.modal_item.as_ref().unwrap();
        assert_eq!(modal.request_id, "episode-51");
        assert_eq!(modal.episode_page, 1, "ID routing selects the correct page");
        assert_eq!(state.playback.as_ref().unwrap().episode_id, "episode-51");
        assert_eq!(
            state.progress[&progress_map_key("series", "episode-50")].position_secs,
            1321.0
        );
        drop(state);
        let saved = read_progress_map();
        assert_eq!(
            saved[&progress_map_key("series", "episode-50")].position_secs,
            1321.0
        );
        bridge.choose_next_episode_streams(current_token.as_str());
        assert!(
            !app.get_player_open(),
            "duplicate actions never start playback"
        );
    }
}

#[cfg(all(test, feature = "desktop"))]
mod footer_tests {
    use super::*;

    fn isolated(name: &str, body: impl FnOnce(AppWindow, Bridge)) {
        const ROOT: &str = "NOVA_NEXT_FOOTER_TEST_ROOT";
        let Some(root) = std::env::var_os(ROOT) else {
            let root = std::env::temp_dir().join(format!(
                "nova-next-footer-{}-{}-{}",
                std::process::id(),
                nova_config::now_ms(),
                name.rsplit("::").next().unwrap()
            ));
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .env(ROOT, &root)
                .args([
                    "--exact",
                    name.strip_prefix("nova::").unwrap_or(name),
                    "--nocapture",
                ])
                .output()
                .unwrap();
            let _ = fs::remove_dir_all(root);
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };
        let root = PathBuf::from(root);
        i_slint_backend_testing::init_integration_test_with_mock_time();
        storage::init_at(&root);
        let app = AppWindow::new().unwrap();
        let player = crate::player::Player::setup(&app);
        let bridge = Bridge::new(
            app.as_weak(),
            Arc::new(AtomicU64::new(0)),
            player,
            DownloadCoordinator::new(root.join("downloads")),
        );
        body(app, bridge);
    }

    fn prepare(bridge: &Bridge, app: &AppWindow) -> String {
        {
            let mut state = bridge.shared.lock().unwrap();
            state.cache_settings.prefetch_next_episode_streams = false;
            state.cache_settings.auto_next_episode = true;
            state.modal_item = Some(ModalItem {
                details: Default::default(),
                open_token: Arc::new(()),
                pending_watch_now: None,
                episodes_loading: false,
                id: "series".into(),
                type_: "series".into(),
                request_id: "s1e1".into(),
                videos: vec![
                    Video {
                        id: "s1e1".into(),
                        season: Some(1),
                        episode: Some(1),
                        ..Default::default()
                    },
                    Video {
                        id: "s1e2".into(),
                        season: Some(1),
                        episode: Some(2),
                        ..Default::default()
                    },
                    Video {
                        id: "s2e1".into(),
                        season: Some(2),
                        episode: Some(1),
                        ..Default::default()
                    },
                ],
                season_backdrops: HashMap::new(),
                seasons: vec![1, 2],
                season_index: 0,
                episode_page: 0,
                name: "Series".into(),
                year: String::new(),
                poster_url: String::new(),
                background_url: String::new(),
                logo_url: String::new(),
                description: String::new(),
                genres: Vec::new(),
            });
            state.playback = Some(PlaybackTarget {
                series_id: "series".into(),
                episode_id: "s1e1".into(),
                session: new_session(),
                ..Default::default()
            });
        }
        assert!(bridge.begin_playback_request().is_current());
        bridge.mark_playback_opened(true);
        app.set_player_open(true);
        app.set_playback_started(true);
        app.set_duration(1440.0);
        app.set_position(10.0);
        bridge.refresh_next_episode_prompt();
        assert!(app.get_next_episode_button_available());
        assert!(!app.get_next_episode_visible());
        app.get_next_episode_button_token().to_string()
    }

    #[test]
    fn early_footer_survives_banner_dismissal_and_opens_picker_without_autoplay() {
        isolated(
            concat!(
                module_path!(),
                "::early_footer_survives_banner_dismissal_and_opens_picker_without_autoplay"
            ),
            |app, bridge| {
                let footer = prepare(&bridge, &app);
                assert!(footer.starts_with("footer:"));
                app.set_position(1321.0);
                bridge.refresh_next_episode_prompt();
                let banner = app.get_next_episode_token();
                assert!(app.get_next_episode_visible());
                bridge.dismiss_next_episode(banner.as_str());
                assert!(!app.get_next_episode_visible());
                assert!(app.get_next_episode_button_available());
                assert_eq!(
                    app.get_next_episode_button_token().as_str(),
                    footer.as_str()
                );
                app.set_position(120.0);
                bridge.refresh_next_episode_prompt();
                bridge.choose_next_episode_streams(banner.as_str());
                assert!(
                    app.get_player_open(),
                    "Dismissed/early banner tokens retain their original restrictions"
                );
                let closes = Arc::new(AtomicUsize::new(0));
                let count = closes.clone();
                let close_bridge = bridge.clone();
                app.on_close_player(move || {
                    count.fetch_add(1, Ordering::Relaxed);
                    close_bridge
                        .dispatch_playback_action(nova_playback_api::PlaybackAction::Stop)
                        .unwrap();
                });
                app.window().set_fullscreen(true);
                app.set_is_fullscreen(true);
                bridge
                    .dispatch_playback_action(nova_playback_api::PlaybackAction::NextEpisode {
                        token: footer.clone(),
                    })
                    .unwrap();
                assert_eq!(closes.load(Ordering::Relaxed), 1);
                assert!(!app.get_player_open());
                assert!(app.get_stream_selector_open());
                assert!(app.window().is_fullscreen());
                assert!(
                    !app.get_auto_next_preview(),
                    "Explicit Next never starts the automatic countdown"
                );
                assert!(!app.get_next_episode_button_available());
                {
                    let state = bridge.shared.lock().unwrap();
                    assert_eq!(state.modal_item.as_ref().unwrap().request_id, "s1e2");
                    let progress = &state.progress[&progress_map_key("series", "s1e1")];
                    assert_eq!(progress.position_secs, 120.0);
                    assert!(
                        !progress.watched,
                        "Leaving early cannot force the episode watched"
                    );
                    assert!(
                        state
                            .playback_intent
                            .as_ref()
                            .is_none_or(|intent| !intent.in_app)
                    );
                }
                bridge
                    .dispatch_playback_action(nova_playback_api::PlaybackAction::NextEpisode {
                        token: footer,
                    })
                    .ok();
                assert_eq!(
                    closes.load(Ordering::Relaxed),
                    1,
                    "Queued duplicate cannot close a newer selection"
                );
            },
        );
    }

    #[test]
    fn footer_revalidates_source_profile_inventory_release_and_season_before_closing() {
        isolated(
            concat!(
                module_path!(),
                "::footer_revalidates_source_profile_inventory_release_and_season_before_closing"
            ),
            |app, bridge| {
                let closes = Arc::new(AtomicUsize::new(0));
                let count = closes.clone();
                app.on_close_player(move || {
                    count.fetch_add(1, Ordering::Relaxed);
                });
                for change in [
                    "session",
                    "source",
                    "pending-source",
                    "profile",
                    "entry-lock",
                    "profile-picker",
                    "cast",
                    "series",
                    "movie",
                    "inventory",
                    "season",
                    "future",
                    "finale",
                ] {
                    let footer = prepare(&bridge, &app);
                    match change {
                        "session" => {
                            bridge
                                .shared
                                .lock()
                                .unwrap()
                                .playback
                                .as_mut()
                                .unwrap()
                                .session = new_session()
                        }
                        "source" => {
                            bridge.player.close();
                            app.set_player_open(true);
                            app.set_playback_started(true);
                        }
                        "pending-source" => {
                            assert!(bridge.begin_playback_request().is_current());
                        }
                        "profile" => {}
                        "entry-lock" => profile_policy::set_entry_blocked(true),
                        "profile-picker" => app.set_profiles_require_selection(true),
                        "cast" => bridge.shared.lock().unwrap().casting.active = true,
                        "series" => {
                            bridge
                                .shared
                                .lock()
                                .unwrap()
                                .modal_item
                                .as_mut()
                                .unwrap()
                                .id = "another-series".into()
                        }
                        "movie" => {
                            bridge
                                .shared
                                .lock()
                                .unwrap()
                                .modal_item
                                .as_mut()
                                .unwrap()
                                .type_ = "movie".into()
                        }
                        "inventory" => bridge
                            .shared
                            .lock()
                            .unwrap()
                            .modal_item
                            .as_mut()
                            .unwrap()
                            .videos
                            .clear(),
                        "season" => bridge
                            .shared
                            .lock()
                            .unwrap()
                            .modal_item
                            .as_mut()
                            .unwrap()
                            .seasons
                            .clear(),
                        "future" => {
                            bridge
                                .shared
                                .lock()
                                .unwrap()
                                .modal_item
                                .as_mut()
                                .unwrap()
                                .videos[1]
                                .released = Some("2099-01-01".into())
                        }
                        "finale" => {
                            bridge
                                .shared
                                .lock()
                                .unwrap()
                                .modal_item
                                .as_mut()
                                .unwrap()
                                .videos
                                .truncate(1);
                        }
                        _ => unreachable!(),
                    }
                    if change == "profile" {
                        let mut context = profiles::capture();
                        context.epoch += 1;
                        profiles::with_context(context, || {
                            bridge.choose_next_episode_streams(&footer)
                        });
                    } else {
                        bridge.choose_next_episode_streams(&footer);
                    }
                    assert_eq!(
                        closes.load(Ordering::Relaxed),
                        0,
                        "{change}: stale or unavailable footer cannot close playback"
                    );
                    assert!(app.get_player_open(), "{change}");
                    profile_policy::set_entry_blocked(false);
                    app.set_profiles_require_selection(false);
                    bridge.shared.lock().unwrap().casting.active = false;
                }
            },
        );
    }
}
