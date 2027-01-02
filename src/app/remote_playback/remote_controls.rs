//! The remote control page and its stream selector.
use super::*;

impl Bridge {
    pub(in crate::app) fn remote_disconnect(&self) {
        self.detach_remote_playback(false);
    }

    pub(super) fn detach_remote_playback(&self, keep_selector_lookups: bool) {
        let target = {
            let mut state = self.shared.lock().unwrap();
            let r = &mut state.remote_playback;
            if !keep_selector_lookups {
                r.selector_lookups.clear();
                r.selector_engine = None;
            }
            r.generation = r.generation.wrapping_add(1);
            r.role = if r.session.is_some() {
                Role::Local
            } else {
                Role::Idle
            };
            r.snapshot = None;
            r.queued.clear();
            r.in_flight = false;
            r.lookup_in_flight = false;
            r.control_poll = PeerPoll::default();
            r.interacting_until = None;
            r.remote_offers.clear();
            r.current_offers_session = None;
            r.visible_offers.clear();
            r.visible_media = None;
            r.scene_resume = None;
            r.replacement = None;
            std::mem::take(&mut r.target)
        };
        if let Some(app) = self.app() {
            app.set_remote_controls_open(false);
            app.set_remote_connected(false);
            app.set_remote_loading(false);
            app.set_remote_reconnecting(false);
            app.set_remote_target_id(SharedString::default());
            app.set_remote_replacement_token(SharedString::default());
            if !app.get_remote_controls_visual_retained() {
                self.clear_remote_controls_visual();
            }
        }
        if !target.is_empty()
            && let Some(app) = self.app()
        {
            app.set_streams(Rc::new(VecModel::from(Vec::<StreamRow>::new())).into());
            if !app.get_remote_controls_visual_retained() {
                app.set_remote_offers(
                    Rc::new(VecModel::from(Vec::<crate::RemoteOfferRow>::new())).into(),
                );
            }
            app.set_stream_total(0);
            if app.get_stream_selector_open() {
                let request = self
                    .shared
                    .lock()
                    .unwrap()
                    .modal_item
                    .as_ref()
                    .map(|m| m.request_id.clone());
                if let Some(request) = request {
                    self.start_stream_search(request);
                }
            }
        }
        if !target.is_empty()
            && let Some(engine) = nova_sync::engine()
        {
            engine.disconnect_playback(&target);
        }
    }

    pub(super) fn remote_controls_visual_closed(&self) {
        let Some(app) = self.app() else { return };
        let detached = self
            .shared
            .lock()
            .unwrap()
            .remote_playback
            .target
            .is_empty();
        if !app.get_remote_controls_open() && detached {
            self.clear_remote_controls_visual();
        }
    }

    fn clear_remote_controls_visual(&self) {
        let Some(app) = self.app() else { return };
        app.set_remote_session(SharedString::default());
        app.set_remote_title(SharedString::default());
        app.set_remote_episode(SharedString::default());
        app.set_remote_prompt(SharedString::default());
        app.set_remote_skip_token(SharedString::default());
        app.set_remote_audio_tracks(Rc::new(VecModel::from(Vec::<crate::TrackRow>::new())).into());
        app.set_remote_sub_tracks(Rc::new(VecModel::from(Vec::<crate::TrackRow>::new())).into());
        app.set_remote_secondary_sub_tracks(
            Rc::new(VecModel::from(Vec::<crate::TrackRow>::new())).into(),
        );
        app.set_remote_chapters(
            Rc::new(VecModel::from(Vec::<crate::RemoteChapterRow>::new())).into(),
        );
        app.set_remote_bookmarks(
            Rc::new(VecModel::from(Vec::<crate::RemoteBookmarkRow>::new())).into(),
        );
        app.set_remote_offers(Rc::new(VecModel::from(Vec::<crate::RemoteOfferRow>::new())).into());
    }

