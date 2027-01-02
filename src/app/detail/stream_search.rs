//! Asking addons for a title's streams and receiving their answers.
use super::*;

impl Bridge {
    /// Fetch and display streams for `request_id` (a movie id, or the
    /// `<item>:<season>:<episode>` id of a picked episode) from every
    /// installed addon that provides streams for the modal item's type.
    pub(in crate::app) fn start_stream_search(&self, request_id: String) {
        self.start_stream_search_inner(request_id, false);
    }

    /// Explicit refresh preserves the selected addon while replacing every
    /// source response. Navigation continues to start from All.
    pub(in crate::app) fn start_stream_search_inner(
        &self,
        request_id: String,
        preserve_filter: bool,
    ) {
        if !self.party_stream_lookup_allowed(&request_id) {
            return;
        }
        if profile_policy::entry_blocked() {
            return;
        }
        self.publish_stream_refresh_gate();
        if self.remote_output_selected() {
            if let Some(modal) = self.shared.lock().unwrap().modal_item.as_mut() {
                modal.request_id = request_id.clone();
            }
            if self.remote_reload_streams() {
                return;
            }
        }
        let changed = self
            .shared
            .lock()
            .unwrap()
            .modal_item
            .as_ref()
            .is_some_and(|modal| modal.request_id != request_id);
        if changed {
            self.cancel_pending_for_navigation();
        }
        let modal_type = {
            let state = self.shared.lock().unwrap();
            state
                .modal_item
                .as_ref()
                .map(|m| m.type_.clone())
                .unwrap_or_default()
        };
        if modal_type.is_empty() {
            return;
        }

        // Endpoint URLs built on the main thread (pure URL math); the rows
        // are then fetched addon-by-addon via fetch-continuations. Each URL
        // carries its addon label so results can be grouped into pills.
        let stream_urls = {
            let state = self.shared.lock().unwrap();
            let mut urls = stream_search_urls_for(&state, &request_id);
            if state.season_download.is_some() {
                urls.truncate(16);
            }
            urls
        };

        let mut seen_labels = HashSet::new();
        let requested: Vec<String> = stream_urls
            .iter()
            .map(|(label, ..)| label.clone())
            .filter(|label| seen_labels.insert(label.clone()))
            .collect();
        let addon_count = requested.len();
        // Show one pill per addon being queried right away (spinner), then
        // drop each one that answers with no streams.
        let (generation, filter) = {
            let mut state = self.shared.lock().unwrap();
            let selected = preserve_filter
                .then(|| {
                    state
                        .stream_filter
                        .checked_sub(1)
                        .and_then(|index| state.stream_addons.get(index))
                        .cloned()
                })
                .flatten();
            if let Some(m) = state.modal_item.as_mut() {
                m.request_id = request_id.clone();
            }
            state.stream_generation = state.stream_generation.wrapping_add(1);
            state.stream_revealed_ids.clear();
            state.streams.clear();
            state.stream_all.clear();
            state.stream_addons = requested.clone();
            state.stream_pending = stream_urls
                .iter()
                .map(|(_, _, owner, _)| owner.clone())
                .collect();
            state.stream_owner_order = state.stream_pending.clone();
            state.stream_cached_owners.clear();
            state.stream_owner_labels = stream_urls
                .iter()
                .map(|(label, _, owner, _)| (owner.clone(), label.clone()))
                .collect();
            state.stream_warnings.clear();
            state.stream_filter = selected
                .as_ref()
                .and_then(|label| requested.iter().position(|candidate| candidate == label))
                .map_or(0, |index| index + 1);
            state.stream_page = 0;
            (state.stream_generation, state.stream_filter)
        };
        if let Some(app) = self.app() {
            app.set_stream_addons(
                Rc::new(VecModel::from(
                    requested.iter().map(SharedString::from).collect::<Vec<_>>(),
                ))
                .into(),
            );
            app.set_stream_loading(Rc::new(VecModel::from(vec![true; requested.len()])).into());
            app.set_streams_searching(!requested.is_empty());
            app.set_stream_filter(filter as i32);
        }
        // Settings-driven refetches also need immediate in-flight feedback;
        // the entry publication above still saw the previous pending state.
        self.publish_stream_refresh_gate();
        // Show already-downloaded rows for this request immediately, before
        // the first addon answers. Addon streams keep streaming in per addon
        // (see `stream_addon_updated`), pinned below the downloads.
        self.apply_stream_filter();
        // `apply_stream_filter` picks the generic hint; restore the specific
        // "no addon provides streams" message when there is nothing to query.
        if addon_count == 0 {
            self.set_stream_hint(Some(StreamHint::Fixed(
                "No installed addon provides streams for this type.",
            )));
        }

        // Query every addon in parallel; each answer is pushed to the UI the
        // moment it arrives, so results appear addon-by-addon instead of
        // after the slowest one. An addon that fails or returns nothing is
        // reported with an empty row list so its pill is removed.
        let limit = if self.shared.lock().unwrap().season_download.is_some() {
            16
        } else {
            usize::MAX
        };
        for (addon, url, owner_url, owner_generation) in stream_urls.into_iter().take(limit) {
            let context = StreamResponseContext {
                request_id: request_id.clone(),
                media_type: modal_type.clone(),
                generation,
                addon,
                tracks_settings: nova_providers::provider_settings_schema(&owner_url)
                    .is_some_and(|schema| !schema.is_empty()),
                owner_url,
                owner_generation,
                settings_generation: nova_providers::plugin_settings::settings_generation(),
                cache_hit: false,
            };
            let partial_bridge = self.clone();
            let partial_context = context.clone();
            let final_bridge = self.clone();
            self.request_streams_with_prefetch_cache(
                url,
                context.owner_url.clone(),
                context.owner_generation,
                context.settings_generation,
                Arc::new(move |bytes| {
                    partial_bridge.receive_stream_response(
                        partial_context.clone(),
                        Ok(bytes),
                        false,
                    );
                }),
                move |result| {
                    let mut context = context;
                    let result = result.map(|response| {
                        context.cache_hit = response.cache_hit;
                        response.bytes
                    });
                    final_bridge.receive_stream_response(context, result, true);
                },
            );
        }
    }

