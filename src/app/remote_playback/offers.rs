//! Offered streams and starting one of them.
use super::*;

impl Bridge {
    pub(super) fn retain_remote_offer(
        &self,
        peer: &str,
        media: &MediaIdentity,
        stream: StreamUi,
        addon_generation: u64,
        settings_generation: u64,
        hint: OfferHint,
    ) -> PlaybackOffer {
        let mut state = self.shared.lock().unwrap();
        let remote = &mut state.remote_playback;
        remote
            .offers
            .retain(|_, o| o.created.elapsed() < Duration::from_secs(300));
        if remote.offers.len() >= 2048
            && let Some(oldest) = remote
                .offers
                .iter()
                .min_by_key(|(_, o)| o.created)
                .map(|(id, _)| id.clone())
        {
            remote.offers.remove(&oldest);
        }
        remote.offer_sequence = remote.offer_sequence.wrapping_add(1);
        let id = format!("{}:{}{}", *BOOT, remote.offer_sequence, hint.suffix());
        let offer = PlaybackOffer {
            id: id.clone(),
            name: remote_display_text(&stream.addon, 128),
            description: remote_display_text(&stream.display, 512),
            size: remote_display_text(&stream.card.size, 32),
        };
        remote.offers.insert(
            id,
            Offer {
                peer: peer.into(),
                media: media.clone(),
                stream,
                created: Instant::now(),
                settings_generation,
                addon_generation,
                retry_session: None,
            },
        );
        offer
    }

    pub(super) fn start_remote_offer(
        &self,
        peer: &PeerContext,
        id: &str,
        expected: Option<SessionId>,
    ) -> Response {
        let stream = match self.accept_remote_offer(peer, id, expected) {
            Ok(stream) => stream,
            Err(error) => return Response::Error(error),
        };
        self.launch_remote_offer(stream)
    }

    pub(super) fn launch_remote_offer(&self, stream: StreamUi) -> Response {
        // Acceptance retained this receiver-owned source and queue identity.
        // Detail's selection helpers belong to a separate browsing intent.
        self.play_remote_source(stream.source, &stream.display);
        let snapshot = self.playback_snapshot();
        if snapshot.session.is_none() {
            Response::Error(PlaybackError::Failed(String::new()))
        } else {
            Response::Snapshot(snapshot)
        }
    }

    /// Accept while the old source still owns its timeline/preferences. Native
    /// launch is a separate step and may fail synchronously on this device.
    pub(super) fn accept_remote_offer(
        &self,
        peer: &PeerContext,
        id: &str,
        expected: Option<SessionId>,
    ) -> Result<StreamUi, PlaybackError> {
        let offer = {
            let mut state = self.shared.lock().unwrap();
            let r = &state.remote_playback;
            if r.role == Role::Remote {
                return Err(PlaybackError::Busy);
            }
            if r.session != expected {
                return Err(PlaybackError::StaleSession);
            }
            let Some(offer) = r.offers.get(id) else {
                return Err(PlaybackError::NotFound);
            };
            if offer.retry_session.is_some_and(|(session, source)| {
                expected != Some(session) || self.player.screenshot_session() != source
            }) {
                return Err(PlaybackError::StaleSession);
            }
            if !profile_policy::allows_title(
                &profiles::ProfileStore::capture(),
                &offer.media.media_type,
                &offer.media.title_id,
            ) || !offer
                .stream
                .source_allowed(&profiles::ProfileStore::capture())
                || offer.peer != peer.peer_id
                || offer.created.elapsed() > Duration::from_secs(300)
                || offer.settings_generation
                    != nova_providers::plugin_settings::settings_generation()
                || (!offer.stream.source.is_on_device()
                    && !stream_filters::effective_rules(&state.cache_settings)
                        .accepts(&offer.stream.card.filter_facts))
                || (!offer.stream.owner_url.is_empty()
                    && !state.installed.iter().any(|a| {
                        a.url == offer.stream.owner_url
                            && a.enabled
                            && a.available
                            && a.generation == offer.addon_generation
                    }))
            {
                return Err(PlaybackError::NotFound);
            }
            state.remote_playback.offers.remove(id).unwrap()
        };
        // Capture at acceptance, after lookup latency, while the old source
        // still owns its playhead and semantic track preferences.
        let retry = if offer.retry_session.is_some() {
            let Some(retry) = self.capture_remote_retry() else {
                return Err(PlaybackError::StaleSession);
            };
            Some(retry)
        } else {
            None
        };
        if expected.is_some() {
            if retry.is_some() {
                self.player.with_preserved_fullscreen_on_close(|| {
                    let _ = self.dispatch_playback_action(PlaybackAction::Stop);
                });
            } else {
                let _ = self.dispatch_playback_action(PlaybackAction::Stop);
            }
        }
        self.queue_note_stream_for(
            &offer.media.media_type,
            &offer.media.title_id,
            &offer.media.episode_id,
            &offer.stream,
        );
        if let Some(identity) = offer.stream.choice_id.clone() {
            self.last_stream.remember(identity, now_secs());
        }
        {
            let mut state = self.shared.lock().unwrap();
            state.remote_playback.start_context = Some(offer.media);
            state.remote_playback.start_retry = retry;
            state.remote_playback.start_stream =
                Some(playback::SelectedStream::from_row(&offer.stream));
        }
        Ok(offer.stream)
    }

    fn play_remote_source(&self, source: StreamSource, display: &str) {
        match source {
            StreamSource::Url(url) => {
                self.open_player(url);
            }
            StreamSource::UrlWithOptions {
                url,
                headers,
                subtitles,
            } => {
                self.open_player_with_options(url, headers, subtitles);
            }
            StreamSource::Resolver {
                provider_url,
                token,
                settings_generation,
                addon_generation,
            } => self.play_provider_resolver(
                provider_url,
                token,
                settings_generation,
                addon_generation,
            ),
            StreamSource::Torrent {
                info_hash,
                file_idx,
            } => self.play_torrent(display, info_hash, file_idx),
            StreamSource::Downloaded { job_id, .. } => self.play_download(&job_id),
            StreamSource::Local { file_id } => self.play_remote_local(file_id),
            StreamSource::Unsupported | StreamSource::ExternalUrl(_) => {}
        }
        let mut state = self.shared.lock().unwrap();
        state.remote_playback.start_context = None;
        state.remote_playback.start_retry = None;
        state.remote_playback.start_stream = None;
    }
}