    pub(super) fn open_remote_controls(&self, target: &str) {
        if self.shared.lock().unwrap().casting.reserved() {
            if let Some(app) = self.app() {
                app.set_remote_error(
                    text::tr("Stop casting before joining a watch party or paired Nova session.")
                        .into(),
                );
            }
            return;
        }
        if self.party_active() {
            return;
        }
        let Some(engine) = nova_sync::engine() else {
            return;
        };
        if !engine.peers().iter().any(|id| id == target) {
            return;
        }
        let already_connected = {
            let state = self.shared.lock().unwrap();
            if state.remote_playback.role == Role::Local
                || state
                    .playback_intent
                    .as_ref()
                    .is_some_and(|intent| intent.pending || intent.in_app)
                || self.app().is_some_and(|a| a.get_player_open())
            {
                return;
            }
            state.remote_playback.role == Role::Remote && state.remote_playback.target == target
        };
        // Starting a stream on the selected device opens its controls: tearing
        // that session down first would drop the connection about to be used
        // and, with the stream selector open and no target, start a local
        // stream search across this device's addons.
        if !already_connected {
            self.remote_disconnect();
            self.reconcile_remote_polling_engine(&engine);
        }
        {
            let mut state = self.shared.lock().unwrap();
            state.remote_playback.role = Role::Remote;
            state.remote_playback.target = target.into();
        }
        if let Some(app) = self.app() {
            let name = engine
                .peer_names()
                .get(target)
                .cloned()
                .unwrap_or_else(|| target.to_string());
            app.set_remote_target_id(target.into());
            app.set_remote_target_name(name.into());
            app.set_remote_devices_open(false);
            app.set_remote_error(SharedString::default());
            app.set_remote_loading(true);
            app.set_remote_reconnecting(false);
            app.set_remote_controls_open(true);
            app.set_remote_offers(
                Rc::new(VecModel::from(Vec::<crate::RemoteOfferRow>::new())).into(),
            );
        }
        self.remote_tick();
    }

    pub(in crate::app) fn remote_output_selected(&self) -> bool {
        !self
            .shared
            .lock()
            .unwrap()
            .remote_playback
            .target
            .is_empty()
    }
    pub(in crate::app) fn remote_reload_streams(&self) -> bool {
        let target = self.shared.lock().unwrap().remote_playback.target.clone();
        if target.is_empty() {
            return false;
        }
        self.shared
            .lock()
            .unwrap()
            .remote_playback
            .selector_lookups
            .remove(&target);
        self.select_playback_output(&target);
        true
    }