    pub(in crate::app) fn refresh_stream_sources(&self) {
        let Some(app) = self.app() else { return };
        if !app.get_modal_visible()
            || !app.get_stream_selector_open()
            || app.get_player_open()
            || app.get_season_download_review()
        {
            return;
        }
        let request = {
            let mut state = self.shared.lock().unwrap();
            let Some(request) = state
                .modal_item
                .as_ref()
                .map(|modal| modal.request_id.clone())
                .filter(|id| !id.is_empty())
            else {
                return;
            };
            let busy = app.get_streams_searching()
                || (app.get_remote_target_id().is_empty() && !state.stream_pending.is_empty());
            if !state.stream_refresh_gate.claim(Instant::now(), busy) {
                return;
            }
            // A new cache epoch neither joins an old speculative request nor
            // lets its late completion overwrite a manually refreshed result.
            state.stream_prefetch.invalidate();
            request
        };
        app.set_stream_action_open(false);
        app.set_detail_kb_s(0);
        self.start_stream_search_inner(request, true);
    }

    pub(super) fn publish_stream_refresh_gate(&self) {
        let Some(app) = self.app() else { return };
        let context = profiles::capture();
        let (ready, timer) = {
            let mut state = self.shared.lock().unwrap();
            state
                .stream_refresh_gate
                .publication(Instant::now(), context.epoch)
        };
        app.set_stream_refresh_enabled(ready && !app.get_streams_searching());
        if let Some((wait, generation)) = timer {
            let bridge = self.clone();
            slint::Timer::single_shot(wait, move || {
                if profiles::is_current(&context) {
                    profiles::with_context(context, || {
                        {
                            let mut state = bridge.shared.lock().unwrap();
                            // A native timer can wake just before its deadline.
                            // Re-arm instead of leaving the button disabled.
                            if !state.stream_refresh_gate.wake(generation) {
                                return;
                            }
                        }
                        bridge.publish_stream_refresh_gate();
                    });
                }
            });
        }
    }

