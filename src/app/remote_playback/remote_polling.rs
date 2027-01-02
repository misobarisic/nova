//! Following the other device: snapshots, ticks and discovery.
use super::*;

impl Bridge {
    pub(super) fn apply_remote_snapshot(&self, snapshot: PlaybackSnapshot) {
        let Some(app) = self.app() else { return };
        let changed = {
            let state = self.shared.lock().unwrap();
            let old = state
                .remote_playback
                .snapshot
                .as_ref()
                .filter(|old| old.session == snapshot.session);
            (
                old.is_none_or(|old| {
                    old.audio_tracks != snapshot.audio_tracks
                        || old.audio_track != snapshot.audio_track
                }),
                old.is_none_or(|old| {
                    old.subtitle_tracks != snapshot.subtitle_tracks
                        || old.subtitle_track != snapshot.subtitle_track
                }),
                old.is_none_or(|old| {
                    old.secondary_subtitle_tracks != snapshot.secondary_subtitle_tracks
                        || old.secondary_subtitle_track != snapshot.secondary_subtitle_track
                }),
                old.is_none_or(|old| old.subtitle_style != snapshot.subtitle_style),
                old.is_none_or(|old| old.chapters != snapshot.chapters),
                old.is_none_or(|old| old.bookmarks != snapshot.bookmarks),
                // Rows or buttons that can appear or vanish: only then can
                // the focused control be gone.
                old.is_none_or(|old| {
                    old.capabilities != snapshot.capabilities
                        || old.resume_prompt != snapshot.resume_prompt
                        || old.next_episode_token != snapshot.next_episode_token
                        || old.queue.is_some() != snapshot.queue.is_some()
                }),
            )
        };
        let layout_changed =
            changed.0 || changed.1 || changed.2 || changed.3 || changed.4 || changed.5 || changed.6;
        app.global::<crate::RemoteBridge>()
            .set_queue_active(snapshot.queue.is_some());
        app.global::<crate::RemoteBridge>()
            .set_queue_countdown(snapshot.queue.as_ref().map_or(0, |q| q.countdown as i32));
        app.global::<crate::RemoteBridge>().set_queue_phase(
            snapshot
                .queue
                .as_ref()
                .map(|q| {
                    text::tr(match q.phase.as_str() {
                        "finished" => "Finished",
                        "paused" => "Queue paused",
                        "countdown" => "Next queued item",
                        "ready" => "Choose a stream",
                        _ => "Queue playing",
                    })
                })
                .unwrap_or("")
                .into(),
        );
        app.set_remote_loading(false);
        app.set_remote_reconnecting(false);
        app.set_remote_connected(snapshot.ready);
        app.set_remote_error(SharedString::default());
        app.set_remote_session(session_text(snapshot.session).into());
        app.set_remote_title(snapshot.title.clone().into());
        app.set_remote_episode(snapshot.episode.clone().into());
        app.set_remote_position(snapshot.time as f32);
        app.set_remote_duration(snapshot.duration as f32);
        app.set_remote_volume(snapshot.volume as f32);
        app.set_remote_speed(snapshot.speed as f32);
        app.set_remote_paused(snapshot.paused);
        app.set_remote_muted(snapshot.muted);
        app.set_remote_fullscreen(snapshot.fullscreen);
        app.set_remote_sleep_timer_available(snapshot.capabilities.sleep_timer);
        app.set_remote_sleep_timer_episodes_available(snapshot.capabilities.sleep_timer_episodes);
        app.set_remote_sleep_timer_duration(snapshot.sleep_timer.as_ref().is_some_and(|timer| {
            matches!(timer.mode, nova_playback_api::SleepTimerMode::Minutes(_))
        }));
        app.set_remote_sleep_timer_active(snapshot.sleep_timer.is_some());
        app.set_remote_sleep_timer_label(
            snapshot
                .sleep_timer
                .as_ref()
                .map(|timer| {
                    text::sleep_timer_status(
                        match timer.mode {
                            nova_playback_api::SleepTimerMode::Minutes(_) => 1,
                            nova_playback_api::SleepTimerMode::EndOfItem => 2,
                            _ => 3,
                        },
                        timer.remaining_seconds,
                        timer.remaining_episodes,
                    )
                })
                .unwrap_or_else(|| text::tr("Off").into())
                .into(),
        );
        app.set_remote_can_pause(snapshot.capabilities.pause);
        app.set_remote_can_mute(snapshot.capabilities.mute);
        app.set_remote_can_stop(snapshot.capabilities.stop);
        app.set_remote_can_seek(snapshot.capabilities.seek);
        app.set_remote_can_volume(snapshot.capabilities.volume);
        app.set_remote_can_speed(snapshot.capabilities.speed);
        app.set_remote_can_tracks(snapshot.capabilities.tracks);
        app.set_remote_can_fullscreen(snapshot.capabilities.fullscreen);
        app.set_remote_can_screenshot(snapshot.capabilities.screenshot);
        app.set_remote_phase(remote_phase_text(&snapshot).into());
        app.set_remote_time_text(
            format!(
                "{} / {}",
                crate::player::format_time(snapshot.time),
                crate::player::format_time(snapshot.duration)
            )
            .into(),
        );
        let tracks = |rows: &[PlaybackTrack], selected| {
            Rc::new(VecModel::from(
                rows.iter()
                    .map(|track| crate::TrackRow {
                        index: track.id,
                        title: track.label.clone().into(),
                        selected: track.id == selected,
                        ..Default::default()
                    })
                    .collect::<Vec<_>>(),
            ))
        };
        if changed.0 {
            app.set_remote_audio_tracks(
                tracks(&snapshot.audio_tracks, snapshot.audio_track).into(),
            );
        }
        if changed.1 {
            app.set_remote_sub_tracks(
                tracks(&snapshot.subtitle_tracks, snapshot.subtitle_track).into(),
            );
        }
        if changed.2 {
            app.set_remote_secondary_sub_tracks(
                tracks(
                    &snapshot.secondary_subtitle_tracks,
                    snapshot.secondary_subtitle_track,
                )
                .into(),
            );
        }
        app.set_remote_secondary_subtitle_position(snapshot.secondary_subtitle_position);
        if changed.3 {
            app.set_remote_subtitle_style(
                Rc::new(VecModel::from(
                    snapshot.subtitle_style.map(|v| v as f32).to_vec(),
                ))
                .into(),
            );
        }
        if changed.4 {
            app.set_remote_chapters(
                Rc::new(VecModel::from(
                    snapshot
                        .chapters
                        .iter()
                        .map(|row| crate::RemoteChapterRow {
                            id: row.id.clone().into(),
                            title: row.label.clone().into(),
                            time: crate::player::format_time(row.time).into(),
                        })
                        .collect::<Vec<_>>(),
                ))
                .into(),
            );
        }
        if changed.5 {
            app.set_remote_bookmarks(
                Rc::new(VecModel::from(
                    snapshot
                        .bookmarks
                        .iter()
                        .map(|row| crate::RemoteBookmarkRow {
                            id: row.id.clone().into(),
                            note: row.note.clone().into(),
                            time: crate::player::format_time(row.time).into(),
                        })
                        .collect::<Vec<_>>(),
                ))
                .into(),
            );
        }
        app.set_remote_chapters_truncated(snapshot.chapters_truncated);
        app.set_remote_bookmarks_truncated(snapshot.bookmarks_truncated);
        app.set_remote_bookmark_notice(snapshot.bookmark_notice.clone().into());
        app.set_remote_intro_skip_mode(snapshot.intro_skip_mode);
        app.set_remote_skip_segment_kind(snapshot.skip_segment_kind);
        app.set_remote_skip_token(snapshot.skip_token.clone().into());
        app.set_remote_subtitle_addon_status(snapshot.subtitle_addon_status);
        app.set_remote_decoder(snapshot.decoder);
        app.set_remote_brightness(snapshot.brightness as f32);
        app.set_remote_automatic_recovery(snapshot.automatic_recovery);
        app.set_remote_can_queue(snapshot.capabilities.queue);
        app.set_remote_can_chapters(snapshot.capabilities.chapters);
        app.set_remote_can_subtitle_style(snapshot.capabilities.subtitle_style);
        app.set_remote_can_secondary_subtitles(snapshot.capabilities.secondary_subtitles);
        app.set_remote_can_intro_skip(snapshot.capabilities.intro_skip);
        app.set_remote_can_bookmarks(snapshot.capabilities.bookmarks);
        app.set_remote_can_source_recovery(snapshot.capabilities.source_recovery);
        app.set_remote_can_source_offers(snapshot.capabilities.source_offers);
        app.set_remote_can_subtitle_discovery(snapshot.capabilities.subtitle_discovery);
        app.set_remote_can_decoder(snapshot.capabilities.decoder);
        app.set_remote_can_brightness(snapshot.capabilities.brightness);
        app.set_remote_resume_prompt(snapshot.resume_prompt);
        app.set_remote_prompt(remote_prompt_text(&snapshot).into());
        app.set_remote_prompt_token(if snapshot.resume_prompt {
            session_text(snapshot.session).into()
        } else {
            snapshot.next_episode_token.clone().into()
        });
        let mut state = self.shared.lock().unwrap();
        if state
            .remote_playback
            .snapshot
            .as_ref()
            .is_some_and(|old| old.session != snapshot.session)
        {
            state.remote_playback.queued.retain(|r| {
                !matches!(
                    r,
                    Request::Command { .. } | Request::Lookup(_) | Request::CurrentOffers { .. }
                )
            });
            state.remote_playback.remote_offers.clear();
            app.set_remote_offers(
                Rc::new(VecModel::from(Vec::<crate::RemoteOfferRow>::new())).into(),
            );
        }
        if let Some(command) = state.remote_playback.scene_resume_command(&snapshot) {
            state.remote_playback.queued.push_front(command);
        }
        state.remote_playback.snapshot = Some(snapshot);
        drop(state);
        // Recovering focus walks and instantiates the whole window tree. Every
        // snapshot (four a second during playback) did it, and the phone
        // controlling another device stuttered; only a changed layout needs it.
        if layout_changed && app.get_remote_controls_open() {
            app.recover_back_focus();
        }
    }