    pub(super) fn select_playback_output(&self, target: &str) {
        if !target.is_empty() && self.party_active() {
            return;
        }
        if target.is_empty() {
            self.detach_remote_playback(true);
            let id = self
                .shared
                .lock()
                .unwrap()
                .modal_item
                .as_ref()
                .map(|m| m.request_id.clone());
            if let Some(id) = id {
                self.start_stream_search(id);
            }
            return;
        }
        let Some(engine) = nova_sync::engine() else {
            return;
        };
        if !engine.peers().iter().any(|id| id == target) {
            return;
        }
        if self.shared.lock().unwrap().remote_playback.role == Role::Local {
            return;
        }
        self.detach_remote_playback(true);
        self.reconcile_remote_polling_engine(&engine);
        self.shared
            .lock()
            .unwrap()
            .remote_playback
            .reconcile_selector_cache(&engine);
        let (media, generation) = {
            let mut state = self.shared.lock().unwrap();
            let Some(m) = state.modal_item.as_ref() else {
                return;
            };
            let media = MediaIdentity {
                media_type: m.type_.clone(),
                title_id: m.id.clone(),
                episode_id: m.request_id.clone(),
                title: m.name.clone(),
                episode: self
                    .app()
                    .map(|a| a.get_episode_context().to_string())
                    .unwrap_or_default(),
            };
            state.remote_playback.target = target.into();
            state.remote_playback.role = Role::Remote;
            (media, state.remote_playback.generation)
        };
        if let Some(app) = self.app() {
            let name = engine
                .peer_names()
                .get(target)
                .cloned()
                .unwrap_or_else(|| target.to_string());
            app.set_remote_target_id(target.into());
            app.set_remote_target_name(name.into());
            app.set_stream_action_open(false);
            app.set_streams_searching(true);
            app.set_streams(Rc::new(VecModel::from(Vec::<StreamRow>::new())).into());
            app.set_stream_addons(Rc::new(VecModel::from(Vec::<SharedString>::new())).into());
            app.set_streams_hint(text::tr("Loading streams from the playing device…").into());
        }
        if self.restore_selector_lookup(target, &media) {
            return;
        }
        let b = self.clone();
        let target = target.to_string();
        let started = Instant::now();
        let request = match engine.prepare_playback_request(&target, Request::Lookup(media.clone()))
        {
            Ok(request) => request,
            Err(_) => {
                if let Some(app) = self.app() {
                    app.set_streams_searching(false);
                    app.set_streams_hint(error_text(&PlaybackError::Unavailable).into());
                }
                return;
            }
        };
        thread::spawn(move || {
            let response = engine.request_prepared_playback(request);
            let _ = crate::app::profiles::invoke_from_event_loop(move || {
                if b.shared.lock().unwrap().remote_playback.generation != generation {
                    return;
                }
                if !nova_sync::engine().is_some_and(|current| Arc::ptr_eq(&current, &engine)) {
                    if let Some(current) = nova_sync::engine() {
                        b.reconcile_remote_polling_engine(&current);
                    } else if let Some(app) = b.app() {
                        app.set_streams_searching(false);
                        app.set_streams_hint(error_text(&PlaybackError::Unavailable).into());
                    }
                    return;
                }
                let Some(app) = b.app() else { return };
                app.set_streams_searching(false);
                match response {
                    Ok(Response::Offers(offers)) => {
                        {
                            let mut state = b.shared.lock().unwrap();
                            // Generation checks above exclude replies from a target
                            // abandoned while its lookup was still running.
                            if state.remote_playback.selector_lookups.len() < 32
                                || state.remote_playback.selector_lookups.contains_key(&target)
                            {
                                state.remote_playback.selector_lookups.insert(
                                    target.clone(),
                                    CachedRemoteLookup {
                                        media: media.clone(),
                                        offers: offers.clone(),
                                        started,
                                    },
                                );
                            }
                            state.remote_playback.visible_media = Some(media);
                            state.remote_playback.remote_offers = offers;
                            state.remote_playback.remote_filter = 0;
                            state.remote_playback.remote_page = 0;
                        }
                        b.render_remote_streams();
                    }
                    Ok(Response::Error(error)) => app.set_streams_hint(error_text(&error).into()),
                    _ => app.set_streams_hint(error_text(&PlaybackError::Unavailable).into()),
                }
            });
        });
    }

    pub(super) fn restore_selector_lookup(&self, target: &str, media: &MediaIdentity) -> bool {
        let Some(app) = self.app().filter(|app| app.get_stream_selector_open()) else {
            return false;
        };
        let mut state = self.shared.lock().unwrap();
        let Some(offers) = state.remote_playback.cached_selector_offers(target, media) else {
            return false;
        };
        state.remote_playback.visible_media = Some(media.clone());
        state.remote_playback.remote_offers = offers;
        state.remote_playback.remote_filter = 0;
        state.remote_playback.remote_page = 0;
        drop(state);
        app.set_streams_searching(false);
        self.render_remote_streams();
        true
    }