    /// Each provider publication is a replacement snapshot. Decode on the
    /// worker; only the event-loop closure can mutate the active picker.
    fn receive_stream_response(
        &self,
        mut context: StreamResponseContext,
        result: Result<Vec<u8>, net::FetchError>,
        complete: bool,
    ) {
        let warnings = result
            .as_ref()
            .ok()
            .map(|bytes| provider_stream_warnings(bytes, &context.owner_url))
            .unwrap_or_else(|| {
                if context.tracks_settings {
                    vec![(
                        context.addon.clone(),
                        "Provider unavailable. Try again later.".into(),
                    )]
                } else {
                    vec![]
                }
            });
        let failed = result.is_err();
        let mut ids = HashSet::new();
        let new_rows = result
            .ok()
            .and_then(|bytes| Addon::parse_streams(&bytes).ok())
            .map(|streams| {
                streams
                    .into_iter()
                    .take(80)
                    .filter_map(|stream| {
                        let id = format!(
                            "{}:{}",
                            context.generation,
                            nova_providers::stable_stream_identity(
                                &context.owner_url,
                                &context.request_id,
                                &stream
                            )
                        );
                        if !ids.insert(id.clone()) {
                            return None;
                        }
                        Some(StreamUi {
                            id,
                            choice_id: Some(stream_choice_identity(
                                &context.owner_url,
                                &context.media_type,
                                &context.request_id,
                                &stream,
                            )),
                            owner_url: context.owner_url.clone(),
                            display: stream_display(&stream),
                            card: stream_card_text(&stream),
                            source: stream_source_for_addon(
                                &stream,
                                &context.owner_url,
                                context.owner_generation,
                                context.settings_generation,
                            ),
                            addon: context.addon.clone(),
                            download: None,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let bridge = self.clone();
        let _ = crate::app::profiles::invoke_from_event_loop(move || {
            let stale = {
                let state = bridge.shared.lock().unwrap();
                !state.installed.iter().any(|addon| {
                    addon.url == context.owner_url
                        && addon.enabled
                        && addon.available
                        && addon.generation == context.owner_generation
                }) || (context.tracks_settings
                    && context.settings_generation
                        != nova_providers::plugin_settings::settings_generation())
            };
            if stale && !complete {
                return;
            }
            let rows = {
                let mut state = bridge.shared.lock().unwrap();
                if !stream_response_is_current(&state, &context.request_id, context.generation) {
                    return;
                }
                let displayed_warnings = if stale {
                    vec![(
                        context.addon.clone(),
                        "This stream selection is out of date. Reload streams.".into(),
                    )]
                } else if failed
                    && state
                        .stream_all
                        .iter()
                        .any(|row| row.owner_url == context.owner_url)
                {
                    // Valid progressive results remain usable after a late
                    // timeout; the provider is not unavailable to this picker.
                    vec![]
                } else {
                    warnings
                };
                state
                    .stream_warnings
                    .insert(context.owner_url.clone(), displayed_warnings);
                if stale {
                    context.cache_hit = false;
                    vec![]
                } else if failed {
                    // A late network failure cannot erase already validated
                    // partial results from the same unchanged operation.
                    state
                        .stream_all
                        .iter()
                        .filter(|row| row.owner_url == context.owner_url)
                        .cloned()
                        .collect()
                } else {
                    new_rows
                }
            };
            bridge.stream_addon_updated(context, rows, complete);
        });
    }
}

/// Prefetch and the visible picker must use identical ownership and alias
/// routing. Building a successor lookup does not alter the opened Detail item.
pub(in crate::app) fn stream_search_urls_for(
    state: &Shared,
    request_id: &str,
) -> Vec<(String, String, String, u64)> {
    let Some(modal) = state.modal_item.as_ref() else {
        return vec![];
    };
    stream_search_urls_for_context(&state.installed, modal, request_id)
}

/// Independent lookup context: remote searches never replace the visible Detail.
pub(in crate::app) fn stream_search_urls_for_context(
    installed: &[Installed],
    modal: &ModalItem,
    request_id: &str,
) -> Vec<(String, String, String, u64)> {
    let owner = profiles::ProfileStore::capture();
    if !profile_policy::allows_title(&owner, &modal.type_, &modal.id) {
        return vec![];
    }
    let lookup = source_stream_lookup(modal, request_id);
    let stream_ids = episode_stream_ids(modal, request_id);
    installed
        .iter()
        .filter(|a| profile_policy::allows_addon(&owner, &a.url))
        .filter_map(|a| {
            let video = modal.videos.iter().find(|v| v.id == request_id);
            let owner = video
                .and_then(|v| v.extra.get("novaSourceUrl"))
                .and_then(serde_json::Value::as_str);
            let aliases = stream_ids
                .iter()
                .filter(|id| {
                    if public_stream_id(id) {
                        return true;
                    }
                    video
                        .and_then(|v| v.extra.get("novaStreamIds"))
                        .and_then(serde_json::Value::as_array)
                        .and_then(|ids| {
                            ids.iter()
                                .position(|value| value.as_str() == Some(id.as_str()))
                        })
                        .and_then(|i| video?.extra.get("novaConnections")?.as_array()?.get(i))
                        .and_then(|c| c.get("addonId"))
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|id| id == nova_providers::addon_metadata_id(&a.url))
                })
                .cloned()
                .collect::<Vec<_>>();
            stream_endpoint_owned(
                a,
                &modal.type_,
                request_id,
                lookup.as_ref(),
                &aliases,
                owner,
            )
            .map(|url| (a.label.clone(), url, a.url.clone(), a.generation))
        })
        .collect()
}

pub(super) fn stream_response_is_current(
    state: &Shared,
    request_id: &str,
    generation: u64,
) -> bool {
    state.stream_generation == generation
        && state
            .modal_item
            .as_ref()
            .is_some_and(|modal| modal.request_id == request_id)
}

pub(crate) fn public_stream_id(id: &str) -> bool {
    if nova_providers::ExternalId::parse(id).is_some() {
        return true;
    }
    let parts = id.split(':').collect::<Vec<_>>();
    // Season zero is the standard public identity for specials. Requiring a
    // positive season makes another addon's metadata look like a private ID.
    let unsigned = |number: &str| {
        !number.is_empty()
            && number.bytes().all(|c| c.is_ascii_digit())
            && number.parse::<u32>().is_ok()
    };
    let positive = |number: &str| unsigned(number) && number.parse::<u32>().is_ok_and(|n| n > 0);
    match parts.as_slice() {
        [head, season, episode] if nova_providers::ExternalId::parse(head).is_some() => {
            unsigned(season) && positive(episode)
        }
        ["tmdb" | "mal" | "anilist", number] => positive(number),
        ["tmdb" | "mal" | "anilist", number, season, episode] => {
            positive(number) && unsigned(season) && positive(episode)
        }
        _ => false,
    }
}

#[cfg(test)]
pub(super) fn stream_endpoint(
    addon: &Installed,
    media_type: &str,
    request_id: &str,
    lookup: Option<&nova_providers::StreamLookupRequest>,
    stream_ids: &[String],
) -> Option<String> {
    stream_endpoint_owned(addon, media_type, request_id, lookup, stream_ids, None)
}

pub(super) fn stream_endpoint_owned(
    addon: &Installed,
    media_type: &str,
    request_id: &str,
    lookup: Option<&nova_providers::StreamLookupRequest>,
    stream_ids: &[String],
    owner: Option<&str>,
) -> Option<String> {
    if !addon.enabled || !addon.manifest.has_streams() {
        return None;
    }
    // Contextual resolution is declared by the provider. Its own
    // manifest restrictions continue to protect normal meta/stream routing.
    if nova_providers::supports_contextual_streams(&addon.url)
        && !nova_providers::provider_owns_id(&addon.url, request_id)
    {
        return nova_providers::stream_lookup_url(&addon.url, lookup?).ok();
    }
    let target_id = if !nova_providers::provider_owns_id(&addon.url, request_id)
        && (nova_providers::private_provider_id(request_id)
            || owner.is_some_and(|url| url != addon.url && !public_stream_id(request_id)))
    {
        // A source episode keeps its own library identity. Only the outbound
        // addon request uses a canonical episode ID confirmed by the mapper.
        stream_ids
            .iter()
            .find(|id| addon.manifest.accepts("stream", media_type, id))
            .map(String::as_str)?
    } else if addon.manifest.accepts("stream", media_type, request_id) {
        request_id
    } else {
        stream_ids
            .iter()
            .find(|id| addon.manifest.accepts("stream", media_type, id))
            .map(String::as_str)?
    };
    if !addon.manifest.accepts("stream", media_type, target_id) {
        return None;
    }
    Some(
        Addon::new(&addon.url)
            .ok()?
            .stream_url(media_type, target_id),
    )
}

pub(super) fn episode_stream_ids(modal: &ModalItem, request_id: &str) -> Vec<String> {
    modal
        .videos
        .iter()
        .find(|video| video.id == request_id)
        .map(confirmed_episode_stream_ids)
        .unwrap_or_default()
}

/// Metadata's confirmed aliases are shared by stream routing and Library
/// migration. Old inventory revisions must never become migration evidence.
pub(crate) fn confirmed_episode_stream_ids(video: &Video) -> Vec<String> {
    if video
        .extra
        .get("novaMetadataRevision")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|revision| revision != nova_providers::metadata_revision())
    {
        return Vec::new();
    }
    video
        .extra
        .get("novaStreamIds")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .take(16)
        .filter_map(serde_json::Value::as_str)
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 1024
                && !nova_providers::private_provider_id(id)
                && !id.chars().any(char::is_control)
        })
        .map(String::from)
        .collect()
}

pub(super) fn merge_episode_stream_ids(existing: &mut [Video], fresh: &[Video]) {
    let fresh = fresh
        .iter()
        .map(|video| (video.id.as_str(), video))
        .collect::<std::collections::HashMap<_, _>>();
    for video in existing.iter_mut() {
        let Some(updated) = fresh.get(video.id.as_str()) else {
            continue;
        };
        for key in [
            "novaStreamIds",
            "novaConnections",
            "novaMetadataRevision",
            "novaSourceUrl",
        ] {
            if let Some(value) = updated.extra.get(key) {
                video.extra.insert(key.into(), value.clone());
            } else {
                video.extra.remove(key);
            }
        }
    }
}

pub(super) fn source_stream_lookup(
    modal: &ModalItem,
    request_id: &str,
) -> Option<nova_providers::StreamLookupRequest> {
    if modal.type_ == "movie" && modal.id == request_id {
        return Some(nova_providers::StreamLookupRequest {
            media_id: modal.id.clone(),
            media_type: modal.type_.clone(),
            title: modal.name.clone(),
            year: (!modal.year.is_empty()).then(|| modal.year.clone()),
            season: None,
            episode: None,
            absolute_episode: None,
            season_episode_count: None,
            series_episode_count: None,
            episode_title: None,
            released: None,
        });
    }
    if modal.type_ != "series" {
        return None;
    }
    let video = modal.videos.iter().find(|video| video.id == request_id)?;
    let season = video.season.filter(|season| (1..=100).contains(season))?;
    let episode = video
        .episode
        .or(video.number)
        .filter(|number| *number > 0)?;
    // Addons disagree about season boundaries. Supply the verified metadata
    // sequence as well as the local number so sources can align split cours.
    // A missing season/episode must not silently shift every later episode.
    let mut season_numbers =
        std::collections::BTreeMap::<u32, std::collections::BTreeSet<u32>>::new();
    let mut invalid_seasons = std::collections::BTreeSet::new();
    for video in &modal.videos {
        let Some(season) = video.season.filter(|season| *season > 0) else {
            continue;
        };
        let numbers = season_numbers.entry(season).or_default();
        if let Some(number) = video.episode_number().filter(|number| *number > 0) {
            numbers.insert(number);
        } else {
            invalid_seasons.insert(season);
        }
    }
    let season_counts = season_numbers
        .iter()
        .filter_map(|(&season, numbers)| {
            let maximum = numbers.last().copied()?;
            (maximum <= 10_000
                && numbers.len() == maximum as usize
                && !invalid_seasons.contains(&season))
            .then_some((season, maximum))
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let absolute_episode = (1..season).try_fold(episode, |total, previous| {
        total.checked_add(*season_counts.get(&previous)?)
    });
    let last_season = season_numbers.keys().next_back().copied()?;
    let series_episode_count =
        if last_season <= 100 && modal.videos.iter().all(|video| video.season.is_some()) {
            (1..=last_season).try_fold(0_u32, |total, season| {
                total.checked_add(*season_counts.get(&season)?)
            })
        } else {
            None
        };
    Some(nova_providers::StreamLookupRequest {
        media_id: modal.id.clone(),
        media_type: modal.type_.clone(),
        title: modal.name.clone(),
        year: (!modal.year.is_empty()).then(|| modal.year.clone()),
        season: Some(season),
        episode: Some(episode),
        absolute_episode,
        season_episode_count: season_counts.get(&season).copied(),
        series_episode_count,
        episode_title: (!video.label().is_empty()).then(|| video.label()),
        released: video.released.clone(),
    })
}
