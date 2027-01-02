use super::*;

fn dismissal_video(id: &str, alias: &str) -> Video {
    serde_json::from_value(serde_json::json!({"id":id,"novaStreamIds":[alias],
            "novaMetadataRevision":nova_providers::metadata_revision()}))
    .unwrap()
}

fn dismissal_card(type_: &str, parent: &str, episode: &str) -> ContinueEntry {
    ContinueEntry {
        type_: type_.into(),
        series_id: parent.into(),
        episode_id: episode.into(),
        updated_at_secs: 100,
    }
}

#[test]
fn dismissal_continue_covers_proven_aliases_without_hiding_other_types_or_seasons() {
    let source = HomeEpisodeProofs::new("series", &[dismissal_video("opaque", "tt100:1:1")]);
    let alternate = HomeEpisodeProofs::new("series", &[dismissal_video("kitsu:10:1", "tt100:1:1")]);
    let entry = dismissal_card("series", "source", "opaque");
    let mut hidden = HashMap::new();
    dismiss_continue(&mut hidden, &entry, &source, 200);
    assert!(continue_is_hidden(
        &hidden,
        "series",
        "alternate",
        &alternate.aliases("series", "kitsu:10:1"),
        100
    ));
    assert!(!continue_is_hidden(
        &hidden,
        "series",
        "alternate",
        &alternate.aliases("series", "kitsu:10:1"),
        201
    ));
    assert!(!continue_is_hidden(
        &hidden,
        "series",
        "sequel",
        &["tt100:2:1".into()],
        100
    ));
    assert!(!continue_is_hidden(&hidden, "movie", "source", &[], 100));
    assert!(!continue_is_hidden(
        &hidden,
        "movie",
        &home_title_hide_key("series", "source"),
        &[],
        100
    ));
    hidden.insert(home_title_hide_key("movie", "source"), 300);
    let mut state = Shared {
        continue_hidden: hidden,
        playback: Some(PlaybackTarget {
            series_id: "source".into(),
            episode_id: "tt100:1:1".into(),
            history: Some(PlaybackHistory {
                type_: "series".into(),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(clear_home_continue_hidden(&mut state).is_some());
    assert_eq!(
        state.continue_hidden,
        HashMap::from([(home_title_hide_key("movie", "source"), 300)])
    );
    assert!(continue_is_hidden(
        &HashMap::from([("legacy".into(), 200)]),
        "series",
        "legacy",
        &[],
        100
    ));
}

#[test]
fn dismissal_new_episode_batch_covers_aliases_but_allows_future_releases() {
    let source = HomeEpisodeProofs::new(
        "series",
        &[
            dismissal_video("a1", "tt100:1:1"),
            dismissal_video("a2", "tt100:1:2"),
        ],
    );
    let other = HomeEpisodeProofs::new(
        "series",
        &[
            dismissal_video("b1", "tt100:1:1"),
            dismissal_video("b2", "tt100:1:2"),
            dismissal_video("b3", "tt100:1:3"),
        ],
    );
    let entry = dismissal_card("series", "source", "a1");
    let mut hidden = HashMap::new();
    dismiss_new_episode_batch(&mut hidden, &entry, vec!["a1".into(), "a2".into()], &source);
    assert!(new_episodes_are_hidden(
        &hidden,
        "series",
        "other",
        &["b1".into(), "b2".into()],
        &other
    ));
    assert!(!new_episodes_are_hidden(
        &hidden,
        "series",
        "other",
        &["b1".into(), "b2".into(), "b3".into()],
        &other
    ));
    assert!(!new_episodes_are_hidden(
        &hidden,
        "movie",
        "source",
        &["a1".into()],
        &HomeEpisodeProofs::new("movie", &[])
    ));
    let legacy = HashMap::from([("source".into(), vec!["a1".into()])]);
    assert!(new_episodes_are_hidden(
        &legacy,
        "series",
        "source",
        &["a1".into()],
        &source
    ));
}

#[test]
fn dismissal_rejects_stale_and_ambiguous_episode_evidence() {
    let entry = dismissal_card("series", "source", "a1");
    let mut stale = dismissal_video("a1", "tt100:1:1");
    stale.extra.insert(
        "novaMetadataRevision".into(),
        serde_json::json!(nova_providers::metadata_revision().wrapping_add(1)),
    );
    for videos in [
        vec![stale],
        vec![
            dismissal_video("a1", "tt100:1:1"),
            dismissal_video("a2", "tt100:1:1"),
        ],
    ] {
        let proofs = HomeEpisodeProofs::new("series", &videos);
        let mut hidden = HashMap::new();
        dismiss_continue(&mut hidden, &entry, &proofs, 200);
        assert!(!continue_is_hidden(
            &hidden,
            "series",
            "other",
            &["tt100:1:1".into()],
            100
        ));
    }
}

#[test]
fn home_episode_actions_resolve_the_captured_type_and_episode_after_reordering() {
    let series = dismissal_card("series", "shared", "e1");
    let movie = dismissal_card("movie", "shared", "shared");
    let mut state = Shared {
        continue_list: vec![movie.clone(), series.clone()],
        new_episodes_list: vec![series],
        ..Default::default()
    };
    assert_eq!(
        episode_home_action_entry(&state, false, "series", "shared", "e1")
            .unwrap()
            .type_,
        "series"
    );
    state.continue_list.reverse();
    assert_eq!(
        episode_home_action_entry(&state, false, "movie", "shared", "shared")
            .unwrap()
            .episode_id,
        movie.episode_id
    );
    assert!(episode_home_action_entry(&state, false, "series", "shared", "e2").is_none());
    state.progress.insert(
        progress_map_key("shared", "e1"),
        EpisodeProgress {
            watched: true,
            ..Default::default()
        },
    );
    assert!(episode_home_action_entry(&state, true, "series", "shared", "e1").is_none());
    state.continue_list.clear();
    assert!(episode_home_action_entry(&state, false, "series", "shared", "e1").is_none());
}

#[test]
fn continue_cards_collapse_only_current_confirmed_episode_aliases() {
    let native: Video = serde_json::from_value(serde_json::json!({
        "id": "native-episode",
        "novaStreamIds": ["tt100:2:1"],
        "novaMetadataRevision": nova_providers::metadata_revision()
    }))
    .unwrap();
    let card = |series: &str, episode: &str| ContinueEntry {
        series_id: series.into(),
        type_: "series".into(),
        episode_id: episode.into(),
        updated_at_secs: 1,
    };
    let native_card = card("native", "native-episode");
    let canonical = card("tt100", "tt100:2:1");
    let sequel = card("tt200", "tt200:2:1");
    let next_episode = card("tt100", "tt100:2:2");
    let cards = [&native_card, &canonical, &sequel, &next_episode];
    let identities = cards
        .iter()
        .map(|card| {
            (
                (
                    card.type_.clone(),
                    card.series_id.clone(),
                    card.episode_id.clone(),
                ),
                home_episode_identity(&card.type_, &card.episode_id, std::slice::from_ref(&native)),
            )
        })
        .collect();
    let mut seen = HashSet::new();
    assert!(retain_home_episode(&native_card, &identities, &mut seen));
    assert!(!retain_home_episode(&canonical, &identities, &mut seen));
    assert!(retain_home_episode(&sequel, &identities, &mut seen));
    assert!(retain_home_episode(&next_episode, &identities, &mut seen));
    let bridge = card("bridge", "bridge-episode");
    let kitsu = card("kitsu:42", "kitsu:42:1");
    let chain: HomeEpisodeIdentities = [
        (
            (
                canonical.type_.clone(),
                canonical.series_id.clone(),
                canonical.episode_id.clone(),
            ),
            vec!["tt100:2:1".into()],
        ),
        (
            (
                bridge.type_.clone(),
                bridge.series_id.clone(),
                bridge.episode_id.clone(),
            ),
            vec!["tt100:2:1".into(), "kitsu:42:1".into()],
        ),
        (
            (
                kitsu.type_.clone(),
                kitsu.series_id.clone(),
                kitsu.episode_id.clone(),
            ),
            vec!["kitsu:42:1".into()],
        ),
    ]
    .into();
    let mut seen = HashSet::new();
    assert!(retain_home_episode(&canonical, &chain, &mut seen));
    assert!(!retain_home_episode(&bridge, &chain, &mut seen));
    assert!(!retain_home_episode(&kitsu, &chain, &mut seen));
    assert!(home_episode_identity("movie", "tt100", &[]).is_empty());
    let mut stale = native;
    stale.extra.insert(
        "novaMetadataRevision".into(),
        serde_json::json!(nova_providers::metadata_revision().wrapping_add(1)),
    );
    assert!(home_episode_identity("series", "native-episode", &[stale]).is_empty());
}

#[test]
fn upcoming_selects_only_the_nearest_episode_of_a_caught_up_series() {
    let episodes: Vec<Video> = serde_json::from_value(serde_json::json!([
        {"id":"later", "released":"2026-10-20", "season":1, "episode":3},
        {"id":"aired", "released":"2026-10-01", "season":1, "episode":1},
        {"id":"next", "released":"2026-10-11", "season":1, "episode":2}
    ]))
    .unwrap();
    let today = days_from_civil(2026, 10, 10);
    assert_eq!(
        next_upcoming_episode("test", &episodes, |v| v.id == "aired", today)
            .map(|(i, _)| episodes[i].id.as_str()),
        Some("next")
    );
    assert!(next_upcoming_episode("test", &episodes, |_| false, today).is_none());
}

#[test]
fn upcoming_projection_keeps_full_list_index_and_typed_identity() {
    let expected = UpcomingEntry {
        series_id: "series".into(),
        type_: "series".into(),
        episode_id: "episode-2".into(),
        air_days: 20_000,
    };
    let list = vec![
        UpcomingEntry {
            episode_id: "episode-1".into(),
            air_days: 19_000,
            ..expected.clone()
        },
        expected.clone(),
    ];
    assert!(upcoming_entry_matches_at(&list, 1, &expected));
    assert!(!upcoming_entry_matches_at(&list, 0, &expected));
    let mut wrong_type = expected.clone();
    wrong_type.type_ = "movie".into();
    assert!(!upcoming_entry_matches_at(&list, 1, &wrong_type));
}

#[test]
fn home_sources_drop_disabled_and_removed_addons_but_keep_unavailable_installs() {
    let source = showcase_source("popular", "");
    let mut state = Shared::default();
    state.cache_settings.home_catalog_sources = vec![source.clone()];
    state.cache_settings.home_rows = Some(vec![nova_config::HomeRow {
        source: HomeRowSource::Addon(source.clone()),
        enabled: true,
    }]);
    state.installed = vec![Installed {
        url: source.addon_url.clone(),
        label: "Fixture".into(),
        enabled: true,
        configure_ok: None,
        available: false,
        generation: 1,
        manifest: serde_json::from_value(
            serde_json::json!({"id":"fixture","name":"Fixture","version":"1"}),
        )
        .unwrap(),
    }];
    assert_eq!(home_showcase_sources(&state), vec![source.clone()]);
    assert_eq!(home_catalog_row_sources(&state), vec![source]);
    state.installed[0].enabled = false;
    assert!(home_showcase_sources(&state).is_empty());
    assert!(home_catalog_row_sources(&state).is_empty());
    state.installed.clear();
    assert!(home_showcase_sources(&state).is_empty());
    assert!(home_catalog_row_sources(&state).is_empty());
}

#[test]
fn home_card_artwork_respects_episode_availability_and_spoiler_preference() {
    let mut episode = Video {
        thumbnail: Some(" https://example.invalid/episode.jpg ".into()),
        ..Default::default()
    };
    let poster = "https://example.invalid/poster.jpg";
    assert_eq!(
        home_card_art_url(poster, Some(&episode), true),
        "https://example.invalid/episode.jpg"
    );
    assert_eq!(home_card_art_url(poster, Some(&episode), false), poster);
    assert_eq!(home_card_art_url(poster, None, true), poster);
    // Landscape cards fall back to the backdrop, never over a thumbnail.
    let backdrop = "https://example.invalid/backdrop.jpg";
    assert_eq!(
        home_wide_art_url(poster, backdrop, Some(&episode), true, true),
        "https://example.invalid/episode.jpg"
    );
    assert_eq!(
        home_wide_art_url(poster, backdrop, Some(&episode), false, true),
        backdrop
    );
    assert_eq!(
        home_wide_art_url(poster, backdrop, Some(&episode), false, false),
        poster
    );
    assert_eq!(home_wide_art_url(poster, " ", None, false, true), poster);
    episode.thumbnail = Some("  ".into());
    assert_eq!(home_card_art_url(poster, Some(&episode), true), poster);
    episode.thumbnail = None;
    assert_eq!(home_card_art_url(poster, Some(&episode), true), poster);
}

#[test]
fn home_card_keeps_cached_poster_until_episode_artwork_arrives() {
    use nova_media::cache::decoded_cache_insert;
    let primary = "https://example.invalid/home-card-cache-episode.jpg";
    let fallback = "https://example.invalid/home-card-cache-poster.jpg";
    decoded_cache_insert(
        &image_cache_key(fallback, ImageUse::Fixed(Some(DISPLAY_POSTER_SIDE))),
        SharedPixelBuffer::<Rgba8Pixel>::new(3, 2),
    );
    let (image, loaded) = home_card_image(primary, fallback);
    assert!(loaded);
    assert_eq!(image.size().width, 3);
    decoded_cache_insert(
        &image_cache_key(primary, ImageUse::Fixed(Some(DISPLAY_POSTER_SIDE))),
        SharedPixelBuffer::<Rgba8Pixel>::new(4, 2),
    );
    let (image, loaded) = home_card_image(primary, fallback);
    assert!(loaded);
    assert_eq!(image.size().width, 4);
}

#[test]
fn home_remaining_time_requires_known_playback_and_rounds_up() {
    text::with_language(nova_config::Language::English, || {
        assert_eq!(continue_remaining(None), "");
        let mut record = EpisodeProgress {
            position_secs: 120.0,
            duration_secs: 241.0,
            ..Default::default()
        };
        assert_eq!(continue_remaining(Some(&record)), "3 min left");
        record.duration_secs = 121.0;
        assert_eq!(continue_remaining(Some(&record)), "1 min left");
        for duration in [0.0, 110.0, f64::NAN, f64::INFINITY] {
            record.duration_secs = duration;
            assert_eq!(continue_remaining(Some(&record)), "");
        }
        record.duration_secs = 240.0;
        record.position_secs = 0.0;
        assert_eq!(continue_remaining(Some(&record)), "");
        record.watched = true;
        assert_eq!(continue_remaining(Some(&record)), "Completed");
    });
    text::with_language(nova_config::Language::Croatian, || {
        assert_eq!(
            continue_remaining(Some(&EpisodeProgress {
                position_secs: 120.0,
                duration_secs: 241.0,
                ..Default::default()
            })),
            "još 3 min"
        );
    });
}

fn showcase_source(catalog: &str, genre: &str) -> HomeCatalogSource {
    HomeCatalogSource {
        addon_url: "https://example.invalid/home-addon".into(),
        type_: "series".into(),
        catalog_id: catalog.into(),
        genre: genre.into(),
    }
}

fn showcase_preview(id: &str) -> MetaPreview {
    MetaPreview {
        id: id.into(),
        type_: "series".into(),
        name: id.into(),
        ..Default::default()
    }
}

#[test]
fn featured_private_identity_keeps_catalog_ownership_on_refresh() {
    let mut first = showcase_preview("private-show");
    first
        .extra
        .insert("novaSourceUrl".into(), "https://first.example".into());
    let mut second = first.clone();
    second
        .extra
        .insert("novaSourceUrl".into(), "https://second.example".into());
    assert!(!home_showcase_same_identity(&first, &second));
    let state = Shared {
        home_showcase: vec![first.clone()],
        ..Default::default()
    };
    let refresh = vec![second.clone(), first.clone(), showcase_preview("next")];
    assert_eq!(home_showcase_refreshed_index(&state, &refresh, 1), 2);
    merge_home_showcase_preview(&mut first, &second);
    assert_eq!(first.extra["novaSourceUrl"], "https://first.example");
    first.id = "tt1234567".into();
    second.id.clone_from(&first.id);
    assert!(home_showcase_same_identity(&first, &second));
}

#[test]
fn featured_sparse_refresh_preserves_enrichment_and_accepts_new_artwork() {
    let source = showcase_source("popular", "");
    let selected = std::slice::from_ref(&source);
    let mut cached = HomeShowcaseCache::default();
    let mut native = showcase_preview("vendor:show");
    native.poster = Some("https://images.example/native.jpg".into());
    cached.update(selected, vec![(source.clone(), Some(vec![native.clone()]))]);
    let mut detailed = native.clone();
    detailed.background = Some("https://images.example/backdrop.jpg".into());
    detailed.description = Some("Detail synopsis".into());
    detailed.release_info = Some(serde_json::json!(2025));
    detailed.runtime = Some("24 min".into());
    let requested = cached.previews(selected)[0].clone();
    cached.enrich(&requested, &detailed);
    native.poster = Some("https://images.example/new-poster.jpg".into());
    native.background = Some("  ".into());
    native.description = Some(String::new());
    cached.update(selected, vec![(source.clone(), Some(vec![native]))]);
    let previews = cached.previews(selected);
    assert_eq!(
        previews[0].poster.as_deref(),
        Some("https://images.example/new-poster.jpg")
    );
    assert_eq!(previews[0].background, detailed.background);
    assert_eq!(previews[0].description, detailed.description);
    assert_eq!(previews[0].release_info, detailed.release_info);
    assert_eq!(previews[0].runtime, detailed.runtime);
    let restarted: HomeShowcaseCache =
        serde_json::from_str(&serde_json::to_string(&cached).unwrap()).unwrap();
    assert_eq!(
        restarted.previews(selected)[0].background,
        detailed.background
    );
    assert_eq!(previews[0].extra["novaSourceUrl"], source.addon_url);
}

#[test]
fn featured_artwork_reacquires_after_eviction_and_retries_failures() {
    let mut preview = showcase_preview("any-provider:show");
    preview.poster = Some("https://images.example/fallback.jpg".into());
    preview.background = Some("  ".into());
    assert_eq!(
        home_showcase_art_urls(&preview),
        ["https://images.example/fallback.jpg"]
    );
    let mut artwork = HomeShowcaseArtwork::default();
    let now = std::time::Instant::now();
    let (request, candidate, ready) = artwork.request(&preview, now);
    assert_eq!(
        request.as_deref(),
        Some("https://images.example/fallback.jpg")
    );
    assert!(candidate.is_none());
    assert!(!ready);
    assert!(
        artwork.request(&preview, now).0.is_none(),
        "in-flight downloads are not duplicated"
    );
    artwork.loading_url = None;
    // A remembered URL is only a key. If the shared LRU no longer has its
    // pixels, a later visit queues the image again.
    artwork.backdrop_url = preview.poster.clone().unwrap();
    assert_eq!(artwork.request(&preview, now).0, preview.poster);
    artwork.loading_url = None;
    artwork
        .failed_urls
        .insert(preview.poster.clone().unwrap(), now);
    let (request, candidate, ready) = artwork.request(&preview, now + Duration::from_secs(1));
    assert!(candidate.is_none());
    assert!(
        request.is_none() && ready,
        "cooldowns do not stall rotation"
    );
    assert_eq!(
        artwork.request(&preview, now + HOME_SHOWCASE_RETRY_DELAY).0,
        preview.poster
    );

    let mut unavailable = HomeShowcaseArtwork::default();
    unavailable
        .failed_urls
        .insert(preview.background.clone().unwrap(), now);
    unavailable
        .failed_urls
        .insert(preview.poster.clone().unwrap(), now);
    assert!(unavailable.request(&preview, now).0.is_none());
    assert_eq!(
        unavailable
            .request(&preview, now + HOME_SHOWCASE_RETRY_DELAY)
            .0,
        preview.poster,
        "whitespace-only background URLs are ignored in favor of the poster"
    );
    preview.poster.clone_from(&preview.background);
    assert!(home_showcase_art_urls(&preview).is_empty());
}

#[test]
fn featured_candidate_survives_cache_eviction_until_slint_publish() {
    let mut preview = showcase_preview("evicted-candidate");
    preview.background = Some("https://images.example/evicted-candidate.jpg".into());
    let pixels = SharedPixelBuffer::<Rgba8Pixel>::new(7, 4);
    let mut cache_entry = Some(pixels);
    let mut artwork = HomeShowcaseArtwork::default();
    let (fetch, candidate, ready) =
        artwork.request_with(&preview, std::time::Instant::now(), |_| {
            let acquired = cache_entry.clone();
            cache_entry = None; // Simulate LRU eviction before publish.
            acquired
        });
    assert!(fetch.is_none() && ready);
    assert!(cache_entry.is_none());
    let published = home_showcase_backdrop_image(candidate, false, Image::default());
    assert_eq!((published.size().width, published.size().height), (7, 4));
}

#[test]
fn same_slide_failure_keeps_current_backdrop_until_a_replacement_is_ready() {
    let current = Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::new(9, 5));
    let retained = home_showcase_backdrop_image(None, true, current.clone());
    assert_eq!((retained.size().width, retained.size().height), (9, 5));
    let next_slide = home_showcase_backdrop_image(None, false, current);
    assert_eq!((next_slide.size().width, next_slide.size().height), (0, 0));
}

#[test]
fn featured_metadata_uses_catalog_ownership_and_manifest_restrictions() {
    fn installed(url: &str, prefix: &str) -> Installed {
        Installed {
                url: url.into(), label: url.into(), enabled: true, available: true,
                configure_ok: None, generation: 1,
                manifest: serde_json::from_value(serde_json::json!({
                    "id":url, "name":"Provider", "version":"1", "types":["series"],
                    "resources":["meta"], "idPrefixes": if prefix.is_empty() { vec![] } else { vec![prefix] }
                })).unwrap(),
            }
    }
    let owner = "https://owner.example";
    let mut state = Shared {
        installed: vec![
            installed("https://wildcard.example", ""),
            installed(owner, ""),
        ],
        ..Default::default()
    };
    let mut preview = showcase_preview("opaque:123");
    preview
        .extra
        .insert("novaSourceUrl".into(), serde_json::json!(owner));
    let urls = home_showcase_meta_urls(&state, &preview);
    assert_eq!(
        urls,
        [Addon::new(owner).unwrap().meta_url("series", &preview.id)]
    );
    preview.id = "tt123".into();
    assert_eq!(home_showcase_meta_urls(&state, &preview).len(), 2);
    assert!(home_showcase_meta_urls(&state, &preview)[0].starts_with(owner));
    state.installed[1].available = false;
    assert_eq!(home_showcase_meta_urls(&state, &preview).len(), 1);
    state.installed[0].enabled = false;
    assert!(home_showcase_meta_urls(&state, &preview).is_empty());
}

#[test]
fn featured_catalog_errors_are_distinct_from_successful_empty_catalogs() {
    for bytes in [
        br#"{}"#.as_slice(),
        br#"{"error":"upstream unavailable"}"#,
        br#"{"metas":null}"#,
        br#"{"metas":"invalid"}"#,
    ] {
        assert!(parse_home_showcase_catalog(bytes, "series").is_none());
    }
    assert!(
        parse_home_showcase_catalog(br#"{"metas":[]}"#, "series")
            .unwrap()
            .is_empty()
    );
    let previews = parse_home_showcase_catalog(
        br#"{"metas":[{"id":"tt1", "type":"", "name":"Title"}]}"#,
        "series",
    )
    .unwrap();
    assert_eq!(previews[0].type_, "series");
}

#[test]
fn featured_cache_round_trips_full_selections_and_keeps_failed_catalogs() {
    let first = showcase_source("popular", "Action");
    let second = showcase_source("latest", "Comedy");
    let selected = vec![first.clone(), second.clone()];
    let mut cached = HomeShowcaseCache::default();
    let mut preview = showcase_preview("cached-a");
    preview.background = Some("https://images.example/a.jpg".into());
    preview.description = Some("Cached description".into());
    preview.runtime = Some("24 min".into());
    cached.update(
        &selected,
        vec![
            (first.clone(), Some(vec![preview])),
            (second.clone(), Some(vec![showcase_preview("cached-b")])),
        ],
    );
    let mut cached: HomeShowcaseCache =
        serde_json::from_str(&serde_json::to_string(&cached).unwrap()).unwrap();
    let before = cached.previews(&selected);
    assert_eq!(before[0].description.as_deref(), Some("Cached description"));
    assert_eq!(before[0].runtime.as_deref(), Some("24 min"));
    assert_eq!(
        before[0].background.as_deref(),
        Some("https://images.example/a.jpg")
    );
    cached.update(
        &selected,
        vec![
            (first.clone(), None),
            (second.clone(), Some(vec![showcase_preview("fresh-b")])),
        ],
    );
    assert_eq!(
        cached
            .previews(&selected)
            .iter()
            .map(|preview| preview.id.as_str())
            .collect::<Vec<_>>(),
        vec!["cached-a", "fresh-b"]
    );
    assert_eq!(
        cached.previews(&[second.clone(), first.clone()])[0].id,
        "fresh-b"
    );
    assert!(
        cached
            .previews(&[showcase_source("popular", "Comedy")])
            .is_empty()
    );
    let mut other_type = first.clone();
    other_type.type_ = "movie".into();
    assert!(cached.previews(&[other_type]).is_empty());
    let mut other_addon = first.clone();
    other_addon.addon_url = "https://other.example".into();
    assert!(cached.previews(&[other_addon]).is_empty());
    cached.update(
        std::slice::from_ref(&second),
        vec![(second.clone(), Some(Vec::new()))],
    );
    assert!(cached.previews(&selected).is_empty());
    assert_eq!(cached.catalogs.len(), 1, "removed selections are pruned");
}

#[test]
fn featured_cache_keeps_enough_bounded_candidates_for_overlapping_catalogs() {
    let first = showcase_source("popular", "");
    let second = showcase_source("latest", "");
    let selected = vec![first.clone(), second.clone()];
    let mut cached = HomeShowcaseCache::default();
    let page = (0..HOME_RAW_CANDIDATES_PER_CATALOG + 20)
        .map(|index| showcase_preview(&format!("title-{index}")))
        .collect::<Vec<_>>();
    cached.update(
        &selected,
        vec![(first, Some(page.clone())), (second, Some(page))],
    );
    assert!(
        cached
            .catalogs
            .iter()
            .all(|catalog| catalog.previews.len() == HOME_RAW_CANDIDATES_PER_CATALOG)
    );
    let previews = cached.previews(&selected);
    assert_eq!(previews.len(), 10);
    assert_eq!(previews[5].id, "title-5");
    assert_eq!(previews[9].id, "title-9");
}

#[test]
fn featured_list_reacquires_shared_artwork_by_url_and_anchors_navigation_by_identity() {
    let mut old = showcase_preview("old");
    old.background = Some("https://images.example/old.jpg".into());
    let mut state = Shared {
        home_showcase: vec![old.clone(), showcase_preview("other")],
        home_showcase_displayed: Some(old.clone()),
        home_showcase_list_generation: 7,
        home_showcase_artwork: HashMap::from([(
            0,
            HomeShowcaseArtwork {
                backdrop_url: "https://images.example/old.jpg".into(),
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    let fresh = vec![showcase_preview("new"), old, showcase_preview("next")];
    assert_eq!(home_showcase_refreshed_index(&state, &fresh, 1), 2);
    assert_eq!(home_showcase_refreshed_index(&state, &fresh, -1), 0);
    replace_home_showcase_list(&mut state, fresh, 2);
    assert_eq!(state.home_showcase_list_generation, 8);
    assert_eq!(state.home_showcase_artwork[&1].backdrop_url, "");
    let reentered = state.home_showcase[1].clone();
    let (request, _pixels, ready) = state
        .home_showcase_artwork
        .get_mut(&1)
        .unwrap()
        .request(&reentered, std::time::Instant::now());
    assert_eq!(request.as_deref(), Some("https://images.example/old.jpg"));
    assert!(!ready);
    assert_eq!(
        state.home_showcase_displayed.as_ref().unwrap().id,
        "old",
        "actions retain the visible preview until new artwork commits"
    );
    assert!(state.home_showcase_artwork.contains_key(&0));
    assert_eq!(state.home_showcase_artwork[&0].backdrop_url, "");
    assert_eq!(home_showcase_refreshed_index(&state, &[], 1), 0);
}

#[test]
fn featured_logo_pending_and_current_pixels_survive_cache_eviction() {
    const TEST_DIR: &str = "NOVA_HOME_LOGO_OWNERSHIP_TEST_DIR";
    let Some(root) = std::env::var_os(TEST_DIR) else {
        let root = std::env::temp_dir().join(format!(
            "nova-home-logo-test-{}-{}",
            std::process::id(),
            nova_config::now_ms()
        ));
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .env(TEST_DIR, &root)
            .args([
                "--exact",
                "app::home::tests::featured_logo_pending_and_current_pixels_survive_cache_eviction",
                "--nocapture",
            ])
            .output()
            .unwrap();
        fs::remove_dir_all(root).unwrap();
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
    app.window().set_size(slint::PhysicalSize::new(360, 800));
    app.window().show().unwrap();
    let player = crate::player::Player::setup(&app);
    let downloads = DownloadCoordinator::new(root.join("downloads"));
    #[cfg(feature = "desktop")]
    let bridge = {
        Bridge::new(
            app.as_weak(),
            Arc::new(AtomicU64::new(0)),
            player,
            downloads,
        )
    };
    #[cfg(not(feature = "desktop"))]
    let bridge = Bridge::new(
        app.as_weak(),
        Arc::new(AtomicU64::new(0)),
        player,
        downloads,
    );
    let mut preview = showcase_preview("logo-title");
    preview.logo = Some("https://images.example/logo-owned-by-visible-slide.png".into());
    let generation = 7;
    {
        let mut state = bridge.shared.lock().unwrap();
        state.home_showcase = vec![preview.clone()];
        state.home_showcase_list_generation = generation;
        state.home_showcase_pending_index = Some(0);
        state
            .home_showcase_artwork
            .insert(0, HomeShowcaseArtwork::default());
    }
    let mut logo = SharedPixelBuffer::<Rgba8Pixel>::new(3, 2);
    logo.make_mut_bytes().fill(255);
    logo.make_mut_bytes()[3] = 0;
    decoded_cache_insert(
        &image_cache_key(preview.logo.as_ref().unwrap(), ImageUse::Fixed(None)),
        logo,
    );
    bridge.ensure_home_showcase_logo(0, generation);
    assert_eq!(app.get_home_pending_logo().size().width, 3);
    assert_eq!(
        app.get_home_featured_logo().size().width,
        0,
        "pending title must not paint onto the previous slide"
    );
    let identity = app.get_home_pending_logo_identity();
    decoded_cache_clear();
    bridge.commit_home_showcase_index(0, generation, Some(SharedPixelBuffer::new(1, 1)));
    assert_eq!(app.get_home_featured_title(), "logo-title");
    assert_eq!(app.get_home_featured_logo().size().width, 3);
    assert_eq!(app.get_home_featured_logo_identity(), identity);
    assert_eq!(app.get_home_pending_logo().size().width, 0);
    assert!(app.get_home_pending_logo_identity().is_empty());
    bridge.ensure_home_showcase_logo(0, generation);
    assert!(
        !bridge.shared.lock().unwrap().home_showcase_artwork[&0].logo_loading,
        "matching UI-owned logo must prevent a duplicate fetch"
    );
    assert_eq!(app.get_home_featured_logo().size().width, 3);
    // A same-slide metadata/backdrop commit must retain the live logo too.
    bridge.shared.lock().unwrap().home_showcase_pending_index = Some(0);
    bridge.commit_home_showcase_index(0, generation, Some(SharedPixelBuffer::new(2, 2)));
    assert_eq!(app.get_home_featured_logo().size().width, 3);
    app.set_home_pending_logo(app.get_home_featured_logo());
    app.set_home_pending_logo_identity(identity.clone());
    bridge.shared.lock().unwrap().home_showcase_pending_index = Some(1);
    bridge.invalidate_home_pending_logo();
    assert_eq!(
        app.get_home_pending_logo().size().width,
        0,
        "target changes release parked pixels"
    );
    bridge.shared.lock().unwrap().home_showcase_pending_index = Some(0);
    app.set_home_pending_logo(app.get_home_featured_logo());
    app.set_home_pending_logo_identity(identity);
    let mut settings = active_cache_settings();
    settings.enabled = true;
    settings.quality = if settings.quality == 80 { 81 } else { 80 };
    set_cache_settings(settings);
    bridge.invalidate_home_pending_logo();
    assert_eq!(
        app.get_home_pending_logo().size().width,
        0,
        "recipe/revision changes release parked pixels"
    );
    assert!(app.get_home_pending_logo_identity().is_empty());

    // A fallback selected because the preferred background failed must
    // stop after direct delivery, even when no decoded image can reside
    // in the LRU. Its unchanged preference is not a metadata upgrade.
    let fallback = "https://images.example/failed-background-fallback.jpg";
    let preferred = "https://images.example/failed-preferred-background.jpg";
    decoded_cache_clear();
    set_decoded_cache_budget(0);
    {
        let mut state = bridge.shared.lock().unwrap();
        let mut preview = showcase_preview("fallback-title");
        preview.background = Some(preferred.into());
        preview.poster = Some(fallback.into());
        state.home_showcase = vec![preview];
        state.home_showcase_pending_index = Some(0);
        let artwork = state.home_showcase_artwork.get_mut(&0).unwrap();
        artwork.loading_url = Some(fallback.into());
        artwork
            .failed_urls
            .insert(preferred.into(), std::time::Instant::now());
    }
    bridge.finish_home_showcase_artwork_request(
        HomeBackdropRequest {
            index: 0,
            generation,
            image_revision: image_settings_revision(),
            url: fallback.into(),
            preferred_url: preferred.into(),
        },
        Some(SharedPixelBuffer::new(4, 2)),
    );
    assert_eq!(app.get_home_featured_backdrop().size().width, 4);
    assert!(
        bridge.shared.lock().unwrap().home_showcase_artwork[&0]
            .loading_url
            .is_none()
    );
    assert!(
        bridge
            .shared
            .lock()
            .unwrap()
            .home_showcase_pending_index
            .is_none()
    );
}

#[test]
fn featured_cache_restores_before_network_and_refresh_waits_for_navigation() {
    // Isolate the process-wide Slint platform and KV store from other
    // app tests. Every live request is disabled in this fixture.
    const TEST_DIR: &str = "NOVA_HOME_SHOWCASE_CACHE_TEST_DIR";
    let Some(root) = std::env::var_os(TEST_DIR) else {
        let root = std::env::temp_dir().join(format!(
            "nova-home-cache-test-{}-{}",
            std::process::id(),
            nova_config::now_ms()
        ));
        let output = std::process::Command::new(std::env::current_exe().unwrap()).env(TEST_DIR, &root)
                .args(["--exact", "app::home::tests::featured_cache_restores_before_network_and_refresh_waits_for_navigation", "--nocapture"])
                .output().unwrap();
        fs::remove_dir_all(root).unwrap();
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
    app.window().set_size(slint::PhysicalSize::new(360, 800));
    app.window().show().unwrap();
    app.set_show_home(true);
    let player = crate::player::Player::setup(&app);
    let downloads = DownloadCoordinator::new(root.join("downloads"));
    #[cfg(feature = "desktop")]
    let bridge = {
        Bridge::new(
            app.as_weak(),
            Arc::new(AtomicU64::new(0)),
            player,
            downloads,
        )
    };
    #[cfg(not(feature = "desktop"))]
    let bridge = Bridge::new(
        app.as_weak(),
        Arc::new(AtomicU64::new(0)),
        player,
        downloads,
    );
    let source = showcase_source("popular", "Action");
    {
        let mut state = bridge.shared.lock().unwrap();
        state.cache_settings.home_catalog_sources = vec![source.clone(), source.clone()];
        state.installed = vec![Installed {
                url:source.addon_url.clone(), label:"Catalog".into(), enabled:true,
                configure_ok:None, available:false, generation:1,
                manifest:serde_json::from_value(serde_json::json!({"id":"home-fixture", "name":"Fixture", "version":"1", "types":["series"], "resources":["catalog"], "catalogs":[{"type":"series", "id":"popular", "name":"Popular"}]})).unwrap()
            }];
        assert_eq!(home_showcase_sources(&state), vec![source.clone()]);
    }
    let mut cached = HomeShowcaseCache::default();
    let mut cached_first = showcase_preview("cached-a");
    cached_first.release_info = Some(serde_json::json!(2016));
    cached_first
        .extra
        .insert("tagline".into(), serde_json::json!("Cached tagline"));
    cached.update(
        std::slice::from_ref(&source),
        vec![(
            source.clone(),
            Some(vec![cached_first, showcase_preview("cached-b")]),
        )],
    );
    write_json(HOME_SHOWCASE_CACHE_KEY, &cached);
    write_json(HOME_CATALOG_ROWS_CACHE_KEY, &cached);

    // Startup restores cached addon manifests before Home preferences.
    // That bulk restore must not prune catalogs using temporary defaults.
    let saved_settings = {
        let mut state = bridge.shared.lock().unwrap();
        state.loading_addons = true;
        std::mem::take(&mut state.cache_settings)
    };
    write_cached_manifest_for(
        &source.addon_url,
        &serde_json::from_value(
            serde_json::json!({"id":"home-fixture", "name":"Fixture", "version":"1"}),
        )
        .unwrap(),
    );
    bridge.install_persisted(&source.addon_url, true, Some(false), None);
    assert_eq!(
        read_json::<HomeShowcaseCache>(HOME_SHOWCASE_CACHE_KEY)
            .unwrap()
            .catalogs
            .len(),
        1,
        "bulk addon restore must preserve cached Home catalogs"
    );
    assert_eq!(
        read_json::<HomeShowcaseCache>(HOME_CATALOG_ROWS_CACHE_KEY)
            .unwrap()
            .catalogs
            .len(),
        1,
        "bulk addon restore must also preserve cached poster rails"
    );
    {
        let mut state = bridge.shared.lock().unwrap();
        state.loading_addons = false;
        state.cache_settings = saved_settings;
        state.installed[0].available = false;
    }
    bridge.refresh_home_showcase();
    // Cache decoding now happens off-thread. Drain queued UI deliveries
    // without advancing the virtual paging/animation clock used below.
    fn await_cache(app: slint::Weak<AppWindow>, deadline: std::time::Instant) {
        assert!(
            std::time::Instant::now() < deadline,
            "cached Home showcase did not arrive"
        );
        if app.upgrade().unwrap().get_home_featured_count() == 2 {
            slint::quit_event_loop().unwrap();
        } else {
            slint::invoke_from_event_loop(move || await_cache(app, deadline)).unwrap();
        }
    }
    let weak = app.as_weak();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    slint::invoke_from_event_loop(move || await_cache(weak, deadline)).unwrap();
    slint::run_event_loop().unwrap();
    assert_eq!(app.get_home_featured_title(), "cached-a");
    assert_eq!(app.get_home_featured_release_info(), "2016");
    assert_eq!(app.get_home_featured_tagline(), "Cached tagline");
    assert_eq!(app.get_home_featured_count(), 2);
    let revision = app.get_home_featured_revision();
    let generation = bridge.home_showcase_gen.load(Ordering::Relaxed);
    let old_art_generation = bridge.shared.lock().unwrap().home_showcase_list_generation;
    let fresh = vec![
        showcase_preview("fresh-c"),
        showcase_preview("cached-a"),
        showcase_preview("fresh-b"),
    ];
    bridge.finish_home_showcase_refresh(
        generation,
        vec![source.clone()],
        vec![(source.clone(), Some(fresh))],
    );
    assert_eq!(app.get_home_featured_title(), "cached-a");
    assert_eq!(app.get_home_featured_count(), 2);
    assert_eq!(
        app.get_home_featured_revision(),
        revision,
        "network completion must not trigger a crossfade"
    );
    assert!(app.get_home_featured_refresh_pending());
    let persisted = read_json::<HomeShowcaseCache>(HOME_SHOWCASE_CACHE_KEY).unwrap();
    assert_eq!(
        persisted.previews(std::slice::from_ref(&source))[0].id,
        "fresh-c"
    );
    let beside = home_showcase_peek_titles(&bridge.shared.lock().unwrap())
        .unwrap()
        .map(|(index, preview)| (index, preview.id));
    assert_eq!(
        beside,
        [(2, "fresh-b".into()), (0, "fresh-c".into())],
        "a drag shows the titles the next step leads to, not the old list's"
    );
    bridge.home_showcase_step(1);
    assert_eq!(app.get_home_featured_title(), "fresh-b");
    assert_eq!(app.get_home_featured_release_info(), "");
    assert_eq!(app.get_home_featured_tagline(), "");
    assert_eq!(app.get_home_featured_index(), 2);
    assert_eq!(app.get_home_featured_count(), 3);
    assert!(!app.get_home_featured_refresh_pending());
    bridge.finish_home_showcase_artwork(
        0,
        old_art_generation,
        image_settings_revision(),
        String::new(),
        None,
    );
    assert_eq!(
        app.get_home_featured_title(),
        "fresh-b",
        "old artwork must not select an index from the replacement list"
    );
    bridge.finish_home_showcase_refresh(
        generation.wrapping_sub(1),
        vec![source.clone()],
        vec![(source.clone(), Some(vec![showcase_preview("stale")]))],
    );
    assert!(
        !app.get_home_featured_refresh_pending(),
        "stale refreshes cannot replace the cache or list"
    );
    bridge.finish_home_showcase_refresh(
        generation,
        vec![source.clone()],
        vec![(source.clone(), None)],
    );
    assert!(
        !app.get_home_featured_refresh_pending(),
        "failed requests retain the successful cache"
    );

    // A single cached title has no regular paging timer, so a pending
    // refresh enables one deferred rotation boundary without changing it.
    bridge.install_home_showcase(vec![showcase_preview("single")]);
    let callback = bridge.clone();
    app.on_home_featured_step(move |delta| callback.home_showcase_step(delta));
    i_slint_backend_testing::mock_elapsed_time(Duration::ZERO);
    bridge.finish_home_showcase_refresh(
        generation,
        vec![source.clone()],
        vec![(
            source.clone(),
            Some(vec![
                showcase_preview("single"),
                showcase_preview("after-single"),
            ]),
        )],
    );
    i_slint_backend_testing::mock_elapsed_time(Duration::ZERO);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(8));
    assert_eq!(app.get_home_featured_title(), "single");
    assert_eq!(app.get_home_featured_count(), 1);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(1));
    assert_eq!(app.get_home_featured_title(), "after-single");
    assert_eq!(app.get_home_featured_count(), 2);

    // Changed addon availability retries live fetching without blanking
    // the current slide; disabled addons do not restore stale selections.
    bridge.invalidate_home_showcase();
    bridge.ensure_home_showcase_loaded();
    assert_eq!(app.get_home_featured_title(), "after-single");
    bridge.shared.lock().unwrap().installed[0].enabled = false;
    bridge.invalidate_home_showcase();
    bridge.ensure_home_showcase_loaded();
    assert_eq!(app.get_home_featured_count(), 0);
    bridge.shared.lock().unwrap().installed[0].enabled = true;
    bridge.invalidate_home_showcase();
    bridge.ensure_home_showcase_loaded();
    let weak = app.as_weak();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    slint::invoke_from_event_loop(move || await_cache(weak, deadline)).unwrap();
    slint::run_event_loop().unwrap();
    assert_eq!(
        app.get_home_featured_title(),
        "single",
        "restoration rereads the latest persisted cache"
    );
    assert_eq!(app.get_home_featured_count(), 2);

    // While replacement art is pending, Details must still open the
    // displayed title, not whatever now occupies its numeric list index.
    {
        let mut state = bridge.shared.lock().unwrap();
        replace_home_showcase_list(&mut state, vec![showcase_preview("different")], 0);
    }
    bridge.home_showcase_picked();
    assert_eq!(
        bridge
            .shared
            .lock()
            .unwrap()
            .modal_item
            .as_ref()
            .unwrap()
            .id,
        "single"
    );

    // Any poster-only catalog paints immediately without enrichment. A
    // successful detail later upgrades the visible slide, survives sparse
    // catalog refreshes, and rejects stale artwork/metadata completions.
    fn featured_image_size(app: &AppWindow) -> (u32, u32) {
        let size = app.get_home_featured_backdrop().size();
        (size.width, size.height)
    }
    let mut native = showcase_preview("poster-only:one");
    native
        .extra
        .insert("novaSourceUrl".into(), serde_json::json!(source.addon_url));
    native.poster = Some("https://images.example/home-native-fixture.jpg".into());
    decoded_cache_insert(
        &image_cache_key(native.poster.as_ref().unwrap(), effects::screen_backdrop()),
        SharedPixelBuffer::new(2, 2),
    );
    let mut cached = HomeShowcaseCache::default();
    cached.update(
        std::slice::from_ref(&source),
        vec![(source.clone(), Some(vec![native.clone()]))],
    );
    write_json(HOME_SHOWCASE_CACHE_KEY, &cached);
    bridge.install_home_showcase(cached.previews(std::slice::from_ref(&source)));
    assert_eq!(featured_image_size(&app), (2, 2));
    let current_generation = bridge.shared.lock().unwrap().home_showcase_list_generation;
    let mut detail = MetaItem {
        preview: native.clone(),
        ..Default::default()
    };
    detail.preview.background = Some("https://images.example/home-detail-fixture.jpg".into());
    detail.preview.description = Some("Fetched through the shared detail pipeline".into());
    decoded_cache_insert(
        &image_cache_key(
            detail.preview.background.as_ref().unwrap(),
            effects::screen_backdrop(),
        ),
        SharedPixelBuffer::new(3, 2),
    );
    bridge.finish_home_showcase_metadata(
        0,
        current_generation,
        nova_providers::metadata_revision(),
        native.clone(),
        VecDeque::new(),
        Some(detail.clone()),
    );
    assert_eq!(featured_image_size(&app), (3, 2));
    assert_eq!(
        app.get_home_featured_description(),
        detail.preview.description.clone().unwrap()
    );
    bridge.finish_home_showcase_artwork(
        0,
        current_generation,
        image_settings_revision(),
        native.poster.clone().unwrap(),
        None,
    );
    assert_eq!(
        featured_image_size(&app),
        (3, 2),
        "obsolete URL completions cannot clear an upgraded image"
    );
    let cached = read_json::<HomeShowcaseCache>(HOME_SHOWCASE_CACHE_KEY).unwrap();
    assert_eq!(
        cached.previews(std::slice::from_ref(&source))[0].background,
        detail.preview.background
    );
    // The shared header is saved on a worker.
    let started = std::time::Instant::now();
    let header = loop {
        if let Some(header) = read_meta_header_for("series", &native.id) {
            break header;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the featured header was not saved"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(
        header.background_url,
        detail.preview.background.clone().unwrap()
    );
    let mut replacement = MetaItem {
        preview: native.clone(),
        ..Default::default()
    };
    replacement.preview.background = Some("https://images.example/new-header.jpg".into());
    merge_meta_header_for("series", &native.id, &meta_header_from_item(&replacement));
    assert_eq!(
        read_meta_header_for("series", &native.id)
            .unwrap()
            .background_url,
        replacement.preview.background.unwrap()
    );
    bridge.install_home_showcase(vec![showcase_preview("replacement")]);
    bridge.finish_home_showcase_metadata(
        0,
        current_generation,
        nova_providers::metadata_revision(),
        native,
        VecDeque::new(),
        Some(detail),
    );
    assert_eq!(app.get_home_featured_title(), "replacement");
    assert_eq!(featured_image_size(&app), (0, 0));
}

fn progress(
    series: &str,
    episode: &str,
    position: f64,
    watched: bool,
    updated: u64,
) -> EpisodeProgress {
    EpisodeProgress {
        series_id: series.to_string(),
        episode_id: episode.to_string(),
        position_secs: position,
        duration_secs: 3600.0,
        watched,
        unwatched_at_secs: 0,
        play_count: 1,
        updated_at_secs: updated,
        history: None,
        manual_watch_action: None,
    }
}

fn library_entry(id: &str, type_: &str, name: &str, watch_status: WatchStatus) -> LibraryEntry {
    LibraryEntry {
        id: id.into(),
        type_: type_.into(),
        name: name.into(),
        year: String::new(),
        poster_url: String::new(),
        background_url: String::new(),
        genres: Vec::new(),
        description: String::new(),
        categories: Vec::new(),
        watch_status,
        imported_tracking_status: None,
        added_at_secs: 1,
    }
}

fn fixture_release(offset: i64) -> String {
    let (year, month, day) = civil_from_days(today_days() + offset);
    format!("{year:04}-{month:02}-{day:02}")
}

#[test]
fn completed_sync_rows_cannot_remain_in_new_episode_actions() {
    let mut state = Shared::default();
    state.entries = vec![
        library_entry("zom", "series", "Zom 100", WatchStatus::Auto),
        library_entry("returning", "series", "Returning", WatchStatus::Auto),
    ];
    for n in 1..=14 {
        let episode = format!("zom:{n}");
        state.progress.insert(
            progress_map_key("zom", &episode),
            progress("zom", &episode, 0.0, true, 50),
        );
    }
    state.new_episodes_list = vec![
        ContinueEntry {
            series_id: "zom".into(),
            type_: "series".into(),
            episode_id: "zom:1".into(),
            updated_at_secs: 1,
        },
        ContinueEntry {
            series_id: "returning".into(),
            type_: "series".into(),
            episode_id: "returning:2".into(),
            updated_at_secs: 2,
        },
    ];
    prune_watched_new_episode_rows(&mut state);
    assert_eq!(state.new_episodes_list.len(), 1);
    assert_eq!(
        state.new_episodes_list[0].series_id, "returning",
        "removing a stale row must keep subsequent action indexes aligned"
    );
    assert!(
        state.progress.values().all(|record| record.watched),
        "projection must never change watched history"
    );
}

#[test]
fn home_projection_rebuilds_use_current_typed_rows_and_preserve_day_indices() {
    const TEST_DIR: &str = "NOVA_HOME_PROJECTION_TEST_DIR";
    let Some(root) = std::env::var_os(TEST_DIR) else {
        let root = std::env::temp_dir().join(format!(
            "nova-home-projection-test-{}-{}",
            std::process::id(),
            nova_config::now_ms()
        ));
        let output = std::process::Command::new(std::env::current_exe().unwrap())
                .env(TEST_DIR, &root)
                .args(["--exact", "app::home::tests::home_projection_rebuilds_use_current_typed_rows_and_preserve_day_indices", "--nocapture"])
                .output().unwrap();
        fs::remove_dir_all(root).unwrap();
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
    app.window().set_size(slint::PhysicalSize::new(360, 800));
    app.window().show().unwrap();
    let player = crate::player::Player::setup(&app);
    let downloads = DownloadCoordinator::new(root.join("downloads"));
    #[cfg(feature = "desktop")]
    let bridge = {
        Bridge::new(
            app.as_weak(),
            Arc::new(AtomicU64::new(0)),
            player,
            downloads,
        )
    };
    #[cfg(not(feature = "desktop"))]
    let bridge = Bridge::new(
        app.as_weak(),
        Arc::new(AtomicU64::new(0)),
        player,
        downloads,
    );

    let aired = fixture_release(-1);
    let future_a = fixture_release(2);
    let future_b = fixture_release(3);
    let future_dupe = fixture_release(4);
    let episodes = |id: &str, future: &str| {
        vec![
            Video {
                id: format!("{id}:old"),
                name: "Old".into(),
                season: Some(1),
                episode: Some(1),
                released: Some(aired.clone()),
                ..Default::default()
            },
            Video {
                id: format!("{id}:future"),
                name: "Future".into(),
                season: Some(1),
                episode: Some(2),
                released: Some(future.into()),
                ..Default::default()
            },
        ]
    };
    write_episodes_cache_for("series", "up-a", &episodes("up-a", &future_a));
    write_episodes_cache_for("series", "up-b", &episodes("up-b", &future_b));
    write_episodes_cache_for("series", "up-c", &episodes("up-c", &future_b));
    write_episodes_cache_for("series", "typed", &episodes("typed", &future_dupe));
    write_episodes_cache_for("series", "cont", &[video("cont:1", 1, 1, Some(&aired))]);
    write_episodes_cache_for("series", "stale", &[video("stale:1", 1, 1, Some(&aired))]);
    write_episodes_cache_for("series", "kept", &[video("kept:1", 1, 1, Some(&aired))]);
    write_episodes_cache_for("series", "manual", &[video("manual:1", 1, 1, Some(&aired))]);
    write_episodes_cache_for(
        "series",
        "returning",
        &[
            video("returning:old", 1, 1, Some(&fixture_release(-10))),
            video("returning:new", 1, 2, Some(&aired)),
        ],
    );

    let mut history = HashMap::new();
    for (series, episode, at, watched, position) in [
        ("cont", "cont:1", 40, false, 600.0),
        ("movie", "movie", 50, false, 300.0),
        ("stale", "stale:1", 11, false, 600.0),
        ("kept", "kept:1", 19, false, 600.0),
        ("manual", "manual:1", 60, false, 600.0),
        ("returning", "returning:old", 25, true, 3600.0),
        ("up-a", "up-a:old", 30, true, 3600.0),
        ("up-b", "up-b:old", 31, false, 600.0),
        ("up-c", "up-c:old", 32, true, 3600.0),
        ("typed", "typed:old", 33, true, 3600.0),
    ] {
        let record = progress(series, episode, position, watched, at);
        history.insert(progress_map_key(series, episode), record);
    }
    write_json(EPISODE_PROGRESS_KEY, &history);
    {
        let mut state = bridge.shared.lock().unwrap();
        state.entries = vec![
            library_entry("cont", "series", "Continue", WatchStatus::Auto),
            library_entry("movie", "movie", "Movie", WatchStatus::Auto),
            library_entry("stale", "series", "Stale hide", WatchStatus::Auto),
            library_entry("kept", "series", "Kept hide", WatchStatus::Auto),
            library_entry("manual", "series", "Manual", WatchStatus::OnHold),
            library_entry("returning", "series", "Returning", WatchStatus::Auto),
            library_entry("up-a", "series", "Up A", WatchStatus::Auto),
            library_entry("up-b", "series", "Not caught up", WatchStatus::Auto),
            library_entry("up-c", "series", "Up C", WatchStatus::Auto),
            library_entry("typed", "movie", "Wrong typed entry", WatchStatus::Auto),
            library_entry("typed", "series", "Typed TV", WatchStatus::Auto),
        ];
        state.progress = history;
        state.continue_hidden = HashMap::from([("stale".into(), 10), ("kept".into(), 20)]);
    }
    write_json(
        VIEWING_ACTIVITY_KEY,
        &HashMap::from([
            (
                "cont".to_string(),
                ViewingActivity {
                    phase: ViewingPhase::Active,
                },
            ),
            (
                "returning".to_string(),
                ViewingActivity {
                    phase: ViewingPhase::AwaitingReturn,
                },
            ),
        ]),
    );
    bridge.rebuild_continue_list();
    {
        let state = bridge.shared.lock().unwrap();
        assert_eq!(
            state
                .continue_list
                .iter()
                .map(|e| (e.series_id.as_str(), e.type_.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("movie", "movie"),
                ("cont", "series"),
                ("up-b", "series"),
                ("stale", "series")
            ]
        );
        assert!(
            !state
                .continue_list
                .iter()
                .any(|e| e.series_id == "manual" || e.series_id == "kept")
        );
        assert!(!state.continue_hidden.contains_key("stale"));
        assert_eq!(state.continue_hidden.get("kept"), Some(&20));
    }
    let continue_rows = bridge.current_continue_rows();
    let continue_row = continue_rows.iter().find(|row| row.id == "cont").unwrap();
    assert_eq!(continue_row.progress, 1.0 / 6.0_f32);
    assert!(continue_rows.iter().any(|row| row.id == "movie"));
    assert!(
        !continue_rows
            .iter()
            .any(|row| row.id == "manual" || row.id == "kept")
    );
    let returning_rows = bridge.current_new_episode_rows();
    assert_eq!(returning_rows.len(), 1);
    assert_eq!(returning_rows[0].id, "returning");
    assert_eq!(returning_rows[0].badge, 2);
    assert_eq!(returning_rows[0].remaining, "1 new episode");

    bridge.rebuild_upcoming_list();
    let upcoming = bridge.current_upcoming_rows();
    assert_eq!(
        upcoming
            .iter()
            .map(|row| row.title.as_str())
            .collect::<Vec<_>>(),
        vec!["Up A", "Up C", "Typed TV"]
    );
    assert_eq!(
        upcoming.iter().map(|row| row.index).collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    let selected_day = bridge.current_upcoming_day_rows(today_days() + 3);
    assert_eq!(selected_day.len(), 1);
    assert_eq!(selected_day[0].title, "Up C");
    assert_eq!(
        selected_day[0].index, 1,
        "calendar filtering preserves the full Upcoming list index"
    );
    assert!(
        !upcoming
            .iter()
            .any(|row| row.title == "Wrong typed entry" || row.title == "Not caught up")
    );

    let activity = read_viewing_activity();
    assert_eq!(
        activity.get("cont").map(|v| v.phase),
        Some(ViewingPhase::Active)
    );
    assert_eq!(
        activity.get("up-a").map(|v| v.phase),
        Some(ViewingPhase::AwaitingReturn)
    );
    // A delayed Home result must not resurrect a fully watched episode
    // after peer progress changes, even without navigating to Library.
    let metadata = super::super::progress_projection::Metadata::new(
        |type_, id| {
            (
                read_episodes_cache_for(type_, id),
                read_meta_header_for(type_, id),
            )
        },
        || true,
    );
    let groups = bridge.library_display_groups();
    let pending = {
        let mut state = bridge.shared.lock().unwrap();
        prepare_progress_home(
            &mut state,
            &metadata,
            &read_viewing_activity(),
            &HashMap::new(),
            &groups,
        )
    };
    assert_eq!(pending.new.len(), 1);
    {
        let mut state = bridge.shared.lock().unwrap();
        let episode = "returning:new";
        state.progress.insert(
            progress_map_key("returning", episode),
            progress("returning", episode, 0.0, true, 100),
        );
    }
    // Publish the already-prepared stale row against the latest progress.
    bridge.publish_progress_home(pending);
    assert_eq!(app.get_home_new_episodes().row_count(), 0);
    assert!(bridge.shared.lock().unwrap().new_episodes_list.is_empty());
    assert!(bridge.current_new_episode_rows().is_empty());
    verify_history_catalog_projection(&bridge, &app);
    // Raw IDs may be shared by different media types. Enter must use the
    // painted type even when the other Library entry precedes it.
    {
        let mut state = bridge.shared.lock().unwrap();
        state.entries = vec![
            library_entry("shared-detail", "movie", "Film", WatchStatus::Auto),
            library_entry("shared-detail", "series", "Series", WatchStatus::Auto),
        ];
        state.continue_list = vec![dismissal_card("series", "shared-detail", "e1")];
        state.new_episodes_list = vec![dismissal_card("movie", "shared-detail", "shared-detail")];
    }
    bridge.continue_enter(0);
    assert_eq!(
        bridge
            .shared
            .lock()
            .unwrap()
            .modal_item
            .as_ref()
            .unwrap()
            .type_,
        "series"
    );
    bridge.new_episode_enter(0);
    assert_eq!(
        bridge
            .shared
            .lock()
            .unwrap()
            .modal_item
            .as_ref()
            .unwrap()
            .type_,
        "movie"
    );
    let token = bridge
        .shared
        .lock()
        .unwrap()
        .modal_item
        .as_ref()
        .unwrap()
        .open_token
        .clone();
    assert!(!bridge.episode_home_enter("anime", "shared-detail"));
    assert!(Arc::ptr_eq(
        &token,
        &bridge
            .shared
            .lock()
            .unwrap()
            .modal_item
            .as_ref()
            .unwrap()
            .open_token
    ));
}

/// Runs in the projection test's isolated UI/storage process above.
fn verify_history_catalog_projection(bridge: &Bridge, app: &AppWindow) {
    let a = showcase_source("history-a", "");
    let b = showcase_source("history-b", "");
    let group = |source: &HomeCatalogSource, id: &str| HomeCatalogGroup {
        source: HomeRowSource::Addon(source.clone()),
        title: id.into(),
        previews: vec![showcase_preview(id)],
    };
    let mut outside = progress("outside-library", "episode-2", 600.0, false, 20);
    outside.history = Some(PlaybackHistory {
        type_: "series".into(),
        title: "Outside Library".into(),
        episode_label: "Second episode".into(),
        season: Some(1),
        episode: Some(2),
        played_at_secs: 20,
        ..Default::default()
    });
    let mut continued = progress("history-movie", "history-movie", 60.0, false, 10);
    continued.history = Some(PlaybackHistory {
        type_: "movie".into(),
        title: "Continued movie".into(),
        played_at_secs: 10,
        ..Default::default()
    });
    {
        let mut state = bridge.shared.lock().unwrap();
        state.entries = vec![library_entry(
            "history-movie",
            "movie",
            "Continued movie",
            WatchStatus::Auto,
        )];
        state.progress = [outside, continued]
            .into_iter()
            .map(|record| {
                (
                    progress_map_key(&record.series_id, &record.episode_id),
                    record,
                )
            })
            .collect();
        state.continue_list = vec![ContinueEntry {
            series_id: "history-movie".into(),
            type_: "movie".into(),
            episode_id: "history-movie".into(),
            updated_at_secs: 10,
        }];
        state.cache_settings.home_rows = Some(vec![
            nova_config::HomeRow {
                source: HomeRowSource::WatchHistory,
                enabled: true,
            },
            nova_config::HomeRow {
                source: HomeRowSource::Addon(b.clone()),
                enabled: true,
            },
            nova_config::HomeRow {
                source: HomeRowSource::Addon(a.clone()),
                enabled: true,
            },
            nova_config::HomeRow {
                source: HomeRowSource::ContinueWatching,
                enabled: true,
            },
        ]);
    }
    app.set_home_view(0);
    app.set_home_continue(Rc::new(VecModel::from(bridge.current_continue_rows())).into());
    bridge.install_home_catalog_rows(vec![group(&a, "addon-a"), group(&b, "addon-b")]);
    assert_eq!(
        app.get_home_catalog_order().iter().collect::<Vec<_>>(),
        vec![2, 1, 0, -1]
    );
    assert_eq!(app.get_home_catalog_sections().row_count(), 3);
    assert_eq!(app.get_home_catalog_cards().row_count(), 3);
    let history_card = app.get_home_catalog_cards().row_data(2).unwrap();
    assert_eq!(history_card.section_index, 2);
    assert_eq!(history_card.flat_index, 2);
    assert_eq!(history_card.id, "outside-library");
    assert_eq!(history_card.year, "S1 E2 · Second episode");
    assert_eq!(history_card.history_action, "Resume");
    assert_eq!(app.get_home_catalog_positions().row_data(4), Some(0));
    {
        let state = bridge.shared.lock().unwrap();
        assert_eq!(state.home_catalog_row_items.len(), 2);
        assert_eq!(state.home_history_list.len(), 1);
        assert_eq!(
            state.home_history_list
                [(history_card.flat_index as usize) - state.home_catalog_row_items.len()]
            .episode_id,
            "episode-2"
        );
    }

    // The synthetic section follows the addon groups physically, while
    // the configured landing-row order remains independent of that index.
    app.set_home_view(5);
    bridge.install_home_catalog_rows(vec![group(&b, "addon-b")]);
    assert_eq!(app.get_home_view(), 4);
    bridge.install_home_catalog_rows(vec![group(&b, "addon-b"), group(&a, "addon-a")]);
    assert_eq!(app.get_home_view(), 5);
    app.set_home_view(3);
    bridge.install_home_catalog_rows(vec![group(&a, "addon-a"), group(&b, "addon-b")]);
    assert_eq!(app.get_home_view(), 4, "addon grid retains its source too");

    app.set_home_view(5);
    bridge
        .shared
        .lock()
        .unwrap()
        .cache_settings
        .home_rows
        .as_mut()
        .unwrap()[3]
        .enabled = false;
    bridge.refresh_home_history_models();
    assert_eq!(
        bridge.shared.lock().unwrap().home_history_list.len(),
        2,
        "disabled Continue cannot suppress history even with its stale model still present"
    );
    let resumed = app.get_home_catalog_cards().row_data(3).unwrap();
    assert_eq!(resumed.history_action, "Resume");
    assert!(resumed.progress > 0.0);
    assert_eq!(resumed.flat_index, 3);

    bridge
        .shared
        .lock()
        .unwrap()
        .cache_settings
        .home_rows
        .as_mut()
        .unwrap()[0]
        .enabled = false;
    bridge.refresh_home_history_models();
    assert_eq!(app.get_home_view(), 0);
    assert_eq!(app.get_home_catalog_sections().row_count(), 2);
    assert_eq!(app.get_home_catalog_cards().row_count(), 2);
    assert!(bridge.shared.lock().unwrap().home_history_list.is_empty());
}

fn video(id: &str, season: u32, number: u32, released: Option<&str>) -> Video {
    Video {
        id: id.to_string(),
        name: id.to_string(),
        season: Some(season),
        episode: Some(number),
        released: released.map(str::to_string),
        ..Default::default()
    }
}

#[test]
fn movie_in_progress_offers_its_id() {
    let p = progress("m1", "m1", 600.0, false, 10);
    assert_eq!(
        continue_resume_id("movie", "m1", &p, None, &HashMap::new()),
        Some("m1".to_string())
    );
}

#[test]
fn movie_watched_or_untouched_offers_nothing() {
    let watched = progress("m1", "m1", 3500.0, true, 10);
    assert_eq!(
        continue_resume_id("movie", "m1", &watched, None, &HashMap::new()),
        None
    );
    let untouched = progress("m1", "m1", 0.0, false, 10);
    assert_eq!(
        continue_resume_id("movie", "m1", &untouched, None, &HashMap::new()),
        None
    );
}

#[test]
fn series_mid_episode_offers_it_and_finished_offers_next() {
    let eps = vec![
        video("s1:1:1", 1, 1, Some("2020-01-01")),
        video("s1:1:2", 1, 2, Some("2020-01-02")),
    ];
    let mut map = HashMap::new();
    let mid = progress("s1", "s1:1:1", 600.0, false, 10);
    map.insert(progress_map_key("s1", "s1:1:1"), mid.clone());
    assert_eq!(
        continue_resume_id("series", "s1", &mid, Some(&eps), &map),
        Some("s1:1:1".to_string())
    );
    let done = progress("s1", "s1:1:1", 3500.0, true, 11);
    map.insert(progress_map_key("s1", "s1:1:1"), done.clone());
    assert_eq!(
        continue_resume_id("series", "s1", &done, Some(&eps), &map),
        Some("s1:1:2".to_string())
    );
}

#[test]
fn continue_alias_clock_tie_resumes_the_confirmed_native_episode() {
    let mut native = video("kitsu:10:1", 2, 1, Some("2020-01-01"));
    native
        .extra
        .insert("novaStreamIds".into(), serde_json::json!(["tt100:2:1"]));
    let episodes = vec![native, video("kitsu:10:2", 2, 2, Some("2020-01-02"))];
    let source = progress("show", "kitsu:10:1", 600.0, false, 10);
    let mut alias = source.clone();
    alias.episode_id = "tt100:2:1".into();
    assert!(continue_playback_order(&alias) > continue_playback_order(&source));
    let records = HashMap::from([
        (progress_map_key("show", &source.episode_id), source),
        (progress_map_key("show", &alias.episode_id), alias.clone()),
    ]);
    for rewatch in [false, true] {
        let mut latest = alias.clone();
        latest.watched = rewatch;
        latest.history = Some(PlaybackHistory {
            rewatch,
            ..Default::default()
        });
        assert_eq!(
            continue_resume_id("series", "show", &latest, Some(&episodes), &records),
            Some("kitsu:10:1".into()),
            "both first playback and a real rewatch retain native routing"
        );
    }
    assert_eq!(records[&progress_map_key("show", "tt100:2:1")], alias);
}

#[test]
fn continue_native_resolution_rejects_stale_and_ambiguous_aliases() {
    let mut native = video("kitsu:10:1", 1, 1, None);
    native
        .extra
        .insert("novaStreamIds".into(), serde_json::json!(["tt100:1:1"]));
    let mut stale = native.clone();
    stale.extra.insert(
        "novaMetadataRevision".into(),
        serde_json::json!(nova_providers::metadata_revision().wrapping_add(1)),
    );
    let mut other = native.clone();
    other.id = "kitsu:10:2".into();
    let mut conflicting = native.clone();
    conflicting.extra.insert(
        "novaStreamIds".into(),
        serde_json::json!(["tt100:1:1", "tt200:1:1"]),
    );
    for episodes in [vec![stale], vec![native.clone(), other], vec![conflicting]] {
        assert_eq!(
            continue_native_resume_id("series", "show", "tt100:1:1", Some(&episodes)),
            "tt100:1:1",
            "unproven aliases retain the original playback identity"
        );
    }
    let episodes = [native];
    for (type_, id) in [
        ("movie", "tt100:1:1"),
        ("series", "tt100:2:1"),
        ("series", "kitsu:10:1"),
    ] {
        assert_eq!(
            continue_native_resume_id(type_, "show", id, Some(&episodes)),
            id
        );
    }
    assert_eq!(
        continue_native_resume_id("series", "show", "tt100:1:1", None),
        "tt100:1:1"
    );
}

#[test]
fn new_episode_exclusion_uses_only_visible_capped_continue_cards() {
    let card = |parent: &str, episode: &str| ContinueEntry {
        series_id: parent.into(),
        type_: "series".into(),
        episode_id: episode.into(),
        updated_at_secs: 1,
    };
    let first = card("first", "tt100:1:1");
    let overflow = card("overflow", "tt200:1:1");
    let first_alias = card("first-alias", "tt100:1:1");
    let overflow_alias = card("overflow-alias", "tt200:1:1");
    let mut identities: HomeEpisodeIdentities = [&first, &overflow, &first_alias, &overflow_alias]
        .into_iter()
        .map(|card| {
            (
                (
                    card.type_.clone(),
                    card.series_id.clone(),
                    card.episode_id.clone(),
                ),
                vec![card.episode_id.clone()],
            )
        })
        .collect();
    let mut continuing = vec![first.clone(), overflow];
    let mut new = vec![(0, first_alias.clone()), (0, overflow_alias.clone())];
    deduplicate_episode_home_rows(&mut continuing, &mut new, &identities, true, 1);
    assert_eq!(continuing.len(), 1);
    assert_eq!(new.len(), 1);
    assert_eq!(new[0].1.series_id, overflow_alias.series_id);

    let bridge = card("bridge", "bridge-episode");
    let bridged = card("bridged", "kitsu:10:1");
    for (entry, aliases) in [
        (&bridge, vec!["tt100:1:1".into(), "kitsu:10:1".into()]),
        (&bridged, vec!["kitsu:10:1".into()]),
    ] {
        identities.insert(
            (
                entry.type_.clone(),
                entry.series_id.clone(),
                entry.episode_id.clone(),
            ),
            aliases,
        );
    }
    let mut continuing = vec![first.clone(), bridge];
    let mut new = vec![(0, bridged)];
    deduplicate_episode_home_rows(&mut continuing, &mut new, &identities, true, 1);
    assert!(
        new.is_empty(),
        "a suppressed alias still proves the retained episode's identity"
    );

    let mut continuing = vec![first.clone(), first];
    let mut new = vec![(0, first_alias.clone()), (0, first_alias)];
    deduplicate_episode_home_rows(&mut continuing, &mut new, &identities, false, 20);
    assert_eq!(
        continuing.len(),
        1,
        "disabled rails still deduplicate their own state"
    );
    assert_eq!(
        new.len(),
        1,
        "a disabled Continue rail cannot suppress New Episodes"
    );
}

#[test]
fn continue_prefers_explicit_partial_rewatch_without_changing_completion() {
    let episodes = vec![
        video("e1", 1, 1, Some("2020-01-01")),
        video("e2", 1, 2, Some("2020-01-02")),
    ];
    let mut record = progress("rewatch", "e1", 600.0, true, 50);
    record.history = Some(PlaybackHistory {
        type_: "series".into(),
        played_at_secs: 40,
        rewatch: true,
        ..Default::default()
    });
    let mut records = HashMap::from([(progress_map_key("rewatch", "e1"), record.clone())]);
    assert_eq!(
        continue_resume_id("series", "rewatch", &record, Some(&episodes), &records),
        Some("e1".into())
    );
    assert_eq!(
        continue_badge(
            "test",
            genuine_partial_rewatch(&record),
            "e1",
            &episodes,
            |_| true
        ),
        0
    );
    assert_eq!(continue_remaining(Some(&record)), "50 min left");
    assert!(records[&progress_map_key("rewatch", "e1")].watched);
    let mut manual = progress("rewatch", "e2", 600.0, true, 100);
    manual.history = Some(PlaybackHistory {
        played_at_secs: 30,
        ..Default::default()
    });
    assert!(
        continue_playback_order(&record) > continue_playback_order(&manual),
        "manual progress changes cannot supersede a newer actual rewatch"
    );

    record.history.as_mut().unwrap().rewatch = false;
    records.insert(progress_map_key("rewatch", "e1"), record.clone());
    assert_eq!(
        continue_resume_id("series", "rewatch", &record, Some(&episodes), &records),
        Some("e2".into()),
        "a manual watched mark at an old partial position still advances"
    );
    assert_eq!(continue_remaining(Some(&record)), "Completed");
    record.history.as_mut().unwrap().rewatch = true;
    record.position_secs = f64::NAN;
    assert!(!genuine_partial_rewatch(&record));
}

#[test]
fn dateless_never_surfaces_unstarted_but_resumes_when_started() {
    let eps = vec![
        video("s1:1:1", 1, 1, Some("2020-01-01")),
        video("s1:1:2", 1, 2, None),
    ];
    // Finished the only dated episode: the dateless one is not offered
    // on its own (no air date to count down to).
    let mut map = HashMap::new();
    let done = progress("s1", "s1:1:1", 3500.0, true, 11);
    map.insert(progress_map_key("s1", "s1:1:1"), done.clone());
    assert_eq!(
        continue_resume_id("series", "s1", &done, Some(&eps), &map),
        None
    );
    // …but once the user starts the dateless episode itself, it resumes:
    // starting it was explicit, so it belongs in Continue Watching.
    let started = progress("s1", "s1:1:2", 600.0, false, 12);
    assert_eq!(
        continue_resume_id("series", "s1", &started, Some(&eps), &map),
        Some("s1:1:2".to_string())
    );
}

#[test]
fn continue_badges_distinguish_next_up_from_new_episode() {
    let eps = vec![
        video("s1:1:1", 1, 1, Some("2020-01-01")),
        video("s1:1:2", 1, 2, Some("2020-01-02")),
        video("s1:1:3", 1, 3, Some("2020-01-03")),
    ];
    let watched = |v: &Video| ["s1:1:1", "s1:1:2"].contains(&v.id.as_str());
    // Unstarted offer with older episodes still unwatched → next up.
    assert_eq!(continue_badge("test", false, "s1:1:2", &eps, watched), 1);
    // Unstarted offer with everything else watched → new episode.
    let all_watched = |_: &Video| true;
    assert_eq!(
        continue_badge("test", false, "s1:1:3", &eps, all_watched),
        2
    );
    // Started offer → resume, no badge either way.
    assert_eq!(continue_badge("test", true, "s1:1:2", &eps, watched), 0);
    assert_eq!(continue_badge("test", true, "s1:1:3", &eps, all_watched), 0);
}

#[test]
fn series_finished_all_offers_nothing_and_needs_episodes() {
    let eps = vec![video("s1:1:1", 1, 1, Some("2020-01-01"))];
    let done = progress("s1", "s1:1:1", 3500.0, true, 11);
    let mut map = HashMap::new();
    map.insert(progress_map_key("s1", "s1:1:1"), done.clone());
    // All released episodes watched: nothing left to continue.
    assert_eq!(
        continue_resume_id("series", "s1", &done, Some(&eps), &map),
        None
    );
    // No episode list cached yet: cannot offer the next episode.
    assert_eq!(continue_resume_id("series", "s1", &done, None, &map), None);
}

#[test]
fn civil_date_math_round_trips_known_dates() {
    // Epoch anchor: 1970-01-01 was a Thursday.
    assert_eq!(civil_from_days(0), (1970, 1, 1));
    assert_eq!(days_from_civil(1970, 1, 1), 0);
    assert_eq!(weekday_monday0(0), 3);
    // Leap day, month ends, year rollover.
    assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
    assert_eq!(civil_from_days(days_from_civil(2026, 9, 27)), (2026, 9, 27));
    assert_eq!(
        civil_from_days(days_from_civil(1999, 12, 31)),
        (1999, 12, 31)
    );
    assert_eq!(civil_from_days(days_from_civil(2000, 1, 1)), (2000, 1, 1));
    // A known Monday: 2026-09-28.
    assert_eq!(weekday_monday0(days_from_civil(2026, 9, 28)), 0);
    assert_eq!(weekday_monday0(days_from_civil(2026, 10, 4)), 6);
    // Month starts land on the 1st.
    let sept = days_from_civil(2026, 9, 1);
    assert_eq!(month_first(days_from_civil(2026, 9, 27)), sept);
    assert_eq!(month_first(days_from_civil(2026, 9, 1)), sept);
}

#[test]
fn calendar_heal_keeps_valid_month_and_repairs_stale_days() {
    fn state_with(days: &[i64]) -> Shared {
        Shared {
            upcoming_list: days
                .iter()
                .enumerate()
                .map(|(i, d)| UpcomingEntry {
                    series_id: format!("s{i}"),
                    type_: "series".to_string(),
                    episode_id: format!("e{i}"),
                    air_days: *d,
                })
                .collect(),
            ..Shared::default()
        }
    }
    let today = today_days();
    let day_a = today + 3;
    let day_b = today + 10;

    // Empty list: selection clears, month starts at this month.
    let mut s = state_with(&[]);
    heal_upcoming_cal(&mut s);
    assert_eq!(s.upcoming_cal.day, None);
    assert_eq!(s.upcoming_cal.first, month_first(today));

    // Stale selection with today airing: today wins, month follows.
    let mut s = state_with(&[today, day_b]);
    s.upcoming_cal.day = Some(12345);
    heal_upcoming_cal(&mut s);
    assert_eq!(s.upcoming_cal.day, Some(today));
    assert_eq!(s.upcoming_cal.first, month_first(today));

    // Stale selection, today quiet: earliest air date wins.
    let mut s = state_with(&[day_a, day_b]);
    s.upcoming_cal.day = Some(12345);
    heal_upcoming_cal(&mut s);
    assert_eq!(s.upcoming_cal.day, Some(day_a));
    assert_eq!(s.upcoming_cal.first, month_first(day_a));

    // Valid selection in a browsed month: left alone, month included.
    let mut s = state_with(&[day_a, day_b]);
    let browsed = month_first(day_b + 60);
    s.upcoming_cal.day = Some(day_a);
    s.upcoming_cal.first = browsed;
    heal_upcoming_cal(&mut s);
    assert_eq!(s.upcoming_cal.day, Some(day_a));
    assert_eq!(s.upcoming_cal.first, browsed);
}

#[test]
fn calendar_cells_cover_full_monday_weeks() {
    // September 2026: the 1st is a Tuesday, so the grid starts Monday
    // 2026-08-31 and runs 42 days.
    let first = days_from_civil(2026, 9, 1);
    let ep = days_from_civil(2026, 9, 27);
    let mut counts = HashMap::new();
    counts.insert(ep, 2usize);
    let cells = cal_cells(first, &counts, Some(ep), days_from_civil(2026, 9, 15));
    assert_eq!(cells.len(), 42);
    assert_eq!(cells[0].epoch as i64, days_from_civil(2026, 8, 31));
    assert_eq!((cells[0].day, cells[0].in_month), (31, false));
    assert_eq!((cells[1].day, cells[1].in_month), (1, true));
    // Weeks start on Monday.
    assert_eq!(weekday_monday0(cells[0].epoch as i64), 0);
    assert_eq!(weekday_monday0(cells[6].epoch as i64), 6);
    // Counts, selection and today land on the right cells.
    let marked = cells.iter().find(|c| c.epoch as i64 == ep).unwrap();
    assert_eq!((marked.count, marked.selected), (2, true));
    assert_eq!(cells.iter().filter(|c| c.today).count(), 1);
    assert!(cells.iter().filter(|c| c.in_month).count() == 30);
}

#[test]
fn home_showcase_merges_catalogs_in_order_with_five_distinct_titles_each() {
    fn preview(id: &str, type_: &str) -> MetaPreview {
        MetaPreview {
            id: id.into(),
            type_: type_.into(),
            name: id.into(),
            ..MetaPreview::default()
        }
    }

    let first = (b'a'..=b'g')
        .map(|id| preview(&(id as char).to_string(), "series"))
        .collect();
    let second = ["a", "b", "f", "g", "h", "i", "j", "k"]
        .into_iter()
        .map(|id| preview(id, "series"))
        .collect();
    // Same id with a different protocol type is a different metadata item.
    let third = vec![preview("a", "movie")];
    let merged = merge_home_showcase_results(vec![(2, third), (1, second), (0, first)]);

    assert_eq!(merged.len(), 11);
    assert_eq!(merged[0].id, "a");
    assert_eq!(merged[4].id, "e");
    assert_eq!(merged[5].id, "f");
    assert_eq!(merged[9].id, "j");
    assert_eq!(
        (merged[10].id.as_str(), merged[10].type_.as_str()),
        ("a", "movie")
    );
}

#[test]
fn home_showcase_keeps_virtual_seasons_distinct_without_changing_original_dedup() {
    let first: MetaPreview = serde_json::from_value(serde_json::json!({
        "id":"mal:440","type":"series","name":"Combined · Season 1",
        "novaSourceUrl":"https://owner.invalid/manifest.json",
        "novaCatalogVirtualSeason":true,"novaCatalogDisplaySeason":1,
        "novaCatalogDisplayKey":"season-one"
    }))
    .unwrap();
    let mut second = first.clone();
    second.name = "Combined · Season 2".into();
    second
        .extra
        .insert("novaCatalogDisplaySeason".into(), 2.into());
    second
        .extra
        .insert("novaCatalogDisplayKey".into(), "season-two".into());
    let merged = merge_home_showcase_results(vec![
        (0, vec![first.clone(), second.clone()]),
        (1, vec![first.clone(), second.clone()]),
    ]);
    assert_eq!(
        merged.len(),
        2,
        "overlapping catalogs deduplicate the same virtual season only"
    );
    assert!(!home_showcase_same_identity(&first, &second));
    let fresh: MetaPreview = serde_json::from_value(serde_json::json!({"id":"mal:440","type":"series","name":"Fresh title","novaCatalogDisplayKey":"untrusted"})).unwrap();
    merge_home_showcase_preview(&mut second, &fresh);
    assert_eq!(second.title(), "Fresh title · Season 2");
    assert_eq!(second.extra["novaCatalogDisplayKey"], "season-two");
    let original: MetaPreview = serde_json::from_value(
        serde_json::json!({"id":"mal:440","type":"series","name":"Combined"}),
    )
    .unwrap();
    assert_eq!(
        merge_home_showcase_results(vec![(0, vec![original.clone(), original])]).len(),
        1
    );
}