    pub(super) fn render_remote_streams(&self) {
        let Some(app) = self.app() else { return };
        let (rows, names, total, filter, page) = {
            let mut state = self.shared.lock().unwrap();
            let r = &mut state.remote_playback;
            let mut names = Vec::<String>::new();
            for offer in &r.remote_offers {
                if !names.contains(&offer.name) {
                    names.push(offer.name.clone());
                }
            }
            if r.remote_filter > names.len() {
                r.remote_filter = 0;
            }
            let filtered = r
                .remote_offers
                .iter()
                .filter(|o| r.remote_filter == 0 || names.get(r.remote_filter - 1) == Some(&o.name))
                .cloned()
                .collect::<Vec<_>>();
            let total = filtered.len();
            let pages = total.div_ceil(25).max(1);
            r.remote_page = r.remote_page.min(pages - 1);
            r.visible_offers = filtered
                .into_iter()
                .skip(r.remote_page * 25)
                .take(25)
                .collect();
            let rows = r
                .visible_offers
                .iter()
                .map(|o| {
                    // Same Cinema row facts as local streams: release title,
                    // meta line, the addon's remaining text and its name.
                    let card =
                        super::streams::stream_card_from_parts(&o.name, &o.description, &o.size);
                    let facts = super::streams::stream_row_facts(&card);
                    StreamRow {
                        id: o.id.clone().into(),
                        last_used: offer_hint(&o.id) == OfferHint::LastUsed,
                        recommended: offer_hint(&o.id) == OfferHint::Recommended,
                        metadata: o.name.clone().into(),
                        text: o.description.clone().into(),
                        title: super::streams::breakable_release_title(&card.title).into(),
                        description: card.description.clone().into(),
                        size: o.size.clone().into(),
                        lines: Bridge::estimate_stream_lines(&o.description),
                        quality: facts.quality.into(),
                        addon: facts.addon.into(),
                        meta: facts.meta.into(),
                        extra: facts.extra.into(),
                        ..Default::default()
                    }
                })
                .collect::<Vec<_>>();
            (rows, names, total, r.remote_filter, r.remote_page)
        };
        app.set_streams(Rc::new(VecModel::from(rows)).into());
        app.set_stream_addons(
            Rc::new(VecModel::from(
                names
                    .into_iter()
                    .map(SharedString::from)
                    .collect::<Vec<_>>(),
            ))
            .into(),
        );
        app.set_stream_loading(Rc::new(VecModel::from(Vec::<bool>::new())).into());
        app.set_stream_filter(filter as i32);
        app.set_stream_page(page as i32);
        app.set_stream_page_start((page * 25) as i32);
        app.set_stream_page_count(total.div_ceil(25).max(1) as i32);
        app.set_stream_total(total as i32);
        app.set_detail_kb_s((page * 25) as i32);
        app.set_streams_hint(SharedString::default());
    }

    pub(in crate::app) fn remote_pick_filter(&self, index: usize) -> bool {
        if !self.remote_output_selected() {
            return false;
        }
        {
            let mut state = self.shared.lock().unwrap();
            state.remote_playback.remote_filter = index;
            state.remote_playback.remote_page = 0;
        }
        self.render_remote_streams();
        true
    }

    pub(in crate::app) fn remote_pick_page(&self, page: usize) -> bool {
        if !self.remote_output_selected() {
            return false;
        }
        self.shared.lock().unwrap().remote_playback.remote_page = page;
        self.render_remote_streams();
        true
    }

    pub(in crate::app) fn remote_stream_selected(&self, index: usize) -> bool {
        let (target, offer, generation, media, retry_session) = {
            let state = self.shared.lock().unwrap();
            let r = &state.remote_playback;
            if r.target.is_empty() {
                return false;
            }
            let offers = if self.app().is_some_and(|a| a.get_remote_controls_open()) {
                &r.remote_offers
            } else {
                &r.visible_offers
            };
            let row = if self.app().is_some_and(|a| a.get_remote_controls_open()) {
                Some(index)
            } else {
                index.checked_sub(r.remote_page * 25)
            };
            let Some(offer) = row.and_then(|i| offers.get(i)) else {
                return true;
            };
            (
                r.target.clone(),
                offer.id.clone(),
                r.generation,
                (!self.app().is_some_and(|a| a.get_remote_controls_open()))
                    .then(|| r.visible_media.clone())
                    .flatten(),
                r.current_offers_session
                    .filter(|_| self.app().is_some_and(|a| a.get_remote_controls_open())),
            )
        };
        let scene = media.and_then(|media| {
            let position = self.take_remote_bookmark_resume(&media)?;
            Some(SceneStart {
                media,
                position,
                offer: offer.clone(),
                profile: profiles::capture(),
            })
        });
        let Some(engine) = nova_sync::engine() else {
            return true;
        };
        let b = self.clone();
        let request = match engine.prepare_playback_request(&target, Request::Snapshot) {
            Ok(request) => request,
            Err(_) => return true,
        };
        thread::spawn(move || {
            let response = engine.request_prepared_playback(request);
            let _ = crate::app::profiles::invoke_from_event_loop(move || {
                if b.shared.lock().unwrap().remote_playback.generation != generation
                    || !nova_sync::engine().is_some_and(|current| Arc::ptr_eq(&current, &engine))
                {
                    return;
                }
                match response {
                    Ok(Response::Snapshot(snapshot))
                        if snapshot.ready && snapshot.valid_payload() =>
                    {
                        if let Some(session) = retry_session {
                            if snapshot.session == Some(session) {
                                b.send_remote_start(offer, Some(session), None);
                            } else if let Some(app) = b.app() {
                                app.set_remote_error(
                                    error_text(&PlaybackError::StaleSession).into(),
                                );
                            }
                            return;
                        }
                        if snapshot.session.is_some() {
                            let token = format!("{}:{generation}:{offer}", *BOOT);
                            b.shared.lock().unwrap().remote_playback.replacement =
                                Some(PendingReplacement {
                                    token: token.clone(),
                                    offer,
                                    session: snapshot.session,
                                    scene,
                                });
                            if let Some(app) = b.app() {
                                app.set_remote_replacement_title(snapshot.title.into());
                                app.set_remote_replacement_token(token.into());
                            }
                        } else {
                            b.send_remote_start(offer, None, scene);
                        }
                    }
                    _ => {
                        if let Some(app) = b.app() {
                            app.set_streams_hint(error_text(&PlaybackError::Unavailable).into());
                        }
                    }
                }
            });
        });
        true
    }

