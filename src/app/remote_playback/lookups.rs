//! Streams and metadata looked up for the other device.
use super::*;

impl Bridge {
    pub(super) fn lookup_current_remote_streams(
        &self,
        peer: PeerContext,
        session: SessionId,
        done: Completion,
    ) {
        let snapshot = self.playback_snapshot();
        if snapshot.session != Some(session) {
            done(Response::Error(PlaybackError::StaleSession));
            return;
        }
        if !snapshot.ready || !snapshot.capabilities.source_offers {
            done(Response::Error(PlaybackError::Unsupported));
            return;
        }
        let Some(media) = self.current_playback_identity() else {
            done(Response::Error(PlaybackError::NotFound));
            return;
        };
        let source = self.player.screenshot_session();
        let b = self.clone();
        let owner = peer.clone();
        self.lookup_remote_streams(
            peer,
            media,
            Box::new(move |response| {
                done(b.finish_current_remote_lookup(&owner, session, source, response))
            }),
        );
    }

    /// The lookup can finish after its controller/source has gone away. Only
    /// these newly allocated offers are retired; unrelated lookups remain valid.
    pub(super) fn finish_current_remote_lookup(
        &self,
        owner: &PeerContext,
        session: SessionId,
        source: u64,
        response: Response,
    ) -> Response {
        let mut state = self.shared.lock().unwrap();
        let current = owner.is_authorized()
            && FOREGROUND.load(Ordering::Acquire)
            && state.cache_settings.remote_control_enabled
            && !state.party.active()
            && state.remote_playback.session == Some(session)
            && self.player.screenshot_session() == source;
        match response {
            Response::Offers(offers) => {
                for offer in &offers {
                    if current {
                        if let Some(row) = state.remote_playback.offers.get_mut(&offer.id) {
                            row.retry_session = Some((session, source));
                        }
                    } else {
                        state.remote_playback.offers.remove(&offer.id);
                    }
                }
                if current {
                    Response::Offers(offers)
                } else {
                    Response::Error(PlaybackError::StaleSession)
                }
            }
            response => response,
        }
    }

    pub(super) fn lookup_remote_streams(
        &self,
        peer: PeerContext,
        mut media: MediaIdentity,
        done: Completion,
    ) {
        if !profile_policy::allows_title(
            &profiles::ProfileStore::capture(),
            &media.media_type,
            &media.title_id,
        ) {
            done(Response::Error(PlaybackError::Unavailable));
            return;
        }
        if media.title_id.is_empty()
            || media.title_id.len() > 1024
            || media.episode_id.len() > 1024
            || media.title.len() > 512
            || media.episode.len() > 512
            || !matches!(media.media_type.as_str(), "movie" | "series" | "anime")
        {
            done(Response::Error(PlaybackError::InvalidRequest));
            return;
        }
        if self.shared.lock().unwrap().remote_playback.role == Role::Remote {
            done(Response::Error(PlaybackError::Busy));
            return;
        }
        let cached =
            read_episodes_cache_for(&media.media_type, &media.title_id).unwrap_or_default();
        let header = read_meta_header_for(&media.media_type, &media.title_id);
        let urls = {
            let state = self.shared.lock().unwrap();
            state
                .installed
                .iter()
                .filter(|a| {
                    a.enabled
                        && a.available
                        && a.manifest
                            .accepts("meta", &media.media_type, &media.title_id)
                })
                .filter_map(|a| Addon::new(&a.url).ok())
                .map(|a| a.meta_url(&media.media_type, &media.title_id))
                .collect::<Vec<_>>()
        };
        let cached_episode = remote_episode(&cached, &media.episode_id);
        if media.media_type == "movie" || cached_episode.is_some() {
            if let Some(video) = cached_episode {
                media.episode_id = video.id.clone();
            }
            self.lookup_remote_context(
                peer,
                media,
                cached,
                header.map(|h| h.year).unwrap_or_default(),
                done,
            );
        } else {
            self.lookup_remote_metadata(peer, media, urls.into(), done);
        }
    }

    fn lookup_remote_metadata(
        &self,
        peer: PeerContext,
        media: MediaIdentity,
        mut urls: VecDeque<String>,
        done: Completion,
    ) {
        let Some(url) = urls.pop_front() else {
            done(Response::Error(PlaybackError::NotFound));
            return;
        };
        if !peer.is_authorized() || !self.remote_control_enabled() {
            done(Response::Error(PlaybackError::Unauthorized));
            return;
        }
        let b = self.clone();
        net::fetch_bytes(url, move |result| {
            let item = result
                .ok()
                .and_then(|bytes| Addon::parse_meta(&bytes).ok().flatten())
                .filter(|item| meta_matches_request(item, &media.media_type, &media.title_id));
            let _ = crate::app::profiles::invoke_from_event_loop(move || {
                b.apply_remote_metadata(peer, media, urls, item, done);
            });
        });
    }