    pub(in crate::app) fn remote_tick(&self) {
        // Slint timers can still tick around Android lifecycle transitions.
        // Backgrounding must never launch discovery or controller polling.
        if !FOREGROUND.load(Ordering::Acquire) {
            let mut state = self.shared.lock().unwrap();
            state.remote_playback.queued.clear();
            state.remote_playback.scene_resume = None;
            return;
        }
        let Some(app) = self.app() else { return };
        if self
            .shared
            .lock()
            .unwrap()
            .remote_playback
            .begin_recovery(Instant::now())
        {
            tracing::info!(
                controls_open = app.get_remote_controls_open(),
                "remote control resumed"
            );
        }
        if let Some(engine) = nova_sync::engine() {
            self.reconcile_remote_polling_engine(&engine);
        }
        let mut devices_changed = false;
        {
            let mut state = self.shared.lock().unwrap();
            if let Some(engine) = nova_sync::engine() {
                let peers = engine.peers();
                state
                    .remote_playback
                    .discovered
                    .retain(|peer, _| peers.contains(peer));
                if app
                    .get_remote_devices()
                    .iter()
                    .any(|row| !peers.iter().any(|peer| peer == row.id.as_str()))
                {
                    let rows = app
                        .get_remote_devices()
                        .iter()
                        .filter(|row| peers.iter().any(|peer| peer == row.id.as_str()))
                        .collect::<Vec<_>>();
                    app.set_remote_has_playing_devices(rows.iter().any(|row| row.has_session));
                    app.set_remote_has_ready_devices(rows.iter().any(|row| row.ready));
                    app.set_remote_devices(Rc::new(VecModel::from(rows)).into());
                    devices_changed = true;
                }
            }
            if !app.get_stream_selector_open() {
                state.remote_playback.selector_lookups.clear();
                state.remote_playback.selector_engine = None;
            } else if let Some(engine) = nova_sync::engine() {
                state.remote_playback.reconcile_selector_cache(&engine);
            } else {
                state.remote_playback.selector_lookups.clear();
                state.remote_playback.selector_engine = None;
            }
        }
        // Peer removal may have destroyed the device row holding native focus.
        // Instantiate only after releasing SharedState: page callbacks can
        // re-enter the bridge while the replacement trees are published.
        if devices_changed && app.get_remote_devices_open() {
            app.recover_back_focus();
        }
        if !app.get_stream_selector_open()
            && !app.get_remote_controls_open()
            && self.remote_output_selected()
        {
            self.remote_disconnect();
        }
        let expired = {
            let mut state = self.shared.lock().unwrap();
            let r = &mut state.remote_playback;
            let expired = r
                .preview_seen
                .is_some_and(|seen| seen.elapsed() > Duration::from_secs(3));
            if expired {
                r.preview_owner = None;
                r.preview_seen = None;
            }
            r.offers
                .retain(|_, o| o.created.elapsed() < Duration::from_secs(300));
            expired
        };
        if expired {
            let _ = self.execute_playback_action(PlaybackAction::EndSpeedPreview);
        }
        if app.get_remote_controls_open() {
            let Some(engine) = nova_sync::engine() else {
                self.shared.lock().unwrap().remote_playback.scene_resume = None;
                app.set_remote_connected(false);
                return;
            };
            let (target, generation, request, is_lookup, lookup_session, queue_revision) = {
                let mut state = self.shared.lock().unwrap();
                let r = &mut state.remote_playback;
                if r.in_flight || r.target.is_empty() {
                    return;
                }
                if !engine.peers().contains(&r.target) {
                    drop(state);
                    self.remote_disconnect();
                    return;
                }
                let now = Instant::now();
                if !r.control_request_due(now) {
                    return;
                }
                if r.lookup_in_flight && r.queued.front().is_some_and(is_lookup_request) {
                    return;
                }
                let request = r.queued.pop_front().unwrap_or(Request::Snapshot);
                r.control_poll.attempted = Some(now);
                let is_lookup = is_lookup_request(&request);
                if matches!(request, Request::Start { .. }) {
                    r.selector_lookups.remove(&r.target);
                }
                if is_lookup {
                    if r.lookup_in_flight {
                        return;
                    }
                    r.lookup_in_flight = true;
                } else {
                    r.in_flight = true;
                }
                (
                    r.target.clone(),
                    r.generation,
                    request,
                    is_lookup,
                    r.snapshot.as_ref().and_then(|s| s.session),
                    r.queue_revision,
                )
            };
            let queue_request = matches!(&request, Request::QueueStart { .. });
            let queue_lookup = queue_request
                || matches!(
                    &request,
                    Request::Command {
                        action: PlaybackAction::QueueSkip,
                        ..
                    }
                );
            // Losing a status poll loses nothing the user asked for.
            let status_poll = matches!(&request, Request::Snapshot);
            let current_offers = matches!(&request, Request::CurrentOffers { .. });
            // Queued lookups only come from accepting the receiver's
            // next-episode prompt. Their offers continue that same session, so
            // a pick replaces it without a separate confirmation.
            let next_episode_offers = matches!(&request, Request::Lookup(_));
            let semantic = semantic_request(&request);
            let started_offer = match &request {
                Request::Start {
                    offer_id,
                    expected_session,
                } => Some((offer_id.clone(), *expected_session)),
                _ => None,
            };
            let request = match engine.prepare_playback_request(&target, request) {
                Ok(request) => request,
                Err(_) => {
                    let mut state = self.shared.lock().unwrap();
                    if is_lookup {
                        state.remote_playback.lookup_in_flight = false;
                    } else {
                        state.remote_playback.in_flight = false;
                    }
                    state.remote_playback.control_poll.complete(None);
                    state.remote_playback.queued.clear();
                    state.remote_playback.scene_resume = None;
                    drop(state);
                    app.set_remote_reconnecting(false);
                    app.set_remote_error(error_text(&PlaybackError::Unavailable).into());
                    if let Some((name, id, session)) = semantic {
                        self.publish_remote_semantic_ack(name, &id, session, false);
                    }
                    return;
                }
            };
            let b = self.clone();
            thread::spawn(move || {
                // Lifecycle can change between preparing and starting the worker.
                let response = if FOREGROUND.load(Ordering::Acquire) {
                    engine.request_prepared_playback(request)
                } else {
                    Err(std::io::Error::other("playback controller backgrounded").into())
                };
                let _ = crate::app::profiles::invoke_from_event_loop(move || {
                    let response = match response {
                        Ok(Response::Snapshot(snapshot)) if !snapshot.valid_payload() => {
                            Ok(Response::Error(PlaybackError::InvalidRequest))
                        }
                        Ok(Response::Offers(offers))
                            if offers.len() > REMOTE_OFFER_LIMIT
                                || offers.iter().any(|o| {
                                    o.id.is_empty()
                                        || o.id.len() > 64
                                        || o.name.len() > 128
                                        || o.description.len() > 512
                                        || o.size.len() > 32
                                }) =>
                        {
                            Ok(Response::Error(PlaybackError::InvalidRequest))
                        }
                        response => response,
                    };
                    {
                        let mut state = b.shared.lock().unwrap();
                        if state.remote_playback.generation != generation {
                            return;
                        }
                        if !nova_sync::engine()
                            .is_some_and(|current| Arc::ptr_eq(&current, &engine))
                        {
                            state.remote_playback.in_flight = false;
                            state.remote_playback.lookup_in_flight = false;
                            state.remote_playback.queued.clear();
                            state.remote_playback.scene_resume = None;
                            return;
                        }
                        if queue_lookup && state.remote_playback.queue_revision != queue_revision {
                            return;
                        }
                        if is_lookup {
                            state.remote_playback.lookup_in_flight = false;
                        } else {
                            state.remote_playback.in_flight = false;
                        }
                        if !FOREGROUND.load(Ordering::Acquire) {
                            state.remote_playback.queued.clear();
                            state.remote_playback.scene_resume = None;
                            return;
                        }
                        let r = &mut state.remote_playback;
                        if let Some((offer, expected)) = &started_offer {
                            let accepted = match (&mut r.scene_resume, &response) {
                                (Some(pending), Ok(Response::Snapshot(snapshot))) => {
                                    pending.accept_start(offer, *expected, snapshot)
                                }
                                _ => false,
                            };
                            if !accepted {
                                r.scene_resume = None;
                            }
                        } else if !matches!(
                            &response,
                            Ok(Response::Snapshot(_) | Response::Accepted | Response::Offers(_))
                        ) {
                            r.scene_resume = None;
                        }
                        match &response {
                            Ok(Response::Snapshot(snapshot)) => {
                                r.control_poll.complete(Some(snapshot.clone()))
                            }
                            Ok(Response::Accepted | Response::Offers(_)) => {
                                r.control_poll.recovered();
                                // Commands which acknowledge without a snapshot
                                // need an immediate read to publish their result.
                                r.control_poll.attempted = None;
                            }
                            _ => r.control_poll.complete(None),
                        }
                        if is_lookup
                            && state
                                .remote_playback
                                .snapshot
                                .as_ref()
                                .and_then(|s| s.session)
                                != lookup_session
                        {
                            return;
                        }
                    }
                    if let Some((name, id, session)) = semantic {
                        b.publish_remote_semantic_ack(
                            name,
                            &id,
                            session,
                            matches!(&response, Ok(Response::Accepted | Response::Snapshot(_))),
                        );
                    }
                    match response {
                        Ok(Response::Snapshot(snapshot)) => b.apply_remote_snapshot(snapshot),
                        Ok(Response::Offers(offers)) => {
                            if let Some(app) = b.app() {
                                app.set_remote_offers(
                                    Rc::new(VecModel::from(
                                        offers
                                            .iter()
                                            .map(|o| crate::RemoteOfferRow {
                                                id: o.id.clone().into(),
                                                title: o.name.clone().into(),
                                                description: o.description.clone().into(),
                                            })
                                            .collect::<Vec<_>>(),
                                    ))
                                    .into(),
                                );
                            }
                            let mut state = b.shared.lock().unwrap();
                            state.remote_playback.remote_offers = offers;
                            state.remote_playback.current_offers_session =
                                if current_offers || next_episode_offers {
                                    lookup_session
                                } else {
                                    None
                                };
                        }
                        Ok(Response::Accepted) => {}
                        Ok(Response::Error(error)) => {
                            if let Some(app) = b.app() {
                                app.set_remote_reconnecting(false);
                                app.set_remote_error(if queue_request && error == PlaybackError::NotFound { text::tr("Queue item is unavailable on this device. Sync, then retry or choose a source on the TV.").to_owned() } else if queue_request && error == PlaybackError::Unavailable { text::tr("Select and unlock the same profile on the playing device.").to_owned() } else { error_text(&error) }.into());
                            }
                            if !is_lookup
                                && matches!(
                                    error,
                                    PlaybackError::Unauthorized
                                        | PlaybackError::StaleSession
                                        | PlaybackError::Unavailable
                                )
                            {
                                b.shared.lock().unwrap().remote_playback.queued.clear();
                            }
                        }
                        _ => {
                            if let Some(app) = b.app() {
                                let connecting = b
                                    .shared
                                    .lock()
                                    .unwrap()
                                    .remote_playback
                                    .connecting(Instant::now());
                                if status_poll && connecting {
                                    b.show_remote_connecting(&app);
                                } else {
                                    app.set_remote_connected(false);
                                    app.set_remote_loading(false);
                                    app.set_remote_reconnecting(false);
                                    app.set_remote_error(
                                        error_text(&PlaybackError::Unavailable).into(),
                                    );
                                }
                            }
                            b.shared.lock().unwrap().remote_playback.queued.clear();
                        }
                    }
                    // Preserve queue order while letting commands run as soon
                    // as the previous operation completes, without timer delay.
                    b.remote_tick();
                });
            });
        } else {
            let home_visible = app.get_show_home()
                && !app.get_party_page_open()
                && !app.get_player_open()
                && !app.get_modal_visible()
                && !app.get_show_library()
                && !app.get_show_settings()
                && !app.get_show_about()
                && !app.get_more_open()
                && !app.get_show_calendar()
                && !app.get_show_downloads();
            let due = {
                let mut state = self.shared.lock().unwrap();
                let home_enabled = state.cache_settings.home_devices_enabled;
                let r = &mut state.remote_playback;
                let view = if app.get_remote_devices_open() || app.get_stream_selector_open() {
                    DiscoveryView::Picker
                } else if home_visible && home_enabled {
                    DiscoveryView::Home
                } else {
                    DiscoveryView::Hidden
                };
                let opened_picker = view == DiscoveryView::Picker && r.discovery_view != view;
                r.discovery_view = view;
                let now = Instant::now();
                opened_picker
                    || r.discovery_interval(app.get_remote_has_playing_devices(), now)
                        .is_some_and(|interval| poll_due(r.discovery_at, now, interval))
            };
            if due {
                self.poll_playback_devices(false);
            }
        }
    }