    pub(super) fn confirm_remote_replacement(&self, token: &str, accept: bool) {
        let pending = {
            let mut state = self.shared.lock().unwrap();
            if !state
                .remote_playback
                .replacement
                .as_ref()
                .is_some_and(|p| p.token == token)
            {
                return;
            }
            state.remote_playback.replacement.take().unwrap()
        };
        if let Some(app) = self.app() {
            app.set_remote_replacement_token(SharedString::default());
        }
        if accept {
            self.send_remote_start(pending.offer, pending.session, pending.scene);
        }
    }

    fn send_remote_start(
        &self,
        offer: String,
        expected: Option<SessionId>,
        scene: Option<SceneStart>,
    ) {
        if scene.as_ref().is_some_and(|scene| {
            scene.profile != profiles::active_context() || !profiles::is_current(&scene.profile)
        }) {
            return;
        }
        let target = self.shared.lock().unwrap().remote_playback.target.clone();
        // Reserve the controller role before network I/O, including start prompts.
        if self.shared.lock().unwrap().remote_playback.role == Role::Local {
            return;
        }
        // Retain selection offers across opening the controller.
        self.open_remote_controls(&target);
        {
            let mut state = self.shared.lock().unwrap();
            if state.remote_playback.target != target || state.remote_playback.role != Role::Remote
            {
                return;
            }
            state.remote_playback.scene_resume = scene
                .filter(|scene| {
                    scene.offer == offer
                        && scene.profile == profiles::active_context()
                        && profiles::is_current(&scene.profile)
                        && !scene.media.media_type.is_empty()
                        && !scene.media.title_id.is_empty()
                        && !scene.media.episode_id.is_empty()
                })
                .map(RemoteSceneResume::new);
        }
        self.shared
            .lock()
            .unwrap()
            .remote_playback
            .queued
            .push_back(Request::Start {
                offer_id: offer,
                expected_session: expected,
            });
        self.remote_tick();
    }

