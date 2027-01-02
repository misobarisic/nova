use super::*;

fn modal() -> ModalItem {
    let mut videos = (1..=25)
        .map(|number| Video {
            id: format!("tt0994314:1:{number}"),
            season: Some(1),
            episode: Some(number),
            ..Default::default()
        })
        .collect::<Vec<_>>();
    videos.push(Video {
        id: "foreign-opaque-episode".into(),
        name: "The Day a Demon Awakens".into(),
        season: Some(2),
        episode: Some(1),
        released: Some("2008-04-06".into()),
        ..Default::default()
    });
    ModalItem {
        details: Default::default(),
        open_token: Arc::new(()),
        pending_watch_now: None,
        episodes_loading: false,
        id: "tt0994314".into(),
        type_: "series".into(),
        request_id: "foreign-opaque-episode".into(),
        videos,
        season_backdrops: HashMap::new(),
        seasons: vec![1, 2],
        season_index: 1,
        episode_page: 0,
        name: "Code Geass".into(),
        year: "2006–2008".into(),
        poster_url: String::new(),
        background_url: String::new(),
        logo_url: String::new(),
        description: String::new(),
        genres: Vec::new(),
    }
}

#[test]
#[cfg(feature = "desktop")]
fn spoiler_models_reveal_only_the_exact_episode_without_mutating_progress() {
    const ROOT: &str = "NOVA_SPOILER_MODELS_ROOT";
    let Some(root) = std::env::var_os(ROOT) else {
        let root = std::env::temp_dir().join(format!(
            "nova-spoiler-models-{}-{}",
            std::process::id(),
            nova_config::now_ms()
        ));
        let output = std::process::Command::new(std::env::current_exe().unwrap()).env(ROOT, &root).env("XDG_CACHE_HOME", root.join("cache")).args(["--exact", "app::detail::source_lookup_tests::spoiler_models_reveal_only_the_exact_episode_without_mutating_progress", "--nocapture"]).output().unwrap();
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
    storage::init_at(&root);
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = AppWindow::new().unwrap();
    let bridge = Bridge::new(
        app.as_weak(),
        Arc::new(AtomicU64::new(0)),
        crate::player::Player::setup(&app),
        DownloadCoordinator::new(root.join("downloads")),
    );
    let mut selected = modal();
    selected.videos.truncate(2);
    selected.seasons = vec![1];
    selected.season_index = 0;
    for (index, video) in selected.videos.iter_mut().enumerate() {
        video.name = format!("Secret twist {index}");
        video.overview = Some(format!("Revealing description {index}"));
        video.thumbnail = Some(format!("https://example.test/spoiler-{index}"));
        nova_media::cache::decoded_cache_insert(
            &image_cache_key(
                video.thumbnail.as_ref().unwrap(),
                ImageUse::EpisodeThumbnail,
            ),
            SharedPixelBuffer::<Rgba8Pixel>::new(64, 36),
        );
    }
    let series = selected.id.clone();
    let first = selected.videos[0].clone();
    let second = selected.videos[1].clone();
    write_json(&episodes_key("series", &series), &selected.videos);
    {
        let mut state = bridge.shared.lock().unwrap();
        state.cache_settings.spoiler_protection = true;
        state.cache_settings.home_episode_artwork = true;
        state.entries.push(serde_json::from_value(serde_json::json!({"id":series,"type_":"series","name":"Safe show","poster_url":"https://example.test/show"})).unwrap());
        state.continue_list.push(ContinueEntry {
            series_id: series.clone(),
            type_: "series".into(),
            episode_id: first.id.clone(),
            ..Default::default()
        });
        state.modal_item = Some(selected);
    }
    app.set_episode_filter("Secret twist".into());
    assert!(
        bridge.current_episode_page().2.is_empty(),
        "hidden names cannot be discovered by filtering"
    );
    app.set_episode_filter("e1".into());
    assert_eq!(bridge.current_episode_page().2.len(), 1);
    app.set_episode_filter("".into());
    let rows = bridge.current_episode_page().2;
    assert_eq!(rows[0].text.as_str(), "S1 E1");
    assert!(
        rows.iter()
            .all(|row| row.details.is_empty() && !row.has_thumb)
    );
    bridge.apply_stream_episode_context(&app, Some(&first));
    assert_eq!(app.get_episode_context().as_str(), "S1 E1");
    assert!(app.get_stream_episode_title().is_empty());
    assert!(
        bridge
            .current_season_cards()
            .iter()
            .all(|row| !row.has_thumb)
    );
    let home = bridge.current_continue_rows();
    assert_eq!(home.len(), 1);
    assert!(home[0].episode_title.is_empty());
    assert_eq!(home[0].subtitle.as_str(), "S1 E1");
    assert!(!home[0].art_url.contains("spoiler-"));
    // A watched action immediately exposes that episode; unwatching hides
    // it again, including a previously painted memory-cache thumbnail.
    app.set_episode_rows(Rc::new(VecModel::from(rows)).into());
    Bridge::set_episode_watched_locked(
        &mut bridge.shared.lock().unwrap().progress,
        &series,
        &first.id,
        true,
    );
    bridge.refresh_detail_progress_ui();
    assert_eq!(
        app.get_episode_rows().row_data(0).unwrap().text.as_str(),
        "Secret twist 0"
    );
    assert!(app.get_episode_rows().row_data(0).unwrap().has_thumb);
    Bridge::set_episode_watched_locked(
        &mut bridge.shared.lock().unwrap().progress,
        &series,
        &first.id,
        false,
    );
    bridge.refresh_detail_progress_ui();
    assert_eq!(
        app.get_episode_rows().row_data(0).unwrap().text.as_str(),
        "S1 E1"
    );
    assert!(!app.get_episode_rows().row_data(0).unwrap().has_thumb);
    let before = bridge.shared.lock().unwrap().progress.clone();
    bridge.episode_watch_action(0, 5);
    let rows = bridge.current_episode_page().2;
    assert_eq!(rows[0].text.as_str(), "Secret twist 0");
    assert!(rows[0].details.contains("Revealing description 0"));
    assert!(rows[0].has_thumb);
    bridge
        .shared
        .lock()
        .unwrap()
        .cache_settings
        .show_unwatched_thumbs = false;
    assert!(
        !bridge.current_episode_page().2[0].has_thumb,
        "explicit reveal respects the independent thumbnail preference"
    );
    bridge
        .shared
        .lock()
        .unwrap()
        .cache_settings
        .show_unwatched_thumbs = true;
    assert_eq!(rows[1].text.as_str(), "S1 E2");
    assert!(rows[1].details.is_empty());
    assert!(!rows[1].has_thumb);
    assert_eq!(
        serde_json::to_value(before).unwrap(),
        serde_json::to_value(&bridge.shared.lock().unwrap().progress).unwrap()
    );
    bridge.apply_stream_episode_context(&app, Some(&second));
    assert!(app.get_stream_episode_title().is_empty());
    assert_eq!(
        bridge.current_continue_rows()[0].episode_title.as_str(),
        "Secret twist 0"
    );
    bridge
        .shared
        .lock()
        .unwrap()
        .modal_item
        .as_mut()
        .unwrap()
        .id = "another-show".into();
    assert_eq!(bridge.current_episode_page().2[0].text.as_str(), "S1 E1");
}

#[test]
#[cfg(feature = "desktop")]
fn detail_progress_repaint_retains_models_artwork_and_thumbnail_policy() {
    const ROOT: &str = "NOVA_DETAIL_PROGRESS_REPAINT_ROOT";
    let Some(root) = std::env::var_os(ROOT) else {
        let root = std::env::temp_dir().join(format!(
            "nova-detail-progress-repaint-{}-{}",
            std::process::id(),
            nova_config::now_ms()
        ));
        let output = std::process::Command::new(std::env::current_exe().unwrap())
                .env(ROOT, &root).env("XDG_CACHE_HOME", root.join("cache"))
                .args(["--exact", "app::detail::source_lookup_tests::detail_progress_repaint_retains_models_artwork_and_thumbnail_policy", "--nocapture"])
                .output().unwrap();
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
    storage::init_at(&root);
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = AppWindow::new().unwrap();
    let player = crate::player::Player::setup(&app);
    let bridge = Bridge::new(
        app.as_weak(),
        Arc::new(AtomicU64::new(0)),
        player,
        DownloadCoordinator::new(root.join("downloads")),
    );
    let mut selected = modal();
    selected.videos.truncate(2);
    selected.seasons = vec![1];
    selected.season_index = 0;
    for (index, video) in selected.videos.iter_mut().enumerate() {
        video.thumbnail = Some(format!("https://example.test/thumb-{index}"));
    }
    let series = selected.id.clone();
    let ids = selected
        .videos
        .iter()
        .map(|video| video.id.clone())
        .collect::<Vec<_>>();
    let urls = selected
        .videos
        .iter()
        .map(|video| video.thumbnail.clone().unwrap())
        .collect::<Vec<_>>();
    let pixels = SharedPixelBuffer::<Rgba8Pixel>::new(64, 36);
    for url in &urls {
        nova_media::cache::decoded_cache_insert(
            &image_cache_key(url, ImageUse::EpisodeThumbnail),
            pixels.clone(),
        );
    }
    {
        let mut state = bridge.shared.lock().unwrap();
        state.cache_settings.show_unwatched_thumbs = false;
        state.modal_item = Some(selected);
        state.progress.insert(
            progress_map_key(&series, &ids[0]),
            EpisodeProgress {
                series_id: series.clone(),
                episode_id: ids[0].clone(),
                position_secs: 300.0,
                duration_secs: 1200.0,
                ..Default::default()
            },
        );
    }
    app.set_episode_rows(Rc::new(VecModel::from(bridge.current_episode_page().2)).into());
    app.set_season_cards(Rc::new(VecModel::from(bridge.current_season_cards())).into());
    let episode_model = app.get_episode_rows();
    let season_model = app.get_season_cards();
    let first_image = episode_model.row_data(0).unwrap().thumb;
    assert!(episode_model.row_data(0).unwrap().has_thumb);
    assert!(!episode_model.row_data(1).unwrap().has_thumb);
    // A displayed image survives LRU eviction; the newly revealed second
    // image is found only in memory, without scheduling a thumbnail fetch.
    nova_media::cache::decoded_cache_clear();
    nova_media::cache::decoded_cache_insert(
        &image_cache_key(&urls[1], ImageUse::EpisodeThumbnail),
        pixels,
    );
    {
        let mut state = bridge.shared.lock().unwrap();
        for id in &ids {
            Bridge::set_episode_watched_locked(&mut state.progress, &series, id, true);
        }
    }
    bridge.refresh_detail_progress_ui();
    assert!(app.get_episode_rows() == episode_model);
    assert!(app.get_season_cards() == season_model);
    assert!(episode_model.iter().all(|row| row.watched && row.has_thumb));
    assert_eq!(episode_model.row_data(0).unwrap().thumb, first_image);
    assert_eq!(season_model.row_data(0).unwrap().progress, 1.0);
    assert!(season_model.row_data(0).unwrap().watched);
    nova_media::cache::decoded_cache_clear();
    bridge.refresh_detail_progress_ui();
    assert!(
        episode_model.iter().all(|row| row.has_thumb),
        "displayed pixels survive eviction"
    );
    {
        let mut state = bridge.shared.lock().unwrap();
        for id in &ids {
            Bridge::set_episode_watched_locked(&mut state.progress, &series, id, false);
        }
    }
    bridge.refresh_detail_progress_ui();
    assert!(
        episode_model
            .iter()
            .all(|row| !row.watched && !row.has_thumb && row.artwork_identity.is_empty())
    );
    assert_eq!(season_model.row_data(0).unwrap().progress, 0.0);
    bridge
        .shared
        .lock()
        .unwrap()
        .progress
        .get_mut(&progress_map_key(&series, &ids[0]))
        .unwrap()
        .position_secs = 300.0;
    bridge.refresh_detail_progress_ui();
    let resumed = episode_model.row_data(0).unwrap();
    assert!(
        !resumed.has_thumb,
        "uncached newly visible images stay placeholders"
    );
    assert!(!resumed.artwork_identity.is_empty());
    // The meta line and the rail carry the position, not the synopsis.
    assert_eq!(resumed.progress, 0.25);
    assert!(app.get_episode_rows() == episode_model);
    assert!(
        EPISODE_QUEUE.lock().unwrap().is_empty(),
        "progress repaint does not queue artwork"
    );
}

/// Measure the real manual action rather than rendering/readback time.
/// The fixture includes cached offscreen series and a real ordered writer;
/// timings are informational and do not impose machine-specific budgets.
#[test]
#[cfg(feature = "desktop")]
#[ignore = "informational full season-action callback timings"]
fn measure_season_watch_action_callback_cost() {
    const ROOT: &str = "NOVA_SEASON_ACTION_TIMING_ROOT";
    let Some(root) = std::env::var_os(ROOT) else {
        let root = std::env::temp_dir().join(format!(
            "nova-season-action-timing-{}-{}",
            std::process::id(),
            nova_config::now_ms()
        ));
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .env(ROOT, &root)
            .env("XDG_CACHE_HOME", root.join("cache"))
            .args([
                "--exact",
                "app::detail::source_lookup_tests::measure_season_watch_action_callback_cost",
                "--ignored",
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
        print!("{}", String::from_utf8_lossy(&output.stdout));
        return;
    };
    let root = PathBuf::from(root);
    storage::init_at(&root);
    i_slint_backend_testing::init_integration_test_with_system_time();
    let app = AppWindow::new().unwrap();
    let player = crate::player::Player::setup(&app);
    let bridge = Bridge::new(
        app.as_weak(),
        Arc::new(AtomicU64::new(0)),
        player,
        DownloadCoordinator::new(root.join("downloads")),
    );
    let mut entries = Vec::new();
    let mut progress = HashMap::new();
    let mut selected = modal();
    selected.seasons = vec![1, 2, 3, 4, 5];
    selected.season_index = 0;
    selected.episode_page = 0;
    for series in 0..60 {
        let id = format!("timing-series-{series}");
        let videos = (1..=100)
            .map(|number| {
                let season = (number - 1) / 20 + 1;
                let episode = (number - 1) % 20 + 1;
                let video = Video {
                    id: format!("{id}:{season}:{episode}"),
                    name: format!("Episode {episode}"),
                    season: Some(season),
                    episode: Some(episode),
                    released: Some(
                        if season == 1 && episode == 20 {
                            "2999-01-01"
                        } else {
                            "2020-01-01"
                        }
                        .into(),
                    ),
                    overview: Some(
                        "A cached episode synopsis for the season action fixture.".into(),
                    ),
                    ..Default::default()
                };
                progress.insert(
                    progress_map_key(&id, &video.id),
                    EpisodeProgress {
                        series_id: id.clone(),
                        episode_id: video.id.clone(),
                        position_secs: if number == 1 { 300.0 } else { 0.0 },
                        duration_secs: 1200.0,
                        updated_at_secs: 1,
                        ..Default::default()
                    },
                );
                video
            })
            .collect::<Vec<_>>();
        write_episodes_cache_for("series", &id, &videos);
        entries.push(
            serde_json::from_value::<LibraryEntry>(serde_json::json!({
                "id": id, "type_": "series", "name": format!("Timing series {series}")
            }))
            .unwrap(),
        );
        if series == 0 {
            selected.id = id.clone();
            selected.request_id = videos[0].id.clone();
            selected.videos = videos;
        }
    }
    {
        let mut state = bridge.shared.lock().unwrap();
        state.entries = entries;
        state.progress = progress;
        state.modal_item = Some(selected);
    }
    let _writer = persistence::start().expect("fixture persistence writer");
    bridge.persist_library();
    bridge.migrate_viewing_activity();
    bridge.apply_library_to_ui();
    bridge.apply_episode_rows();
    bridge.apply_season_cards();
    persistence::flush().unwrap();
    app.set_show_home(false);
    app.set_modal_visible(true);
    app.set_detail_tab(3);
    for round in 0..6 {
        let watched = round % 2 == 0;
        let episodes_before = app.get_episode_rows();
        let seasons_before = app.get_season_cards();
        let started = std::time::Instant::now();
        bridge.season_watch_action(0, if watched { 1 } else { 2 });
        let elapsed = started.elapsed();
        assert_eq!(app.get_episode_rows().row_data(0).unwrap().watched, watched);
        assert!(
            !app.get_episode_rows().row_data(19).unwrap().watched,
            "future episode is untouched"
        );
        assert_eq!(
            app.get_season_cards().row_data(0).unwrap().progress,
            if watched { 19.0 / 20.0 } else { 0.0 }
        );
        let episodes_retained =
            std::ptr::eq(episodes_before.as_any(), app.get_episode_rows().as_any());
        let seasons_retained =
            std::ptr::eq(seasons_before.as_any(), app.get_season_cards().as_any());
        println!(
            "SEASON_ACTION_CALLBACK series=60 episodes=6000 round={round} watched={watched} elapsed_us={} episode_model_retained={episodes_retained} season_model_retained={seasons_retained}",
            elapsed.as_micros()
        );
        persistence::flush().unwrap();
    }
    // Include the final prepared UI publication, not just the fast manual
    // callback. System time lets real workers and the event loop complete.
    let before = progress_projection::publication_count();
    let requested = std::time::Instant::now();
    bridge.season_watch_action(0, 1);
    let timer = slint::Timer::default();
    let published = Rc::new(std::cell::Cell::new(false));
    let completed = published.clone();
    let weak = app.as_weak();
    let final_bridge = bridge.clone();
    timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(5), move || {
            assert!(requested.elapsed() < std::time::Duration::from_secs(30), "prepared progress publication timed out");
            if progress_projection::publication_count() <= before { return; }
            let app = weak.upgrade().unwrap();
            let card = app.get_library().iter().find(|card| card.id == "timing-series-0").expect("published target Library card");
            assert_eq!(card.watched_count, 19);
            assert!(app.get_home_continue().iter().any(|row| row.id == "timing-series-0"), "accepted publication includes current Home continuation");
            assert!(!app.get_episode_rows().row_data(19).unwrap().watched);
            let state = final_bridge.shared.lock().unwrap();
            let continuing = state.continue_list.iter().find(|row| row.series_id == "timing-series-0").expect("prepared continuation installed");
            assert!(!state.progress.get(&progress_map_key("timing-series-0", &continuing.episode_id)).is_some_and(|progress| progress.watched));
            println!("SEASON_ACTION_PUBLICATION series=60 episodes=6000 callback_us={} ready_after_us={}", progress_projection::last_publication_micros(), requested.elapsed().as_micros());
            completed.set(true);
            slint::quit_event_loop().unwrap();
        });
    slint::run_event_loop().unwrap();
    assert!(published.get());
    persistence::flush().unwrap();
}

#[test]
fn resized_player_preview_rejects_new_artwork_requests_settings_and_reopened_titles() {
    let mut state = Shared {
        modal_item: Some(modal()),
        stream_generation: 12,
        ..Default::default()
    };
    let modal = state.modal_item.as_ref().unwrap();
    let request = EpisodePreviewRequest {
        open_token: modal.open_token.clone(),
        episode_id: modal.request_id.clone(),
        stream_generation: 12,
        image_revision: 4,
    };
    assert!(request.accepts(&state, 4, false));
    assert!(
        !request.accepts(&state, 4, true),
        "a recipe fetch already won"
    );
    assert!(!request.accepts(&state, 5, false), "image policy changed");
    state.stream_generation += 1;
    assert!(
        !request.accepts(&state, 4, false),
        "same episode was requested again"
    );
    state.stream_generation = 12;
    state.modal_item.as_mut().unwrap().request_id = "next-episode".into();
    assert!(!request.accepts(&state, 4, false));
    state.modal_item.as_mut().unwrap().request_id = request.episode_id.clone();
    assert!(request.accepts(&state, 4, false));
    state.modal_item.as_mut().unwrap().open_token = Arc::new(());
    assert!(
        !request.accepts(&state, 4, false),
        "same title was reopened"
    );
    state.modal_item = None;
    assert!(!request.accepts(&state, 4, false), "Detail closed");
}

#[test]
fn movie_context_uses_authoritative_title_without_episode_fields() {
    let mut modal = modal();
    modal.type_ = "movie".into();
    modal.id = "tt1727587".into();
    modal.request_id = modal.id.clone();
    modal.name = "Sintel".into();
    modal.year = "2010".into();
    modal.videos.clear();
    let lookup = source_stream_lookup(&modal, &modal.request_id).unwrap();
    assert_eq!(lookup.media_id, "tt1727587");
    assert_eq!(lookup.title, "Sintel");
    assert!(lookup.season.is_none() && lookup.episode.is_none());
    let _packages = super::super::tests::provider_package_fixture_guard();
    let provider = super::super::tests::provider_package_fixture("supernova");
    let addon = Installed {
        url: provider.url(),
        label: "Supernova".into(),
        enabled: true,
        configure_ok: Some(false),
        manifest: provider.addon_manifest().clone(),
        available: true,
        generation: 1,
    };
    assert!(
        stream_endpoint(&addon, "movie", &modal.request_id, Some(&lookup), &[])
            .unwrap()
            .starts_with("nova-provider://supernova/resolve/movie/")
    );
    assert!(source_stream_lookup(&modal, "some-other-movie").is_none());
}

#[test]
fn foreign_library_episode_uses_contextual_source_route_and_keeps_original_ids() {
    let _packages = super::super::tests::provider_package_fixture_guard();
    let modal = modal();
    let lookup = source_stream_lookup(&modal, &modal.request_id).unwrap();
    assert_eq!(lookup.media_id, "tt0994314");
    assert_eq!(lookup.season, Some(2));
    assert_eq!(lookup.episode, Some(1));
    assert_eq!(lookup.absolute_episode, Some(26));
    assert_eq!(lookup.season_episode_count, Some(1));
    assert_eq!(lookup.series_episode_count, Some(26));
    let mut addon = Installed {
        url: nova_providers::ANIKOTO_PROVIDER_URL.into(),
        label: "AniKoto".into(),
        enabled: true,
        configure_ok: Some(false),
        manifest: super::super::tests::provider_package_fixture("anikoto")
            .addon_manifest()
            .clone(),
        available: true,
        generation: 1,
    };
    assert!(
        !addon
            .manifest
            .accepts("stream", "series", &modal.request_id)
    );
    let url = stream_endpoint(&addon, "series", &modal.request_id, Some(&lookup), &[]).unwrap();
    assert!(url.starts_with("nova-provider://anikoto/resolve/series/"));
    assert_eq!(modal.id, "tt0994314");
    assert_eq!(modal.request_id, "foreign-opaque-episode");
    assert!(stream_endpoint(&addon, "series", &modal.request_id, None, &[]).is_none());
    addon.enabled = false;
    assert!(stream_endpoint(&addon, "series", &modal.request_id, Some(&lookup), &[]).is_none());
    addon.enabled = true;
    addon.url = "https://example.com".into();
    addon.manifest.id_prefixes.clear();
    let url = stream_endpoint(&addon, "series", &modal.request_id, Some(&lookup), &[]).unwrap();
    assert!(url.ends_with("/stream/series/foreign-opaque-episode.json"));
}

#[test]
fn native_source_episodes_use_confirmed_aliases_for_compatible_addons() {
    let _packages = super::super::tests::provider_package_fixture_guard();
    let mut modal = modal();
    modal.id = "anikoto:asterisk-season-2".into();
    modal.request_id = "anikoto:ep:native-episode-1".into();
    modal.videos = vec![Video {
        id: modal.request_id.clone(),
        season: Some(1),
        episode: Some(1),
        extra: std::collections::HashMap::from([(
            "novaStreamIds".into(),
            serde_json::json!(["kitsu:unsupported", "tt5095466:1:13"]),
        )]),
        ..Default::default()
    }];
    let ids = episode_stream_ids(&modal, &modal.request_id);
    let mut addon = Installed {
            url: "https://example.com/configured-addon".into(), label: "Streams".into(),
            enabled: true, configure_ok: Some(false), available: true, generation: 1,
            manifest: serde_json::from_value(serde_json::json!({"id":"streams", "name":"Streams", "version":"1", "types":["series"], "resources":["stream"], "idPrefixes":["tt"]})).unwrap(),
        };
    let url = stream_endpoint(&addon, "series", &modal.request_id, None, &ids).unwrap();
    assert!(url.ends_with("/stream/series/tt5095466:1:13.json"));
    assert!(stream_endpoint(&addon, "series", &modal.request_id, None, &[]).is_none());
    addon.enabled = false;
    assert!(stream_endpoint(&addon, "series", &modal.request_id, None, &ids).is_none());
    addon.enabled = true;
    addon.url = nova_providers::ANIKOTO_PROVIDER_URL.into();
    addon.manifest = super::super::tests::provider_package_fixture("anikoto")
        .addon_manifest()
        .clone();
    let url = stream_endpoint(&addon, "series", &modal.request_id, None, &ids).unwrap();
    assert!(url.ends_with("/stream/series/anikoto:ep:native-episode-1.json"));
    assert_eq!(modal.videos[0].id, modal.request_id);
    let round_trip: Video =
        serde_json::from_slice(&serde_json::to_vec(&modal.videos[0]).unwrap()).unwrap();
    assert_eq!(
        round_trip.extra["novaStreamIds"],
        modal.videos[0].extra["novaStreamIds"]
    );
}

#[test]
fn aiostreams_and_torrentio_receive_slime_season_four_ids_from_native_episode_one() {
    let mut modal = modal();
    modal.id = "anikoto:slime-s4".into();
    modal.request_id = "anikoto:ep:source-episode-one".into();
    modal.videos = vec![Video {
        id: modal.request_id.clone(),
        season: Some(1),
        episode: Some(1),
        extra: std::collections::HashMap::from([(
            "novaStreamIds".into(),
            serde_json::json!(["tt9054364:4:1"]),
        )]),
        ..Default::default()
    }];
    let ids = episode_stream_ids(&modal, &modal.request_id);
    for (name, url, prefixes) in [
        (
            "Torrentio",
            "https://torrentio.strem.fun/providers=nyaasi",
            vec!["tt", "kitsu"],
        ),
        (
            "AIOStreams",
            "https://aiostreams.example/configured-user/configured-addon",
            vec!["tt", "kitsu:", "tmdb:"],
        ),
    ] {
        let addon = Installed { url: url.into(), label: name.into(), enabled: true,
                configure_ok: Some(false), available: true, generation: 1,
                manifest: serde_json::from_value(serde_json::json!({"id":name, "name":name, "version":"1", "types":["movie","series","anime"],
                    "resources":[{"name":"stream","types":["movie","series","anime"],"idPrefixes":prefixes}]})).unwrap() };
        assert_eq!(
            stream_endpoint(&addon, "series", &modal.request_id, None, &ids),
            Some(format!("{url}/stream/series/tt9054364:4:1.json"))
        );
        assert!(stream_endpoint(&addon, "series", &modal.request_id, None, &[]).is_none());
        let mut unrestricted = addon;
        unrestricted.manifest.resources = vec![addons::Resource::Plain("stream".into())];
        unrestricted.manifest.id_prefixes.clear();
        assert!(
            stream_endpoint(&unrestricted, "series", &modal.request_id, None, &[]).is_none(),
            "unrestricted manifests must not get an unresolved private source ID"
        );
    }
    assert_eq!(modal.request_id, "anikoto:ep:source-episode-one");
    assert_eq!(modal.videos[0].season, Some(1));
}

#[test]
fn specials_keep_public_ids_when_metadata_belongs_to_another_addon() {
    for id in [
        "tt0994314:0:1",
        "tmdb:31724:0:1",
        "mal:1575:0:1",
        "anilist:1575:0:1",
    ] {
        assert!(public_stream_id(id), "{id}");
    }
    for id in [
        "tt0994314:0:0",
        "tt0994314:-1:1",
        "tt0994314:0:-1",
        "tmdb:0:0:1",
        "tmdb:31724:4294967296:1",
        "native:episode:special",
    ] {
        assert!(!public_stream_id(id), "{id}");
    }
    for name in ["Torrentio", "AIOStreams"] {
        let addon = Installed {
            url: format!("https://{}.example/configured", name.to_ascii_lowercase()),
            label: name.into(),
            enabled: true,
            configure_ok: Some(false),
            available: true,
            generation: 1,
            manifest: serde_json::from_value(serde_json::json!({
                "id":name,"name":name,"version":"1","types":["series"],
                "resources":[{"name":"stream","types":["series"],"idPrefixes":["tt"]}]
            }))
            .unwrap(),
        };
        let donor = Some("https://metadata.example/addon");
        let canonical = "tt0994314:0:1";
        assert_eq!(
            stream_endpoint_owned(&addon, "series", canonical, None, &[], donor),
            Some(format!("{}/stream/series/{canonical}.json", addon.url))
        );
        // A confirmed public special can also resolve a private donor ID;
        // an unresolved private ID must still never leave its owner.
        assert_eq!(
            stream_endpoint_owned(
                &addon,
                "series",
                "native:episode:special",
                None,
                &[canonical.into()],
                donor
            ),
            Some(format!("{}/stream/series/{canonical}.json", addon.url))
        );
        assert!(
            stream_endpoint_owned(&addon, "series", "native:episode:special", None, &[], donor)
                .is_none()
        );
    }
}

#[test]
fn old_replies_cannot_remove_addon_pills_after_aliases_restart_the_same_episode() {
    let mut modal = modal();
    modal.id = "anikoto:slime-s4".into();
    modal.request_id = "anikoto:ep:episode-one".into();
    let state = Shared {
        modal_item: Some(modal),
        stream_generation: 3,
        ..Default::default()
    };
    assert!(stream_response_is_current(
        &state,
        "anikoto:ep:episode-one",
        3
    ));
    assert!(!stream_response_is_current(
        &state,
        "anikoto:ep:episode-one",
        2
    ));
    assert!(!stream_response_is_current(
        &state,
        "anikoto:ep:episode-two",
        3
    ));
}

#[test]
fn fresh_aliases_update_cached_episodes_without_changing_picker_identity() {
    let mut video = Video {
        id: "anikoto:ep:source".into(),
        season: Some(1),
        episode: Some(1),
        ..Default::default()
    };
    let mut fresh = video.clone();
    fresh.extra.insert(
        "novaStreamIds".into(),
        serde_json::json!(["tt5095466:1:13"]),
    );
    merge_episode_stream_ids(
        std::slice::from_mut(&mut video),
        std::slice::from_ref(&fresh),
    );
    assert_eq!(video.extra["novaStreamIds"], fresh.extra["novaStreamIds"]);
    assert_eq!(video.id, "anikoto:ep:source");
    assert_eq!(video.episode, Some(1));
    fresh.extra.clear();
    merge_episode_stream_ids(std::slice::from_mut(&mut video), &[fresh]);
    assert!(!video.extra.contains_key("novaStreamIds"));
}

#[test]
fn incomplete_seasons_do_not_guess_absolute_numbers_or_specials() {
    let mut modal = modal();
    modal.videos.remove(0);
    assert_eq!(
        source_stream_lookup(&modal, &modal.request_id)
            .unwrap()
            .absolute_episode,
        None
    );
    assert!(source_stream_lookup(&modal, "missing").is_none());
    modal.videos.last_mut().unwrap().season = Some(0);
    assert!(source_stream_lookup(&modal, &modal.request_id).is_none());
    modal.id = "anikoto:source".into();
    // Native providers can supply context to other contextual sources too.
    modal.videos.last_mut().unwrap().season = Some(1);
    assert!(source_stream_lookup(&modal, &modal.request_id).is_some());
}

#[test]
fn source_lookup_supplies_merged_season_counts_and_excludes_specials() {
    let mut modal = modal();
    modal.name = "The Asterisk War".into();
    modal.videos.truncate(24);
    modal.request_id = modal.videos[12].id.clone();
    modal.videos.push(Video {
        id: "special".into(),
        season: Some(0),
        episode: Some(1),
        ..Default::default()
    });
    let lookup = source_stream_lookup(&modal, &modal.request_id).unwrap();
    assert_eq!(lookup.absolute_episode, Some(13));
    assert_eq!(lookup.season_episode_count, Some(24));
    assert_eq!(lookup.series_episode_count, Some(24));
    // Missing numbering or seasons cannot establish a series total.
    modal.videos[3].episode = None;
    let lookup = source_stream_lookup(&modal, &modal.request_id).unwrap();
    assert_eq!(lookup.season_episode_count, None);
    assert_eq!(lookup.series_episode_count, None);
    modal.videos[3].season = Some(u32::MAX);
    assert_eq!(
        source_stream_lookup(&modal, &modal.request_id)
            .unwrap()
            .series_episode_count,
        None
    );
}