    pub(super) fn refresh_playback_devices(&self) {
        self.poll_playback_devices(true);
    }

    fn poll_playback_devices(&self, force: bool) {
        if !FOREGROUND.load(Ordering::Acquire) {
            return;
        }
        let Some(engine) = nova_sync::engine() else {
            if let Some(app) = self.app() {
                app.set_remote_has_playing_devices(false);
                app.set_remote_has_ready_devices(false);
                app.set_remote_devices(Default::default());
                if app.get_remote_devices_open() {
                    app.recover_back_focus();
                }
            }
            return;
        };
        self.reconcile_remote_polling_engine(&engine);
        let now = Instant::now();
        let allowed = engine.peers();
        let (peers, token) = {
            let mut state = self.shared.lock().unwrap();
            let r = &mut state.remote_playback;
            r.discovered.retain(|peer, _| allowed.contains(peer));
            if r.discovery_running {
                r.discovery_forced |= force;
                return;
            }
            let pending_force = std::mem::take(&mut r.discovery_forced);
            let force = force || pending_force;
            let peers = r.discovery_peers(&allowed, now, force);
            r.discovery_at = Some(now);
            r.discovery_running = true;
            r.discovery_token = r.discovery_token.wrapping_add(1);
            (peers, r.discovery_token)
        };
        let b = self.clone();
        thread::spawn(move || {
            // Bounded discovery fan-out, published per answer so an offline
            // device cannot hold back the ones that are reachable.
            let (tx, answers) = std::sync::mpsc::channel();
            for peer in peers {
                let engine = engine.clone();
                let tx = tx.clone();
                thread::spawn(move || {
                    let snapshot = if FOREGROUND.load(Ordering::Acquire) {
                        match engine.request_playback(&peer, Request::Snapshot) {
                            Ok(Response::Snapshot(s)) => Some(s),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    let _ = tx.send((peer, snapshot));
                });
            }
            drop(tx);
            for answer in answers {
                b.publish_discovery(&engine, token, Some(answer));
            }
            b.publish_discovery(&engine, token, None);
        });
    }

    /// Called from the discovery worker with one device's answer, then with
    /// `None` once every device has answered or failed.
    fn publish_discovery(
        &self,
        engine: &Arc<nova_sync::SyncEngine>,
        token: u64,
        answer: Option<(String, Option<PlaybackSnapshot>)>,
    ) {
        // Names come from the sync store, whose lock a sync exchange holds
        // across its database commit: read them here, not on the UI thread.
        let names = engine.peer_names();
        let engine = engine.clone();
        let b = self.clone();
        let _ = crate::app::profiles::invoke_from_event_loop(move || {
            let finished = answer.is_none();
            {
                let mut state = b.shared.lock().unwrap();
                let r = &mut state.remote_playback;
                if r.discovery_token != token {
                    return;
                }
                if finished {
                    r.discovery_running = false;
                }
            }
            let Some(current) = nova_sync::engine() else {
                return;
            };
            if !Arc::ptr_eq(&current, &engine) || !FOREGROUND.load(Ordering::Acquire) {
                return;
            }
            let Some(app) = b.app() else { return };
            let allowed = current.peers();
            let (rows, refresh_pending) = {
                let mut state = b.shared.lock().unwrap();
                let r = &mut state.remote_playback;
                r.discovered.retain(|peer, _| allowed.contains(peer));
                if let Some((peer, snapshot)) = answer
                    && allowed.contains(&peer)
                {
                    r.discovered.entry(peer).or_default().complete(snapshot);
                }
                let rows = allowed
                    .into_iter()
                    .map(|peer| {
                        let name = names.get(&peer).cloned();
                        device_row(name, r.discovered.get(&peer), peer)
                    })
                    .collect::<Vec<_>>();
                (rows, finished && r.discovery_forced)
            };
            // Most answers repeat what is already shown; replacing the model
            // and recovering focus walk the window tree.
            if !app.get_remote_devices().iter().eq(rows.iter().cloned()) {
                app.set_remote_has_playing_devices(rows.iter().any(|row| row.has_session));
                app.set_remote_has_ready_devices(rows.iter().any(|row| row.ready));
                app.set_remote_devices(Rc::new(VecModel::from(rows)).into());
                if app.get_remote_devices_open() {
                    app.recover_back_focus();
                }
            }
            if refresh_pending {
                b.poll_playback_devices(false);
            }
        });
    }
}