    pub(super) fn remote_ui_action(&self, name: &str, value: f32, token: &str) {
        if name == "queue_continue" {
            self.remote_start_queue(None);
            return;
        }
        if name == "queue_stop" {
            self.remote_stop_queue();
            return;
        }
        if !FOREGROUND.load(Ordering::Acquire) {
            return;
        }
        let snapshot = self.shared.lock().unwrap().remote_playback.snapshot.clone();
        let Some(snapshot) = snapshot else { return };
        let Some(session) = snapshot.session else {
            return;
        };
        let expected = session_text(Some(session));
        let prompt_token = if snapshot.resume_prompt {
            expected.clone()
        } else {
            snapshot.next_episode_token.clone()
        };
        if !value.is_finite()
            || (token != expected && (!name.starts_with("prompt_") || token != prompt_token))
        {
            return;
        }
        let action = match name {
            "queue_skip" => PlaybackAction::QueueSkip,
            "queue_stop" => PlaybackAction::QueueStop,
            "queue_now" => PlaybackAction::QueuePlayNow,
            "pause" => PlaybackAction::TogglePause,
            "seek" => PlaybackAction::SeekAbsolute(value as f64),
            "seek_relative" => PlaybackAction::SeekRelative(value as f64),
            "volume" => PlaybackAction::SetVolume(value as f64),
            "volume_relative" => PlaybackAction::VolumeStep(value as f64),
            "speed_preview" => PlaybackAction::BeginSpeedPreview,
            "speed_preview_end" => PlaybackAction::EndSpeedPreview,
            "mute" => PlaybackAction::ToggleMute,
            "speed" => PlaybackAction::SetSpeed(value as f64),
            "reset_audio" => PlaybackAction::ResetAudioTrack,
            "reset_subtitle" => PlaybackAction::ResetSubtitleTrack,
            "reset_speed" => PlaybackAction::ResetSpeed,
            "audio" => {
                let Some(row) = snapshot
                    .audio_tracks
                    .iter()
                    .find(|row| row.id == value as i32)
                else {
                    return;
                };
                PlaybackAction::SelectAudioTrackToken(row.token.clone())
            }
            "subtitle" if value == -1.0 => PlaybackAction::SelectSubtitleTrackToken("off".into()),
            "subtitle" => {
                let Some(row) = snapshot
                    .subtitle_tracks
                    .iter()
                    .find(|row| row.id == value as i32)
                else {
                    return;
                };
                PlaybackAction::SelectSubtitleTrackToken(row.token.clone())
            }
            "fullscreen" => PlaybackAction::ToggleFullscreen,
            "screenshot" => PlaybackAction::Screenshot,
            "stop" => PlaybackAction::Stop,
            "prompt_cancel" if snapshot.resume_prompt => PlaybackAction::CancelResume,
            "prompt_accept" if snapshot.resume_prompt => PlaybackAction::Resume(true),
            "prompt_reject" if snapshot.resume_prompt => PlaybackAction::Resume(false),
            "prompt_accept" if snapshot.next_episode_prompt => {
                if let Some(app) = self.app() {
                    app.set_remote_offers(
                        Rc::new(VecModel::from(Vec::<crate::RemoteOfferRow>::new())).into(),
                    );
                }
                self.shared
                    .lock()
                    .unwrap()
                    .remote_playback
                    .remote_offers
                    .clear();
                let lookup_pending = {
                    let state = self.shared.lock().unwrap();
                    state.remote_playback.lookup_in_flight
                        || state.remote_playback.queued.iter().any(is_lookup_request)
                };
                if lookup_pending {
                    return;
                }
                if let Some(media) = snapshot.next_episode_media {
                    self.shared
                        .lock()
                        .unwrap()
                        .remote_playback
                        .queued
                        .push_back(Request::Lookup(media));
                }
                self.remote_tick();
                return;
            }
            "prompt_reject" if snapshot.next_episode_prompt => PlaybackAction::DismissNextEpisode {
                token: token.into(),
            },
            _ => return,
        };
        self.queue_remote_action(session, action);
    }