    pub(super) fn apply_remote_metadata(
        &self,
        peer: PeerContext,
        mut media: MediaIdentity,
        urls: VecDeque<String>,
        item: Option<MetaItem>,
        done: Completion,
    ) {
        if !peer.is_authorized() || !self.remote_control_enabled() {
            done(Response::Error(PlaybackError::Unauthorized));
            return;
        }
        if let Some(item) = item {
            let videos = write_episode_meta_cache_for(&media.media_type, &media.title_id, &item);
            // Reconciliation can preserve receiver-native IDs from an older
            // cache. Resolve against its result, with the same rules as cache hits.
            if let Some(video) = remote_episode(&videos, &media.episode_id) {
                media.episode_id = video.id.clone();
                self.lookup_remote_context(
                    peer,
                    media,
                    videos,
                    item.preview
                        .release_info
                        .as_ref()
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    done,
                );
                return;
            }
        }
        self.lookup_remote_metadata(peer, media, urls, done);
    }

    fn lookup_remote_context(
        &self,
        peer: PeerContext,
        media: MediaIdentity,
        videos: Vec<Video>,
        year: String,
        done: Completion,
    ) {
        if !peer.is_authorized() || !self.remote_control_enabled() {
            done(Response::Error(PlaybackError::Unauthorized));
            return;
        }
        let context = ModalItem {
            details: Default::default(),
            open_token: Arc::new(()),
            pending_watch_now: None,
            episodes_loading: false,
            id: media.title_id.clone(),
            type_: media.media_type.clone(),
            request_id: media.episode_id.clone(),
            videos,
            season_backdrops: HashMap::new(),
            seasons: vec![],
            season_index: 0,
            episode_page: 0,
            name: media.title.clone(),
            year,
            poster_url: String::new(),
            background_url: String::new(),
            logo_url: String::new(),
            description: String::new(),
            genres: vec![],
        };
        let urls = {
            let state = self.shared.lock().unwrap();
            detail::stream_search_urls_for_context(&state.installed, &context, &media.episode_id)
        };
        self.lookup_remote_sources(peer, media, urls, done);
    }