    pub(super) fn remote_semantic_action(
        &self,
        name: &str,
        value: f32,
        id: &str,
        note: &str,
        token: &str,
    ) {
        if !FOREGROUND.load(Ordering::Acquire) || !value.is_finite() {
            return;
        }
        let Some(snapshot) = self.shared.lock().unwrap().remote_playback.snapshot.clone() else {
            return;
        };
        let Some(session) = snapshot.session else {
            return;
        };
        if token != session_text(Some(session)) {
            return;
        }
        let integer = value.fract() == 0.0;
        let action = match name {
            "sleep_minutes" if integer && (1.0..=240.0).contains(&value) => {
                PlaybackAction::SetSleepTimer(nova_playback_api::SleepTimerMode::Minutes(
                    value as u16,
                ))
            }
            "sleep_episodes" if integer && (1.0..=10.0).contains(&value) => {
                PlaybackAction::SetSleepTimer(nova_playback_api::SleepTimerMode::Episodes(
                    value as u8,
                ))
            }
            "sleep_end" => {
                PlaybackAction::SetSleepTimer(nova_playback_api::SleepTimerMode::EndOfItem)
            }
            "sleep_cancel" => PlaybackAction::CancelSleepTimer,
            "sleep_extend" => PlaybackAction::ExtendSleepTimer,
            "chapter" => PlaybackAction::SeekChapter { id: id.into() },
            "subtitle_style" => {
                let Ok(control) = id.parse::<i32>() else {
                    return;
                };
                PlaybackAction::SetSubtitleStyle {
                    control,
                    value: value as f64,
                }
            }
            "subtitle_style_reset" => PlaybackAction::ResetSubtitleStyle,
            "secondary_subtitle" if value == -1.0 => {
                PlaybackAction::SelectSecondarySubtitleTrackToken("off".into())
            }
            "secondary_subtitle" if integer => {
                let Some(row) = snapshot
                    .secondary_subtitle_tracks
                    .iter()
                    .find(|row| row.id == value as i32)
                else {
                    return;
                };
                PlaybackAction::SelectSecondarySubtitleTrackToken(row.token.clone())
            }
            "secondary_position" if integer => {
                PlaybackAction::SetSecondarySubtitlePosition(value as i32)
            }
            "intro_mode" if integer => PlaybackAction::SetIntroSkipMode(value as i32),
            "skip" => PlaybackAction::SkipSegment { token: id.into() },
            "skip_dismiss" => PlaybackAction::DismissSkipSegment { token: id.into() },
            "bookmark_add" => PlaybackAction::AddBookmark { note: note.into() },
            "bookmark_edit" => PlaybackAction::EditBookmark {
                id: id.into(),
                note: note.into(),
            },
            "bookmark_delete" => PlaybackAction::DeleteBookmark { id: id.into() },
            "bookmark_seek" => PlaybackAction::SeekBookmark { id: id.into() },
            "try_another" => PlaybackAction::TryAnotherStream,
            "subtitle_retry" => PlaybackAction::RetrySubtitleDiscovery,
            "subtitle_refresh" => PlaybackAction::RefreshSubtitleTracks,
            "subtitle_cancel" if integer && (0.0..=1.0).contains(&value) => {
                PlaybackAction::CancelSubtitleDownload {
                    secondary: value == 1.0,
                }
            }
            "decoder" if integer => PlaybackAction::SetDecoder(value as i32),
            "brightness" => PlaybackAction::SetBrightness(value as f64),
            "source_offers" if snapshot.capabilities.source_offers => {
                let mut state = self.shared.lock().unwrap();
                let r = &mut state.remote_playback;
                if r.lookup_in_flight
                    || r.queued.len() >= 32
                    || r.queued.iter().any(is_lookup_request)
                {
                    return;
                }
                r.remote_offers.clear();
                r.current_offers_session = None;
                r.queued.push_back(Request::CurrentOffers { session });
                drop(state);
                if let Some(app) = self.app() {
                    app.set_remote_offers(
                        Rc::new(VecModel::from(Vec::<crate::RemoteOfferRow>::new())).into(),
                    );
                }
                self.remote_tick();
                return;
            }
            _ => return,
        };
        if validate_remote_action(&snapshot, action.clone()).is_err() {
            self.publish_remote_semantic_ack(name, id, session, false);
            return;
        }
        self.queue_remote_action(session, action);
    }

    pub(super) fn publish_remote_semantic_ack(
        &self,
        name: &str,
        id: &str,
        session: SessionId,
        success: bool,
    ) {
        let Some(app) = self.app() else { return };
        app.set_remote_semantic_name(name.into());
        app.set_remote_semantic_id(id.into());
        app.set_remote_semantic_session(session_text(Some(session)).into());
        app.set_remote_semantic_success(success);
        app.set_remote_semantic_notice(if success {
            SharedString::default()
        } else {
            error_text(&PlaybackError::Failed(String::new())).into()
        });
        app.set_remote_semantic_revision(app.get_remote_semantic_revision().wrapping_add(1));
    }
}