    fn lookup_remote_sources(
        &self,
        peer: PeerContext,
        media: MediaIdentity,
        urls: Vec<(String, String, String, u64)>,
        done: Completion,
    ) {
        if !peer.is_authorized() || !self.remote_control_enabled() {
            done(Response::Error(PlaybackError::Unauthorized));
            return;
        }
        let settings = nova_providers::plugin_settings::settings_generation();
        if urls.is_empty() {
            self.finish_remote_lookup(peer, media, Vec::new(), settings, done);
            return;
        }
        // Fetch concurrently, then flatten in receiver addon order. Waiting for
        // one provider must not postpone starting every other provider.
        let batch = Arc::new(Mutex::new(RemoteLookupBatch {
            remaining: urls.len(),
            rows: vec![None; urls.len()],
            done: Some(done),
        }));
        for (index, (label, url, owner, generation)) in urls.into_iter().enumerate() {
            let batch = batch.clone();
            let peer = peer.clone();
            let media = media.clone();
            let bridge = self.clone();
            net::fetch_bytes(url, move |result| {
                let streams = result
                    .ok()
                    .and_then(|bytes| Addon::parse_streams(&bytes).ok())
                    .unwrap_or_default();
                let _ = crate::app::profiles::invoke_from_event_loop(move || {
                    if !peer.is_authorized() || !bridge.remote_control_enabled() {
                        if let Some(done) = batch.lock().unwrap().done.take() {
                            done(Response::Error(PlaybackError::Unauthorized));
                        }
                        return;
                    }
                    let current = {
                        let state = bridge.shared.lock().unwrap();
                        settings == nova_providers::plugin_settings::settings_generation()
                            && state.installed.iter().any(|a| {
                                a.url == owner
                                    && a.enabled
                                    && a.available
                                    && a.generation == generation
                            })
                    };
                    let rows = if current {
                        streams
                            .into_iter()
                            .take(80)
                            .filter_map(|stream| {
                                let source =
                                    stream_source_for_addon(&stream, &owner, generation, settings);
                                if matches!(
                                    source,
                                    StreamSource::Unsupported | StreamSource::ExternalUrl(_)
                                ) {
                                    return None;
                                }
                                Some((
                                    StreamUi {
                                        id: String::new(),
                                        choice_id: Some(stream_choice_identity(
                                            &owner,
                                            &media.media_type,
                                            &media.episode_id,
                                            &stream,
                                        )),
                                        owner_url: owner.clone(),
                                        display: stream_display(&stream),
                                        card: stream_card_text(&stream),
                                        source,
                                        addon: label.clone(),
                                        download: None,
                                    },
                                    generation,
                                ))
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let completed = batch.lock().unwrap().push(index, rows);
                    if let Some((rows, done)) = completed {
                        bridge.finish_remote_lookup(peer, media, rows, settings, done);
                    }
                });
            });
        }
    }

    pub(super) fn finish_remote_lookup(
        &self,
        peer: PeerContext,
        media: MediaIdentity,
        rows: Vec<(StreamUi, u64)>,
        settings_generation: u64,
        done: Completion,
    ) {
        if !peer.is_authorized() || !self.remote_control_enabled() {
            done(Response::Error(PlaybackError::Unauthorized));
            return;
        }
        let policy_owner = profiles::ProfileStore::capture();
        if !profile_policy::allows_title(&policy_owner, &media.media_type, &media.title_id) {
            done(Response::Error(PlaybackError::Unavailable));
            return;
        }
        // Earlier addon replies may already be buffered when settings change.
        // Never relabel their old account-dependent sources with the new epoch.
        if settings_generation != nova_providers::plugin_settings::settings_generation() {
            done(Response::Error(PlaybackError::NotFound));
            return;
        }
        // Offers belong to this receiver profile. Controller-side caps never
        // remove sources that the target device can use.
        let rules = self.effective_stream_filter_rules();
        let mut allowed = StreamUi::allowed_sources(policy_owner.clone());
        let mut rows = rows
            .into_iter()
            .filter(|(row, _)| allowed(row))
            .filter(|(row, _)| row.source.is_on_device() || rules.accepts(&row.card.filter_facts))
            .collect::<Vec<_>>();
        // The same last-used/recommendation policy as this device's own stream
        // selector. The chosen row leads the addon rows and its offer ID carries
        // a display hint for the controller (see `offer_hint`).
        let now = nova_config::now_secs();
        let last_used = self.last_stream.identity(now).filter(|id| {
            rows.iter().any(|(row, _)| {
                stream_recommendation_usable(row) && row.choice_id.as_deref() == Some(id)
            })
        });
        let recommended = if last_used.is_some() {
            None
        } else {
            let streams = rows.iter().map(|(row, _)| row.clone()).collect::<Vec<_>>();
            stream_series_scope(&media.media_type, &media.title_id)
                .and_then(|id| self.last_stream.series_preference(&id, now))
                .and_then(|preference| recommended_stream(&streams, None, &preference))
                .and_then(|index| streams[index].choice_id.clone())
        };
        let hinted = last_used.clone().or_else(|| recommended.clone());
        if let Some(index) = hinted.as_deref().and_then(|id| {
            rows.iter()
                .position(|(row, _)| row.choice_id.as_deref() == Some(id))
        }) {
            let row = rows.remove(index);
            rows.insert(0, row);
        }
        if rules.enabled {
            rows.sort_by(|(a, _), (b, _)| {
                a.source
                    .place()
                    .cmp(&b.source.place())
                    .then_with(|| rules.compare(&a.card.filter_facts, &b.card.filter_facts))
            });
        }
        let mut offers = Vec::new();
        for stream in self
            .local_offers(&media.media_type, &media.title_id, &media.episode_id)
            .into_iter()
            .take(REMOTE_OFFER_LIMIT)
        {
            offers.push(self.retain_remote_offer(
                &peer.peer_id,
                &media,
                stream,
                0,
                settings_generation,
                OfferHint::None,
            ));
        }
        // Receiver-owned completed artifacts stay ahead of addon streams.
        for job in self
            .downloads
            .jobs()
            .into_iter()
            .filter(|job| {
                job.media_type == media.media_type
                    && job.media_id == media.title_id
                    && job.request_id == media.episode_id
                    && job.phase == crate::download::DownloadPhase::Completed
                    && smart_offline::allows_download(&policy_owner, job)
            })
            .take(REMOTE_OFFER_LIMIT.saturating_sub(offers.len()))
        {
            if let Some(path) = job.artifact_path.clone().filter(|path| path.is_file()) {
                let stream = StreamUi {
                    id: format!("download:{}", job.id),
                    choice_id: None,
                    owner_url: String::new(),
                    display: job.title.clone(),
                    card: downloaded_stream_card(&job),
                    source: StreamSource::Downloaded {
                        job_id: job.id.clone(),
                        path,
                    },
                    addon: text::tr("Downloaded").into(),
                    download: Some(job),
                };
                offers.push(self.retain_remote_offer(
                    &peer.peer_id,
                    &media,
                    stream,
                    0,
                    settings_generation,
                    OfferHint::None,
                ));
            }
        }
        // Like the local list, each hint marks the first matching offer only.
        let (mut last_used_tagged, mut recommended_tagged) = (false, false);
        for (stream, generation) in rows
            .into_iter()
            .take(REMOTE_OFFER_LIMIT.saturating_sub(offers.len()))
        {
            let choice = stream.choice_id.as_deref();
            let hint = if !last_used_tagged && choice.is_some() && choice == last_used.as_deref() {
                last_used_tagged = true;
                OfferHint::LastUsed
            } else if !recommended_tagged && choice.is_some() && choice == recommended.as_deref() {
                recommended_tagged = true;
                OfferHint::Recommended
            } else {
                OfferHint::None
            };
            offers.push(self.retain_remote_offer(
                &peer.peer_id,
                &media,
                stream,
                generation,
                settings_generation,
                hint,
            ));
        }
        done(Response::Offers(offers));
    }
}
