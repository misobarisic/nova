use super::*;

#[test]
fn detail_header_saves_off_the_calling_thread_in_order_and_keeps_the_poster() {
    crate::app::profile_actions_tests::isolated(
        concat!(
            module_path!(),
            "::detail_header_saves_off_the_calling_thread_in_order_and_keeps_the_poster"
        ),
        |_| {
            let id = format!("header-writer-{}", nova_config::now_ms());
            let header = |description: &str, poster: &str| MetaHeader {
                description: description.into(),
                poster_url: poster.into(),
                ..Default::default()
            };
            write_meta_header_for("series", &id, &header("Saved", "decoded.jpg"));
            let save = |text: &str, overwrite| {
                save_detail_header(
                    "series".into(),
                    id.clone(),
                    header(text, ""),
                    "en".into(),
                    overwrite,
                )
            };
            // Another writer is busy: opening Detail must not wait for it.
            let busy = META_HEADER_WRITE.lock().unwrap_or_else(|e| e.into_inner());
            save("First", true);
            save("Second", true);
            save("Only fills gaps", false);
            assert_eq!(
                read_meta_header_for("series", &id).unwrap().description,
                "Saved"
            );
            drop(busy);
            let deadline = Instant::now() + Duration::from_secs(20);
            while read_meta_header_for("series", &id).unwrap().description != "Second" {
                assert!(Instant::now() < deadline, "the header was not saved");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(
                read_meta_header_for("series", &id).unwrap().poster_url,
                "decoded.jpg"
            );
        },
    );
}

#[test]
fn refresh_gate_rejects_busy_and_repeated_actions_until_the_deadline() {
    let start = Instant::now();
    let mut gate = StreamRefreshGate::default();
    assert!(!gate.claim(start, true));
    assert!(gate.ready(start));
    assert!(gate.claim(start, false));
    assert!(!gate.claim(
        start + STREAM_REFRESH_COOLDOWN - Duration::from_nanos(1),
        false
    ));
    let deadline = start + STREAM_REFRESH_COOLDOWN;
    assert!(
        !gate.claim(deadline, true),
        "a completed cooldown cannot bypass active fetching"
    );
    assert!(gate.ready(deadline));
    assert!(
        gate.claim(deadline, false),
        "the exact deadline is eligible"
    );
    assert!(
        !gate.claim(deadline, false),
        "a keyboard repeat cannot claim twice"
    );
    assert!(!gate.ready(deadline + STREAM_REFRESH_COOLDOWN - Duration::from_nanos(1)));
    assert!(gate.ready(deadline + STREAM_REFRESH_COOLDOWN));
}

#[test]
fn refresh_gate_rearms_early_timers_and_rejects_old_activation_timers() {
    let start = Instant::now();
    let mut gate = StreamRefreshGate::default();
    assert!(gate.claim(start, false));
    let (ready, timer) = gate.publication(start, 10);
    assert!(!ready);
    let (wait, first) = timer.unwrap();
    assert_eq!(wait, STREAM_REFRESH_COOLDOWN);
    assert!(gate.publication(start, 10).1.is_none());
    assert!(gate.wake(first));
    let early = start + STREAM_REFRESH_COOLDOWN - Duration::from_millis(1);
    let (ready, timer) = gate.publication(early, 10);
    assert!(!ready);
    let (wait, rearmed) = timer.unwrap();
    assert_eq!(wait, Duration::from_millis(1));
    assert!(
        !gate.wake(first),
        "an older early wake cannot clear the current timer"
    );
    // Returning through a new activation must schedule its own callback;
    // the original activation's callback is no longer authorized to run.
    let (_, timer) = gate.publication(early, 11);
    let (_, replacement) = timer.unwrap();
    assert!(!gate.wake(rearmed));
    assert!(gate.wake(replacement));
    assert_eq!(
        gate.publication(start + STREAM_REFRESH_COOLDOWN, 11),
        (true, None)
    );
}

#[test]
fn detail_entry_uses_saved_metadata_and_resolves_its_action_before_refresh() {
    // Opening reads persistent caches and uses Slint's global backend.
    // Keep both isolated from other tests and the user's saved library.
    const CHILD: &str = "NOVA_DETAIL_ENTRY_TEST_ROOT";
    let Some(root) = std::env::var_os(CHILD) else {
        let root = std::env::temp_dir().join(format!(
            "nova-detail-entry-{}-{}",
            std::process::id(),
            nova_config::now_ms()
        ));
        let output = std::process::Command::new(std::env::current_exe().unwrap())
                .env(CHILD, &root)
                .env("XDG_CACHE_HOME", root.join("cache"))
                .args([
                    "--exact",
                    "app::detail::tests::detail_entry_uses_saved_metadata_and_resolves_its_action_before_refresh",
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
        if std::env::var_os("NOVA_DETAIL_BACKUP_REPLAY").is_some() {
            print!("{}", String::from_utf8_lossy(&output.stdout));
        }
        return;
    };
    let root = PathBuf::from(root);
    storage::init_at(&root);
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let app = AppWindow::new().unwrap();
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
    // Optional local replay keeps personal backup data and credentials out
    // of repository fixtures. The ordinary regression below remains fully
    // self-contained; this branch exercises the same UI with real records.
    if let Some(path) = std::env::var_os("NOVA_DETAIL_BACKUP_REPLAY") {
        #[derive(serde::Deserialize)]
        struct ReplayCase {
            meta: MetaItem,
            remote_watched: String,
            expected_watched: i32,
            expected_total: i32,
            missing_episode: String,
        }
        #[derive(serde::Deserialize)]
        struct Replay {
            library: Vec<LibraryEntry>,
            progress: HashMap<String, EpisodeProgress>,
            activity: HashMap<String, ViewingActivity>,
            settings: CacheSettings,
            cases: Vec<ReplayCase>,
        }
        let replay: Replay = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        set_active_cache_settings(replay.settings.clone());
        write_json(VIEWING_ACTIVITY_KEY, &replay.activity);
        write_progress_map(&replay.progress);
        {
            let mut state = bridge.shared.lock().unwrap();
            state.entries = replay.library.clone();
            state.progress = replay.progress.clone();
            state.cache_settings = replay.settings;
        }
        println!(
            "backup replay: {} library entries, {} progress records",
            replay.library.len(),
            replay.progress.len()
        );
        for case in replay.cases {
            let id = &case.meta.preview.id;
            let entry = replay.library.iter().find(|entry| entry.id == *id).unwrap();
            let remote_videos = case
                .meta
                .videos
                .iter()
                .map(|video| nova_stremio::Video {
                    id: video.id.clone(),
                    season: video.season,
                    episode: video.episode.or(video.number),
                    released_ms: video
                        .released
                        .as_deref()
                        .and_then(nova_stremio::released_timestamp_ms),
                })
                .collect::<Vec<_>>();
            let remote =
                nova_stremio::decode_watched(&case.remote_watched, &remote_videos).unwrap();
            let remote_ids = remote
                .iter()
                .filter(|(_, watched)| **watched)
                .map(|(id, _)| id.as_str())
                .collect::<HashSet<_>>();
            let archived_ids = replay
                .progress
                .values()
                .filter(|row| row.series_id == *id && row.watched)
                .map(|row| row.episode_id.as_str())
                .collect::<HashSet<_>>();
            assert_eq!(
                remote_ids, archived_ids,
                "remote/backup watched IDs for {id}"
            );
            let season = case
                .meta
                .videos
                .iter()
                .find(|video| video.id == case.missing_episode)
                .unwrap()
                .season
                .unwrap();
            for stale_cache in [false, true] {
                let mut initial = case.meta.clone();
                if stale_cache {
                    // The archive has no episode cache. Simulate an older
                    // inventory missing this row, without altering history.
                    initial
                        .videos
                        .retain(|video| video.id != case.missing_episode);
                }
                write_meta_header_for("series", id, &meta_header_from_item(&initial));
                write_episodes_cache_for("series", id, &initial.videos);
                bridge.open_library_entry(entry.clone());
                let season_index = bridge
                    .shared
                    .lock()
                    .unwrap()
                    .modal_item
                    .as_ref()
                    .unwrap()
                    .seasons
                    .iter()
                    .position(|value| *value == season)
                    .unwrap();
                bridge.season_picked(season_index);
                if stale_cache {
                    assert!(app.get_episode_rows().iter().all(|row| row.watched));
                    let token = {
                        let mut state = bridge.shared.lock().unwrap();
                        let modal = state.modal_item.as_mut().unwrap();
                        modal.request_id = modal
                            .videos
                            .iter()
                            .rfind(|video| video.season == Some(season))
                            .unwrap()
                            .id
                            .clone();
                        modal.open_token.clone()
                    };
                    app.set_episode_context("Selected episode".into());
                    app.set_stream_selector_open(true);
                    let mut fresh = case.meta.clone();
                    fresh.videos = write_episode_meta_cache_for("series", id, &fresh);
                    bridge.apply_episode_meta(id.clone(), Some(fresh), true, token);
                    assert!(app.get_stream_selector_open());
                    assert_eq!(app.get_season_combo_idx(), season_index as i32);
                }
                bridge.refresh_detail_library_watched();
                let counts = {
                    let state = bridge.shared.lock().unwrap();
                    let modal = state.modal_item.as_ref().unwrap();
                    let cached = read_episodes_cache_for("series", id).unwrap();
                    assert_eq!(
                        modal
                            .videos
                            .iter()
                            .map(|video| &video.id)
                            .collect::<Vec<_>>(),
                        cached.iter().map(|video| &video.id).collect::<Vec<_>>()
                    );
                    assert!(
                        state.progress == replay.progress,
                        "backup history changed for {id}"
                    );
                    let counts = library_episode_counts(id, &cached, &state.progress);
                    assert_eq!(counts, (case.expected_watched, case.expected_total));
                    assert!(!library_title_completed(
                        "series",
                        id,
                        &cached,
                        &state.progress,
                        today_days()
                    ));
                    counts
                };
                assert!(!app.get_detail_library_watched());
                let row = app
                    .get_episode_rows()
                    .iter()
                    .find(|row| row.id.as_str() == case.missing_episode)
                    .unwrap();
                assert!(!row.watched, "missing episode painted watched for {id}");
                println!(
                    "backup replay: {id}, simulated_stale_cache={stale_cache}, watched={}/{}, missing={} unchecked, history unchanged",
                    counts.0, counts.1, case.missing_episode
                );
                app.set_modal_visible(false);
                bridge.modal_closed();
            }
        }
        return;
    }
    let preview: MetaPreview = serde_json::from_value(serde_json::json!({
        "id": "entry", "type": "series", "name": "Featured entry",
        "releaseInfo": "2020", "genres": ["Catalog genre"],
        "description": "Short catalog synopsis"
    }))
    .unwrap();
    let mut item: MetaItem = serde_json::from_value(serde_json::json!({
        "id": "entry", "type": "series", "name": "Featured entry",
        "releaseInfo": "2020–2026", "genres": ["Drama", "Comedy"],
        "description": "Full detail synopsis", "status": "Continuing",
        "videos": [{"id":"entry:1:1", "title":"Future episode", "season":1,
            "episode":1, "released":"2999-01-01T00:00:00Z"}]
    }))
    .unwrap();
    write_meta_header_for("series", "entry", &meta_header_from_item(&item));
    write_episodes_cache_for("series", "entry", &item.videos);
    bridge.shared.lock().unwrap().home_showcase_displayed = Some(preview.clone());
    let close = || {
        app.set_modal_visible(false);
        bridge.modal_closed();
    };
    // Repeated Home opens must use the last resolved header, rather than
    // replaying a partial catalog header until another response arrives.
    for _ in 0..3 {
        bridge.home_showcase_picked();
        assert!(app.get_modal_visible());
        assert_eq!(app.get_selected_year(), "2020–2026");
        assert_eq!(app.get_selected_description(), "Full detail synopsis");
        assert_eq!(
            app.get_selected_genre_list().iter().collect::<Vec<_>>(),
            [SharedString::from("Drama"), SharedString::from("Comedy")]
        );
        assert_eq!(app.get_detail_watch_label(), text::tr("Choose an episode"));
        let genres = app.get_selected_genre_list();
        let token = bridge
            .shared
            .lock()
            .unwrap()
            .modal_item
            .as_ref()
            .unwrap()
            .open_token
            .clone();
        bridge.apply_episode_meta("entry".into(), Some(item.clone()), true, token);
        assert_eq!(app.get_detail_watch_label(), text::tr("Choose an episode"));
        assert_eq!(
            app.get_selected_genre_list(),
            genres,
            "an unchanged response must retain the existing genre delegates"
        );
        close();
    }
    // An available cached episode already has its precise action on entry.
    item.videos[0].released = Some("2020-01-01T00:00:00Z".into());
    write_episodes_cache_for("series", "entry", &item.videos);
    bridge.home_showcase_picked();
    assert_eq!(
        app.get_detail_watch_label(),
        text::watch_action("S1 E1", false)
    );
    close();
    bridge.home_showcase_watch_now();
    assert!(app.get_modal_visible());
    assert!(app.get_stream_selector_open());
    assert!(app.get_detail_deep_stream());
    assert!(!app.get_episode_context().is_empty());
    close();
    // Ordinary opening resumes only the latest watched season. A deep
    // episode must not select its page/card or request a scroll, and newer
    // empty/unrelated history must not displace real viewing progress.
    let resume_preview = MetaPreview {
        id: "resume-series".into(),
        ..preview.clone()
    };
    let mut resume_item = MetaItem {
        preview: resume_preview.clone(),
        status: Some("Continuing".into()),
        videos: (1..=60)
            .map(|episode| Video {
                id: format!("resume-series:2:{episode}"),
                season: Some(2),
                episode: Some(episode),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    for season in [1, 3] {
        resume_item.videos.push(Video {
            id: format!("resume-series:{season}:1"),
            season: Some(season),
            episode: Some(1),
            ..Default::default()
        });
    }
    {
        let mut state = bridge.shared.lock().unwrap();
        for (series, episode, timestamp, watched) in [
            ("resume-series", "resume-series:1:1", 100, true),
            ("resume-series", "resume-series:2:57", 200, true),
            ("resume-series", "resume-series:3:1", 300, false),
            ("resume-series", "missing-episode", 400, true),
            ("other-series", "resume-series:3:1", 500, true),
        ] {
            state.progress.insert(
                progress_map_key(series, episode),
                EpisodeProgress {
                    series_id: series.into(),
                    episode_id: episode.into(),
                    updated_at_secs: timestamp,
                    watched,
                    ..Default::default()
                },
            );
        }
    }
    let assert_season_only = |season_index| {
        assert_eq!(app.get_season_combo_idx(), season_index);
        assert_eq!(app.get_episode_page(), 0);
        assert_eq!(app.get_detail_kb_ep(), 0);
        assert_eq!(app.get_detail_episode_reveal_request(), 0);
        assert!(!app.get_stream_selector_open());
    };
    write_episodes_cache_for("series", "resume-series", &resume_item.videos);
    bridge.open_preview(resume_preview.clone(), 0, false, None, false);
    assert_season_only(1);
    bridge.season_picked(0);
    let token = bridge
        .shared
        .lock()
        .unwrap()
        .modal_item
        .as_ref()
        .unwrap()
        .open_token
        .clone();
    bridge.apply_episode_meta(
        "resume-series".into(),
        Some(resume_item.clone()),
        true,
        token,
    );
    assert_season_only(0); // a background response preserves a manual choice
    close();
    bridge.open_preview(resume_preview.clone(), 0, false, None, false);
    assert_season_only(1); // newer history takes priority over the saved season
    // Specials sort last. Removing and then rediscovering an earlier
    // numbered season must retain the selected season's identity.
    let mut changed_inventory = resume_item.clone();
    changed_inventory.videos.push(Video {
        id: "resume-series:0:1".into(),
        season: Some(0),
        episode: Some(1),
        ..Default::default()
    });
    let token = bridge
        .shared
        .lock()
        .unwrap()
        .modal_item
        .as_ref()
        .unwrap()
        .open_token
        .clone();
    bridge.apply_episode_meta(
        "resume-series".into(),
        Some(changed_inventory.clone()),
        true,
        token.clone(),
    );
    assert_season_only(1);
    assert_eq!(
        bridge
            .shared
            .lock()
            .unwrap()
            .modal_item
            .as_ref()
            .unwrap()
            .seasons,
        [1, 2, 3, 0]
    );
    changed_inventory
        .videos
        .retain(|video| video.season.is_some_and(|season| season >= 2));
    bridge.apply_episode_meta(
        "resume-series".into(),
        Some(changed_inventory.clone()),
        true,
        token.clone(),
    );
    assert_season_only(0);
    assert_eq!(
        bridge
            .shared
            .lock()
            .unwrap()
            .modal_item
            .as_ref()
            .unwrap()
            .seasons[0],
        2
    );
    changed_inventory.videos.push(Video {
        id: "resume-series:1:1".into(),
        season: Some(1),
        episode: Some(1),
        ..Default::default()
    });
    bridge.apply_episode_meta("resume-series".into(), Some(changed_inventory), true, token);
    assert_season_only(1);
    close();
    // Recency, not the highest season number, also handles a rewatch.
    {
        let mut state = bridge.shared.lock().unwrap();
        let progress = state
            .progress
            .get_mut(&progress_map_key("resume-series", "resume-series:1:1"))
            .unwrap();
        progress.watched = false;
        progress.position_secs = 30.0;
        progress.updated_at_secs = 600;
    }
    bridge.open_preview(resume_preview.clone(), 0, false, None, false);
    assert_season_only(0);
    bridge.season_picked(2);
    close();
    bridge
        .shared
        .lock()
        .unwrap()
        .progress
        .retain(|_, progress| progress.series_id != "resume-series");
    bridge.open_preview(resume_preview.clone(), 0, false, None, false);
    assert_season_only(2); // without history, keep a valid saved season
    close();
    bridge
        .shared
        .lock()
        .unwrap()
        .detail_snapshots
        .remove("resume-series");
    bridge.open_preview(resume_preview.clone(), 0, false, None, false);
    assert_season_only(0);
    close();
    // A cold first population follows the same rule when metadata arrives.
    resume_item.preview.id = "cold-resume".into();
    bridge.shared.lock().unwrap().progress.insert(
        progress_map_key("cold-resume", "resume-series:2:57"),
        EpisodeProgress {
            series_id: "cold-resume".into(),
            episode_id: "resume-series:2:57".into(),
            play_count: 1,
            updated_at_secs: 700,
            ..Default::default()
        },
    );
    bridge.open_preview(resume_item.preview.clone(), 0, false, None, false);
    let token = bridge
        .shared
        .lock()
        .unwrap()
        .modal_item
        .as_ref()
        .unwrap()
        .open_token
        .clone();
    bridge.apply_episode_meta("cold-resume".into(), Some(resume_item), false, token);
    assert_season_only(1);
    close();
    // Ended shows can gain corrected episode coverage too. A refresh
    // must not leave a completely watched old list beside an incomplete
    // Library card calculated from the newly persisted inventory.
    let mut ended: MetaItem = serde_json::from_value(serde_json::json!({
        "id":"ended-refresh", "type":"series", "name":"Ended show", "status":"Ended",
        "videos":[
            {"id":"ended:1:1", "season":1, "episode":1, "released":"2000-01-01"},
            {"id":"ended:2:1", "season":2, "episode":1, "released":"2000-01-02"},
            {"id":"ended:2:3", "season":2, "episode":3, "released":"2000-01-04"}
        ]
    }))
    .unwrap();
    write_meta_header_for("series", "ended-refresh", &meta_header_from_item(&ended));
    write_episodes_cache_for("series", "ended-refresh", &ended.videos);
    {
        let mut state = bridge.shared.lock().unwrap();
        for video in &ended.videos {
            Bridge::set_episode_watched_locked(
                &mut state.progress,
                "ended-refresh",
                &video.id,
                true,
            );
        }
    }
    bridge.open_preview(ended.preview.clone(), 0, false, None, false);
    bridge.season_picked(1);
    assert!(app.get_episode_rows().iter().all(|row| row.watched));
    let (token, progress_before) = {
        let mut state = bridge.shared.lock().unwrap();
        let modal = state.modal_item.as_mut().unwrap();
        modal.request_id = "ended:2:3".into();
        (modal.open_token.clone(), state.progress.clone())
    };
    app.set_episode_context("S2 E3".into());
    app.set_stream_selector_open(true);
    ended.videos.push(
        serde_json::from_value(serde_json::json!({
            "id":"ended:2:2", "season":2, "episode":2, "released":"2000-01-03"
        }))
        .unwrap(),
    );
    // The metadata worker saves this before delivering the UI callback.
    ended.videos = write_episode_meta_cache_for("series", "ended-refresh", &ended);
    bridge.apply_episode_meta("ended-refresh".into(), Some(ended), true, token);
    {
        let state = bridge.shared.lock().unwrap();
        let modal = state.modal_item.as_ref().unwrap();
        assert_eq!(modal.videos.len(), 4);
        assert_eq!(
            modal
                .videos
                .iter()
                .map(|video| &video.id)
                .collect::<Vec<_>>(),
            read_episodes_cache_for("series", &modal.id)
                .unwrap()
                .iter()
                .map(|video| &video.id)
                .collect::<Vec<_>>()
        );
        assert_eq!(modal.seasons[modal.season_index], 2);
        assert_eq!(modal.request_id, "ended:2:3");
        assert_eq!(
            state.progress, progress_before,
            "metadata never edits watched history"
        );
        assert_eq!(
            library_episode_counts(&modal.id, &modal.videos, &state.progress),
            (3, 4)
        );
        assert!(!library_title_completed(
            "series",
            &modal.id,
            &modal.videos,
            &state.progress,
            today_days()
        ));
    }
    assert!(app.get_stream_selector_open());
    assert_eq!(app.get_season_combo_idx(), 1);
    let rows = app.get_episode_rows();
    assert_eq!(rows.row_count(), 3);
    let missing = rows.iter().find(|row| row.id == "ended:2:2").unwrap();
    assert!(!missing.watched);
    assert_eq!(rows.iter().filter(|row| row.watched).count(), 2);
    close();
    // A first visit has no target yet, so it offers episode selection
    // while loading, rather than advertising a speculative Start action.
    let uncached = MetaPreview {
        id: "uncached".into(),
        ..preview.clone()
    };
    write_meta_header_for("series", "uncached", &MetaHeader::default());
    bridge.open_preview(uncached, 0, false, None, false);
    assert_eq!(app.get_detail_watch_label(), text::tr("Choose an episode"));
    // Empty cached text still preserves usable catalog fields.
    assert_eq!(app.get_selected_year(), "2020");
    assert_eq!(app.get_selected_description(), "Short catalog synopsis");
    let token = bridge
        .shared
        .lock()
        .unwrap()
        .modal_item
        .as_ref()
        .unwrap()
        .open_token
        .clone();
    bridge.apply_episode_meta("uncached".into(), None, false, token);
    assert_eq!(
        app.get_detail_watch_label(),
        text::tr("Start"),
        "a proven seasonless fallback keeps direct streams"
    );
    close();
    // Library entry uses the same resolved header despite a stale saved
    // preview; direct movie actions must also clear a previous series label.
    let entry: LibraryEntry = serde_json::from_value(serde_json::json!({
        "id":"entry", "type_":"series", "name":"Featured entry", "year":"2020",
        "poster_url":"", "genres":["Catalog genre"], "description":"Short synopsis",
        "categories":[], "watch_status":"Auto"
    }))
    .unwrap();
    bridge.open_library_entry(entry);
    assert_eq!(app.get_selected_year(), "2020–2026");
    assert_eq!(app.get_selected_description(), "Full detail synopsis");
    assert_eq!(
        app.get_detail_watch_label(),
        text::watch_action("S1 E1", false)
    );
    // Actual metadata changes are still published and saved for reentry.
    item.preview.genres.push("Mystery".into());
    item.preview.description = Some("Updated full synopsis".into());
    let token = bridge
        .shared
        .lock()
        .unwrap()
        .modal_item
        .as_ref()
        .unwrap()
        .open_token
        .clone();
    bridge.apply_episode_meta("entry".into(), Some(item), true, token);
    assert_eq!(app.get_selected_genre_list().row_count(), 3);
    assert_eq!(app.get_selected_description(), "Updated full synopsis");
    close();
    // The header is saved on its own writer.
    let started = std::time::Instant::now();
    while read_meta_header_for("series", "entry").is_none_or(|header| header.genres.len() != 3) {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the updated header was not saved"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    bridge.home_showcase_picked();
    assert_eq!(app.get_selected_genre_list().row_count(), 3);
    assert_eq!(app.get_selected_description(), "Updated full synopsis");
    close();
    bridge.open_preview(
        MetaPreview {
            id: "movie".into(),
            type_: "movie".into(),
            extra: HashMap::from([("_malId".into(), serde_json::json!(123))]),
            ..preview
        },
        0,
        false,
        None,
        false,
    );
    assert_eq!(app.get_detail_watch_label(), text::tr("Start"));
    // Related-title Back is a nested detail return, not a catalog close.
    // Mount the real host before replacing its viewport callbacks below.
    app.show().unwrap();
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
    let source_ids = tracking::current_source_ids("movie", "movie");
    let content = (*app).global::<nova_ui_shared::DetailContent>();
    let offset = Rc::new(std::cell::Cell::new(-840.0_f32));
    let value = offset.clone();
    content.on_scroll_y(move || value.get());
    let value = offset.clone();
    content.on_restore_scroll_y(move |y| value.set(y));
    content.set_synopsis_expanded(true);
    content.set_trailers_expanded(true);
    let related = MetaPreview {
        id: "child".into(),
        type_: "series".into(),
        name: "Child".into(),
        ..Default::default()
    };
    bridge
        .shared
        .lock()
        .unwrap()
        .modal_item
        .as_mut()
        .unwrap()
        .details
        .related = vec![related];
    bridge.detail_extra_picked(2, &serde_json::to_string(&("series", "child")).unwrap());
    assert_eq!(app.get_selected_title(), "Child");
    assert_eq!(app.get_detail_tab(), 0);
    assert!(!content.get_synopsis_expanded());
    offset.set(-420.0);
    let related = MetaPreview {
        id: "grandchild".into(),
        type_: "movie".into(),
        name: "Grandchild".into(),
        ..Default::default()
    };
    bridge
        .shared
        .lock()
        .unwrap()
        .modal_item
        .as_mut()
        .unwrap()
        .details
        .related = vec![related];
    bridge.detail_extra_picked(2, &serde_json::to_string(&("movie", "grandchild")).unwrap());
    assert_eq!(app.get_selected_title(), "Grandchild");
    assert!(bridge.related_detail_back());
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(20));
    assert_eq!(app.get_selected_title(), "Child");
    assert_eq!(offset.get(), -420.0);
    assert!(bridge.related_detail_back());
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(20));
    assert_eq!(offset.get(), -840.0);
    assert_eq!(app.get_selected_title(), "Featured entry");
    assert_eq!(tracking::current_source_ids("movie", "movie"), source_ids);
    assert!(content.get_synopsis_expanded());
    assert!(content.get_trailers_expanded());
    assert!(app.get_modal_visible());
    assert!(!bridge.related_detail_back());
    // Ordinary catalog opens cannot inherit a related-title stack.
    bridge.detail_extra_picked(2, &serde_json::to_string(&("series", "child")).unwrap());
    assert!(bridge.related_detail_back());
    bridge.detail_extra_picked(2, &serde_json::to_string(&("series", "child")).unwrap());
    assert_eq!(
        bridge.shared.lock().unwrap().related_detail_history.len(),
        1
    );
    bridge.open_preview(
        MetaPreview {
            id: "unrelated".into(),
            type_: "movie".into(),
            name: "Unrelated".into(),
            ..Default::default()
        },
        0,
        false,
        None,
        false,
    );
    offset.set(-77.0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(20));
    assert_eq!(
        offset.get(),
        -77.0,
        "a delayed restoration must not scroll a different title"
    );
    assert!(!bridge.related_detail_back());
}

#[test]
fn live_owner_order_preserves_the_selected_addon_pill() {
    let installed = |url: &str, label: &str| Installed {
        url: url.into(),
        label: label.into(),
        enabled: true,
        configure_ok: None,
        manifest: serde_json::from_value(serde_json::json!({
            "id": url, "name": label, "version": "1.0.0",
            "resources": ["stream"], "types": ["movie"], "catalogs": []
        }))
        .unwrap(),
        available: true,
        generation: 0,
    };
    let mut state = Shared {
        installed: vec![installed("b", "Beta"), installed("a", "Alpha")],
        stream_owner_order: vec!["a".into(), "b".into()],
        stream_owner_labels: HashMap::from([
            ("a".into(), "Alpha".into()),
            ("b".into(), "Beta".into()),
        ]),
        stream_addons: vec!["Alpha".into(), "Beta".into()],
        stream_filter: 1,
        ..Default::default()
    };
    refresh_stream_owner_order(&mut state);
    assert_eq!(state.stream_owner_order, ["b", "a"]);
    assert_eq!(state.stream_addons, ["Beta", "Alpha"]);
    assert_eq!(state.stream_filter, 2, "Alpha stays selected after moving");
    state.installed.swap(0, 1);
    refresh_stream_owner_order(&mut state);
    assert_eq!(state.stream_addons, ["Alpha", "Beta"]);
    assert_eq!(state.stream_filter, 1);
}

#[test]
#[cfg(feature = "desktop")]
fn stream_selector_returns_to_its_origin_and_movies_keep_a_watch_action() {
    // Storage and Slint are process-global; isolate this navigation test
    // so its progress fixtures never touch the user's library.
    const ROOT: &str = "NOVA_STREAM_SELECTOR_TEST_ROOT";
    let Some(root) = std::env::var_os(ROOT) else {
        let root = std::env::temp_dir().join(format!(
            "nova-stream-selector-{}-{}",
            std::process::id(),
            nova_config::now_ms()
        ));
        let output = std::process::Command::new(std::env::current_exe().unwrap())
                .env(ROOT, &root)
                .env("XDG_CACHE_HOME", root.join("cache"))
                .args([
                    "--exact",
                    "app::detail::tests::stream_selector_returns_to_its_origin_and_movies_keep_a_watch_action",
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
    bridge.shared.lock().unwrap().modal_item = Some(ModalItem {
        details: Default::default(),
        open_token: Arc::new(()),
        pending_watch_now: None,
        episodes_loading: false,
        id: "movie".into(),
        type_: "movie".into(),
        request_id: "movie".into(),
        videos: vec![],
        season_backdrops: HashMap::new(),
        seasons: vec![],
        season_index: 0,
        episode_page: 0,
        name: "Movie".into(),
        year: "2016".into(),
        poster_url: String::new(),
        background_url: String::new(),
        logo_url: String::new(),
        description: String::new(),
        genres: vec![],
    });
    app.set_modal_visible(true);
    app.set_detail_is_movie(true);
    app.set_kb_active(true);
    // Cumulative publications keep their pending spinner until final,
    // preserve focused identities through ranked insertion/reordering,
    // and isolate addons that happen to share a display label.
    let context = StreamResponseContext {
        request_id: "movie".into(),
        media_type: "movie".into(),
        generation: 1,
        addon: "Same label".into(),
        owner_url: "owner-a".into(),
        owner_generation: 0,
        settings_generation: 0,
        tracks_settings: false,
        cache_hit: false,
    };
    let owned = |owner: &str, id: &str| {
        let mut row = row(owner, id);
        row.addon = "Same label".into();
        row
    };
    {
        let mut state = bridge.shared.lock().unwrap();
        state.stream_generation = 1;
        state.stream_addons = vec!["Same label".into()];
        state.stream_pending = vec!["owner-a".into(), "owner-b".into()];
        state.stream_owner_order = state.stream_pending.clone();
        state.stream_owner_labels = HashMap::from([
            ("owner-a".into(), "Same label".into()),
            ("owner-b".into(), "Same label".into()),
        ]);
    }
    let mut early = context.clone();
    early.owner_url = "owner-b".into();
    early.cache_hit = true;
    bridge.stream_addon_updated(early, vec![owned("owner-b", "other")], true);
    assert_eq!(
        app.get_streams().row_count(),
        1,
        "a cache hit displays before the slower first addon answers"
    );
    assert_eq!(app.get_streams().row_data(0).unwrap().id, "other");
    assert!(app.get_streams_searching());
    bridge.stream_addon_updated(
        context.clone(),
        vec![owned("owner-a", "a"), owned("owner-a", "b")],
        false,
    );
    assert!(app.get_streams_searching());
    assert!(app.get_stream_loading().row_data(0).unwrap());
    assert!(app.get_streams().row_data(0).unwrap().reveal_new);
    app.set_detail_kb_s(0);
    bridge.stream_addon_updated(
        context.clone(),
        vec![
            owned("owner-a", "new"),
            owned("owner-a", "b"),
            owned("owner-a", "a"),
        ],
        false,
    );
    assert_eq!(app.get_detail_kb_s(), 2);
    assert_eq!(app.get_streams().row_data(2).unwrap().id, "a");
    assert!(!app.get_streams().row_data(2).unwrap().reveal_new);
    assert!(app.get_streams().row_data(0).unwrap().reveal_new);
    let mut other_context = context.clone();
    other_context.owner_url = "owner-b".into();
    bridge.stream_addon_updated(other_context, vec![owned("owner-b", "other")], true);
    assert!(app.get_streams_searching());
    bridge.stream_addon_updated(
        context.clone(),
        vec![
            owned("owner-a", "a"),
            owned("owner-a", "new"),
            owned("owner-a", "b"),
        ],
        true,
    );
    assert!(!app.get_streams_searching());
    assert!(!app.get_stream_loading().row_data(0).unwrap());
    assert_eq!(app.get_detail_kb_s(), 0);
    assert_eq!(
        app.get_streams()
            .iter()
            .map(|row| row.id.to_string())
            .collect::<Vec<_>>(),
        ["a", "new", "b", "other"]
    );
    assert_eq!(bridge.shared.lock().unwrap().stream_all.len(), 4);
    let mut cached_context = context.clone();
    cached_context.owner_url = "owner-b".into();
    cached_context.cache_hit = true;
    bridge.stream_addon_updated(
        cached_context.clone(),
        vec![owned("owner-b", "other")],
        true,
    );
    assert_eq!(
        app.get_streams()
            .iter()
            .map(|row| row.id.to_string())
            .collect::<Vec<_>>(),
        ["a", "new", "b", "other"],
        "cached owners retain configured order even with matching addon labels"
    );
    assert_eq!(
        app.get_detail_kb_s(),
        0,
        "cache hits preserve focused identity without promoting an owner"
    );
    bridge.shared.lock().unwrap().stream_filter = 1;
    bridge.apply_stream_filter();
    assert_eq!(
        app.get_streams()
            .iter()
            .map(|row| row.id.to_string())
            .collect::<Vec<_>>(),
        ["a", "new", "b", "other"],
        "selecting an addon preserves its original owner order"
    );
    bridge.shared.lock().unwrap().stream_filter = 0;
    // An installed-order change immediately affects the retained request,
    // without refetching or discarding the focused stream identity.
    let installed = |url: &str| {
        Installed {
            url: url.into(), label: "Same label".into(), enabled: true, configure_ok: None,
            manifest: serde_json::from_value(serde_json::json!({ "id": url, "name": "Same label", "version": "1.0.0", "resources": ["stream"], "types": ["movie"], "catalogs": [] })).unwrap(),
            available: true, generation: 0,
        }
    };
    bridge.shared.lock().unwrap().installed = vec![installed("owner-b"), installed("owner-a")];
    app.set_detail_kb_s(0);
    bridge.apply_stream_filter();
    assert_eq!(
        app.get_streams()
            .iter()
            .map(|row| row.id.to_string())
            .collect::<Vec<_>>(),
        ["other", "a", "new", "b"]
    );
    assert_eq!(app.get_detail_kb_s(), 1);
    bridge.shared.lock().unwrap().installed.swap(0, 1);
    bridge.apply_stream_filter();
    assert_eq!(app.get_streams().row_data(0).unwrap().id, "a");
    bridge.shared.lock().unwrap().installed.clear();
    cached_context.cache_hit = false;
    bridge.stream_addon_updated(cached_context, vec![owned("owner-b", "other")], true);
    app.set_detail_kb_s(2);
    app.set_stream_action_id("b".into());
    app.set_stream_action_open(true);
    bridge.stream_addon_updated(context.clone(), vec![], true);
    assert_eq!(
        app.get_detail_kb_s(),
        0,
        "removed focus clamps to the remaining owner row"
    );
    assert_eq!(app.get_streams().row_data(0).unwrap().id, "other");
    assert!(
        !app.get_stream_action_open(),
        "removed stream actions must close"
    );
    bridge.clear_streams();
    let mut stale_context = context;
    stale_context.cache_hit = true;
    bridge.stream_addon_updated(stale_context, vec![owned("owner-a", "late")], true);
    assert!(
        bridge
            .shared
            .lock()
            .unwrap()
            .stream_cached_owners
            .is_empty()
    );
    assert_eq!(
        app.get_streams().row_count(),
        0,
        "old generations cannot repopulate a closed search"
    );
    // Touch users have no focused stream. A slow, high-priority addon
    // inserting more than one page must not drag them to the old first
    // row's new page through an invisible keyboard cursor.
    app.set_kb_active(false);
    let generation = {
        let mut state = bridge.shared.lock().unwrap();
        state.installed = vec![installed("supernova"), installed("fast")];
        state.stream_owner_order = vec!["supernova".into(), "fast".into()];
        state.stream_owner_labels = HashMap::from([
            ("supernova".into(), "Supernova".into()),
            ("fast".into(), "Fast addon".into()),
        ]);
        state.stream_addons = vec!["Supernova".into(), "Fast addon".into()];
        state.stream_pending = state.stream_owner_order.clone();
        state.stream_page = 0;
        state.stream_generation
    };
    let response = |owner: &str, label: &str| StreamResponseContext {
        request_id: "movie".into(),
        media_type: "movie".into(),
        generation,
        addon: label.into(),
        owner_url: owner.into(),
        owner_generation: 0,
        settings_generation: 0,
        tracks_settings: false,
        cache_hit: false,
    };
    let batch = |owner: &str, label: &str, count: usize| {
        (0..count)
            .map(|i| {
                let mut row = row(owner, &format!("{owner}-{i}"));
                row.addon = label.into();
                row.source = StreamSource::Url(format!("https://example.invalid/{owner}/{i}"));
                row.choice_id = Some(stream_choice_identity(
                    owner,
                    "movie",
                    "movie",
                    &addons::Stream {
                        url: Some(format!("https://example.invalid/{owner}/{i}")),
                        ..Default::default()
                    },
                ));
                row
            })
            .collect()
    };
    bridge.stream_addon_updated(
        response("fast", "Fast addon"),
        batch("fast", "Fast addon", 5),
        true,
    );
    assert_eq!(app.get_streams().row_data(0).unwrap().id, "fast-0");
    bridge.stream_addon_updated(
        response("supernova", "Supernova"),
        batch("supernova", "Supernova", 30),
        false,
    );
    assert_eq!(
        app.get_stream_page(),
        0,
        "touch publication must keep the selected page"
    );
    assert_eq!(app.get_streams().row_data(0).unwrap().id, "supernova-0");
    assert_eq!(app.get_stream_addons().row_data(0).unwrap(), "Supernova");
    // An explicit page choice also remains selected through later batches.
    bridge.stream_page_picked(1);
    bridge.stream_addon_updated(
        response("supernova", "Supernova"),
        batch("supernova", "Supernova", 60),
        true,
    );
    assert_eq!(app.get_stream_page(), 1);
    assert_eq!(app.get_streams().row_data(0).unwrap().id, "supernova-25");
    // Keyboard navigation still follows an actively selected row by ID.
    app.set_kb_active(true);
    app.set_detail_kb_s(25);
    bridge.stream_addon_updated(
        response("supernova", "Supernova"),
        batch("supernova", "Supernova", 10),
        true,
    );
    assert_eq!(app.get_stream_page(), 0);
    assert_eq!(
        app.get_detail_kb_s(),
        14,
        "removed keyboard selection clamps to the last remaining row"
    );
    // One last-used source overrides normal addon priority, while filters,
    // progressive updates and keyboard identity still behave normally.
    let choice = stream_choice_identity(
        "fast",
        "movie",
        "movie",
        &addons::Stream {
            url: Some("https://example.invalid/fast/4".into()),
            ..Default::default()
        },
    );
    // A peer's selection refreshes the open selector without playing it
    // or echoing another selection back into the record owner.
    let owner = nova_sync::local_store().unwrap();
    {
        let mut store = owner.lock().unwrap();
        store.set(
            sync::DOMAIN_LAST_STREAM,
            "selection",
            Some(
                serde_json::json!({
                    "version": 1, "identity": choice, "selected_at": nova_config::now_secs(),
                })
                .to_string(),
            ),
            0,
            2,
        );
        store.save().unwrap();
    }
    let before = owner.lock().unwrap().digest();
    app.set_stream_selector_open(true);
    bridge.sync_apply_and_wait(vec![sync::DOMAIN_LAST_STREAM.into()]);
    assert_eq!(owner.lock().unwrap().digest(), before);
    assert!(
        app.get_streams()
            .iter()
            .any(|row| row.id == "fast-4" && row.last_used)
    );
    assert!(!app.get_player_open());
    app.set_kb_active(false);
    bridge.stream_page_picked(0);
    assert_eq!(app.get_streams().row_data(0).unwrap().id, "fast-4");
    assert!(app.get_streams().row_data(0).unwrap().last_used);
    assert_eq!(
        app.get_streams().iter().filter(|row| row.last_used).count(),
        1
    );
    app.set_kb_active(true);
    app.set_detail_kb_s(1); // supernova-0, not the promoted row
    bridge.stream_addon_updated(
        response("supernova", "Supernova"),
        batch("supernova", "Supernova", 30),
        true,
    );
    assert_eq!(app.get_detail_kb_s(), 1);
    assert_eq!(app.get_streams().row_data(1).unwrap().id, "supernova-0");
    bridge.stream_filter_picked(1);
    assert!(app.get_streams().iter().all(|row| !row.last_used));
    assert_eq!(app.get_streams().row_data(0).unwrap().id, "supernova-0");
    bridge.stream_filter_picked(2);
    assert_eq!(app.get_streams().row_data(0).unwrap().id, "fast-4");
    bridge.stream_filter_picked(0);
    bridge.stream_addon_updated(
        response("fast", "Fast addon"),
        batch("fast", "Fast addon", 4),
        true,
    );
    assert!(
        app.get_streams().iter().all(|row| !row.last_used),
        "missing choices do not invent a row"
    );
    bridge.stream_addon_updated(
        response("fast", "Fast addon"),
        batch("fast", "Fast addon", 5),
        true,
    );
    let (displayed, marks, _) = bridge.compute_stream_view();
    assert_eq!(
        displayed[0].id, "fast-4",
        "later batches promote the returning choice"
    );
    assert!(marks.row(0, &displayed[0]).last_used);
    bridge
        .last_stream
        .remember(choice, nova_config::now_secs() - 7 * 24 * 60 * 60);
    let (displayed, marks, _) = bridge.compute_stream_view();
    assert_eq!(displayed[0].id, "supernova-0");
    assert_eq!(marks.last_used_index, None);
    bridge.clear_streams();
    bridge.refresh_watch_action();
    assert_eq!(app.get_detail_watch_label(), text::tr("Start"));
    bridge.watch_now();
    assert!(app.get_stream_selector_open());
    bridge.stream_selector_back();
    assert!(!app.get_stream_selector_open());
    assert!(app.get_modal_visible());
    bridge.detail_tab_picked(3);
    assert_eq!(app.get_detail_tab(), 0, "movies cannot enter Episodes");
    bridge.shared.lock().unwrap().progress.insert(
        progress_map_key("movie", "movie"),
        EpisodeProgress {
            series_id: "movie".into(),
            episode_id: "movie".into(),
            position_secs: 60.0,
            duration_secs: 120.0,
            ..Default::default()
        },
    );
    bridge.refresh_watch_action();
    assert_eq!(app.get_detail_watch_label(), text::tr("Continue"));

    {
        let mut state = bridge.shared.lock().unwrap();
        let modal = state.modal_item.as_mut().unwrap();
        modal.id = "series".into();
        modal.type_ = "series".into();
        modal.request_id = "series".into();
    }
    app.set_detail_is_movie(false);
    bridge.refresh_watch_action();
    assert_eq!(app.get_detail_watch_label(), text::tr("Start"));
    bridge.watch_now();
    assert!(
        app.get_stream_selector_open(),
        "seasonless titles keep direct streams"
    );
    bridge.stream_selector_back();
    assert_eq!(app.get_detail_tab(), 0);

    // A featured shortcut made while metadata is loading also resolves
    // into the fallback when no addon can provide an episode list.
    let open_token = {
        let mut state = bridge.shared.lock().unwrap();
        let modal = state.modal_item.as_mut().unwrap();
        modal.episodes_loading = true;
        modal.pending_watch_now = Some(WatchNowOrigin::Featured);
        modal.open_token.clone()
    };
    bridge.apply_episode_meta("series".into(), None, false, open_token);
    assert!(app.get_stream_selector_open());
    assert!(app.get_detail_deep_stream());
    assert!(
        bridge
            .shared
            .lock()
            .unwrap()
            .modal_item
            .as_ref()
            .unwrap()
            .pending_watch_now
            .is_none()
    );
    app.set_detail_deep_stream(false);
    bridge.stream_selector_back();

    {
        let mut state = bridge.shared.lock().unwrap();
        let modal = state.modal_item.as_mut().unwrap();
        modal.seasons = vec![1];
        modal.videos = vec![Video {
            id: "series:1:1".into(),
            season: Some(1),
            episode: Some(1),
            name: "Pilot".into(),
            released: Some("2020-01-01".into()),
            ..Default::default()
        }];
    }
    app.set_modal_episodes(true);
    bridge.episode_picked(0);
    assert!(app.get_stream_selector_open());
    assert!(!app.get_episode_context().is_empty());
    bridge.stream_selector_back();
    assert!(!app.get_stream_selector_open());
    assert!(app.get_modal_episodes());
    assert!(app.get_episode_context().is_empty());
    // Playback returns to the episode Continue plays. With none left, the
    // last completed one is the anchor: its season and second page.
    {
        let mut state = bridge.shared.lock().unwrap();
        let modal = state.modal_item.as_mut().unwrap();
        modal.seasons = vec![1, 2, 3];
        for season in [2, 3] {
            modal.videos.extend((1..=120).map(|episode| Video {
                id: format!("series:{season}:{episode}"),
                season: Some(season),
                episode: Some(episode),
                name: format!("Episode {episode}"),
                ..Default::default()
            }));
        }
        state.progress.insert(
            progress_map_key("series", "series:2:57"),
            EpisodeProgress {
                series_id: "series".into(),
                episode_id: "series:2:57".into(),
                watched: true,
                updated_at_secs: 100,
                ..Default::default()
            },
        );
    }
    app.set_episode_filter("Pilot".into());
    let prior_season = app.get_season_combo_idx();
    let prior_page = app.get_episode_page();
    app.set_stream_selector_open(true);
    app.set_episode_context("Pilot".into());
    bridge.stream_selector_back();
    assert_eq!(app.get_season_combo_idx(), prior_season);
    assert_eq!(app.get_episode_page(), prior_page);
    assert_eq!(app.get_episode_filter(), "Pilot");
    assert_eq!(app.get_detail_episode_reveal_request(), 0);
    app.set_stream_selector_open(true);
    app.set_episode_context("Episode 57".into());
    bridge.restore_detail_after_playback();
    assert!(!app.get_stream_selector_open());
    assert_eq!(app.get_season_combo_idx(), 0, "the pilot is up next");
    assert_eq!(app.get_episode_page(), 0);
    assert_eq!(app.get_detail_kb_ep(), 0);
    bridge.shared.lock().unwrap().progress.insert(
        progress_map_key("series", "series:1:1"),
        EpisodeProgress {
            series_id: "series".into(),
            episode_id: "series:1:1".into(),
            watched: true,
            updated_at_secs: 50,
            ..Default::default()
        },
    );
    app.set_stream_selector_open(true);
    app.set_episode_context("Episode 57".into());
    bridge.restore_detail_after_playback();
    assert!(!app.get_stream_selector_open());
    assert_eq!(app.get_season_combo_idx(), 1);
    assert_eq!(app.get_episode_page(), 1);
    assert_eq!(app.get_detail_kb_ep(), 6);
    assert!(app.get_episode_filter().is_empty());
    assert!(app.get_detail_episode_reveal_request() > 0);

    // Mount the real retained shell and exercise its Back callback, not
    // just the backend flag setters. Manual selector cancellation keeps
    // a different season, a filtered second page and its precise offset.
    app.set_animations(false);
    app.set_anim_transitions(false);
    app.show().unwrap();
    let back_bridge = bridge.clone();
    app.on_stream_selector_back(move || back_bridge.stream_selector_back());
    let content = (*app).global::<nova_ui_shared::DetailContent>();
    let settle = || {
        for _ in 0..10 {
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
        }
    };
    for size in [(820, 600), (390, 820)] {
        app.window()
            .set_size(slint::PhysicalSize::new(size.0, size.1));
        bridge.season_picked(2);
        bridge.episode_filter_changed("Episode".into());
        bridge.episode_page_picked(1);
        settle();
        content.invoke_restore_scroll_y(-1300.0);
        settle();
        let offset = content.invoke_scroll_y();
        assert!(offset < -1000.0, "fixture must scroll into the list");
        let first_id = app.get_episode_rows().row_data(0).unwrap().id;
        bridge.episode_picked(56);
        settle();
        assert!(app.get_stream_selector_open());
        content.invoke_dispatch_back();
        settle();
        assert!(!app.get_stream_selector_open());
        assert!(app.get_modal_visible());
        assert!(app.get_modal_episodes());
        assert_eq!(app.get_season_combo_idx(), 2);
        assert_eq!(app.get_episode_page(), 1);
        assert_eq!(app.get_episode_filter(), "Episode");
        assert_eq!(app.get_episode_rows().row_data(0).unwrap().id, first_id);
        assert_eq!(app.get_detail_kb_ep(), 6);
        assert_eq!(app.get_detail_episode_reveal_request(), 0);
        assert!(
            (content.invoke_scroll_y() - offset).abs() < 1.0,
            "selector Back moved the retained episode list from {offset} to {}",
            content.invoke_scroll_y()
        );
    }

    // Keep the following stream-preference fixture on its original season.
    bridge.season_picked(1);
    bridge.episode_filter_changed(SharedString::default());

    // Selection wiring remembers each show independently, then publishes
    // a recommendation for the next episode through the normal row model.
    let series_release = |id: &str, title: &str| {
        let mut stream = row("series-addon", id);
        stream.choice_id = Some(stream_choice_identity(
            "series-addon",
            "anime",
            id,
            &addons::Stream {
                info_hash: Some("a".repeat(40)),
                ..Default::default()
            },
        ));
        stream.card.title = title.into();
        // The fixture has no installed resolver: the ordinary selection
        // is remembered before resolution fails without network work.
        stream.source = StreamSource::Resolver {
            provider_url: "nova-provider://missing-test-provider".into(),
            token: String::new(),
            settings_generation: 0,
            addon_generation: 0,
        };
        stream
    };
    let previous = series_release("previous", "Show.S02E01.1080p.WEB-DL.H264-GROUP");
    {
        let mut state = bridge.shared.lock().unwrap();
        let modal = state.modal_item.as_mut().unwrap();
        modal.type_ = "anime".into();
        modal.request_id = "series:2:1".into();
        state.stream_all = vec![previous.clone()];
        state.stream_addons = vec!["series-addon".into()];
        state.stream_filter = 0;
    }
    bridge.apply_stream_filter();
    bridge.stream_picked(0);
    assert!(
        bridge
            .last_stream
            .series_preference(
                &stream_series_scope("anime", "series").unwrap(),
                nova_config::now_secs()
            )
            .is_some()
    );
    assert!(app.get_streams().row_data(0).unwrap().last_used);
    bridge.episode_picked(1);
    {
        let mut state = bridge.shared.lock().unwrap();
        state.stream_all = vec![
            series_release("other", "Show.S02E02.720p.HDTV.H265-OTHER"),
            series_release("next", "Show.S02E02.1080p.WEB-DL.H264-GROUP"),
        ];
    }
    bridge.apply_stream_filter();
    let recommended = app.get_streams().row_data(0).unwrap();
    assert_eq!(recommended.id, "next");
    assert!(recommended.recommended);
    assert!(!recommended.last_used);
    assert!(
        !app.get_player_open(),
        "recommendation never starts playback"
    );
    bridge
        .shared
        .lock()
        .unwrap()
        .modal_item
        .as_mut()
        .unwrap()
        .type_ = "series".into();
    bridge.apply_stream_filter();
    assert!(
        app.get_streams().iter().all(|row| !row.recommended),
        "same bare ID in another native type must not inherit anime preferences"
    );
    {
        let mut state = bridge.shared.lock().unwrap();
        let modal = state.modal_item.as_mut().unwrap();
        modal.type_ = "anime".into();
        modal.id = "unrelated-series".into();
    }
    bridge.apply_stream_filter();
    assert!(app.get_streams().iter().all(|row| !row.recommended));
    assert_eq!(app.get_streams().row_data(0).unwrap().id, "other");
    {
        let mut state = bridge.shared.lock().unwrap();
        state.modal_item.as_mut().unwrap().id = "series".into();
        state.stream_all.push(previous);
    }
    bridge.apply_stream_filter();
    assert_eq!(app.get_streams().row_data(0).unwrap().id, "previous");
    assert!(app.get_streams().row_data(0).unwrap().last_used);
    assert!(app.get_streams().iter().all(|row| !row.recommended));

    bridge
        .shared
        .lock()
        .unwrap()
        .modal_item
        .as_mut()
        .unwrap()
        .type_ = "series".into();

    // Reopening remembers content choices, never a prior navigation
    // position. Late metadata also respects a tab picked while loading.
    app.set_detail_tab(0);
    app.set_episode_filter("Episode".into());
    app.set_detail_kb_zone(3);
    app.set_detail_kb_top(2);
    app.set_detail_kb_ci(1);
    app.set_detail_kb_s(4);
    bridge.save_detail_snapshot();
    bridge.restore_detail_snapshot("series");
    assert_eq!(app.get_detail_tab(), 0);
    assert_eq!(app.get_episode_filter(), "Episode");
    assert_eq!(app.get_detail_kb_zone(), 0);
    assert_eq!(app.get_detail_kb_top(), 0);
    assert_eq!(app.get_detail_kb_ci(), 2);
    assert_eq!(app.get_detail_kb_ep(), 0);
    assert_eq!(app.get_detail_kb_s(), 0);
    let videos = bridge
        .shared
        .lock()
        .unwrap()
        .modal_item
        .as_ref()
        .unwrap()
        .videos
        .clone();
    bridge.show_episode_picker("series".into(), videos.clone());
    assert_eq!(app.get_season_combo_idx(), 1);
    assert_eq!(app.get_detail_tab(), 0);
    app.set_detail_tab(3);
    bridge.show_episode_picker("series".into(), videos);
    assert_eq!(
        app.get_detail_tab(),
        3,
        "metadata must not reapply the old tab"
    );
    bridge.restore_detail_snapshot("new-series");
    assert_eq!(
        app.get_detail_tab(),
        3,
        "series choose Episodes before mounting"
    );
    assert!(app.get_episode_filter().is_empty());
    app.set_detail_is_movie(true);
    bridge.restore_detail_snapshot("new-movie");
    assert_eq!(app.get_detail_tab(), 0);
    app.set_detail_is_movie(false);
    app.set_detail_tab(3);
    bridge.refresh_episode_rows();
    bridge.episode_picked(0);
    app.set_detail_deep_stream(true);
    bridge.stream_selector_back();
    assert!(!app.get_modal_visible());
    assert!(!app.get_stream_selector_open());
    assert!(bridge.shared.lock().unwrap().modal_item.is_none());
}

#[test]
fn cached_headers_add_poster_urls_without_breaking_older_storage() {
    let old: MetaHeader =
        serde_json::from_str(r#"{"background_url":"https://images.example/backdrop.jpg"}"#)
            .unwrap();
    assert!(old.poster_url.is_empty());
    assert!(old.logo_url.is_empty());
    let fresh = MetaHeader {
        details: Default::default(),
        poster_url: "https://images.example/poster.jpg".into(),
        logo_url: "https://images.example/title-logo.png".into(),
        ..old
    };
    let restored: MetaHeader =
        serde_json::from_str(&serde_json::to_string(&fresh).unwrap()).unwrap();
    assert_eq!(restored, fresh);
}

#[test]
fn metadata_response_must_match_requested_id_and_type() {
    let item: MetaItem = serde_json::from_value(serde_json::json!({
        "id":"provider:show", "type":"series", "name":"Native title"
    }))
    .unwrap();
    assert!(meta_matches_request(&item, "series", "provider:show"));
    assert!(!meta_matches_request(&item, "series", "provider:other"));
    assert!(!meta_matches_request(&item, "movie", "provider:show"));
}

fn row(addon: &str, id: &str) -> StreamUi {
    StreamUi {
        id: id.into(),
        choice_id: None,
        owner_url: addon.into(),
        display: id.into(),
        card: StreamCardText::default(),
        source: StreamSource::Unsupported,
        addon: addon.into(),
        download: None,
    }
}

#[test]
fn series_stream_recommendation_matches_release_family_and_preserves_exact_choice() {
    let release = |owner: &str, id: &str, title: &str| {
        let mut candidate = row(owner, id);
        candidate.choice_id = Some(id.into());
        candidate.source = StreamSource::Url(format!("https://example.invalid/{id}"));
        candidate.card.title = title.into();
        candidate
    };
    let previous = release("addon", "old", "Show.S01E01.1080p.WEB-DL.H264-GROUP");
    let preference = StreamPreference::from_row(&previous);
    let mut candidates = vec![
        release("addon", "other", "Show.S01E02.720p.HDTV.H265-OTHER"),
        release("addon", "family", "Show.S01E02.720p.WEB-DL.H264-GROUP"),
        release("addon", "closest", "Show.S01E02.1080p.WEB-DL.H264-GROUP"),
    ];
    assert_eq!(
        recommended_stream(&candidates, Some("old"), &preference),
        Some(2)
    );
    assert_eq!(
        recommended_stream(&candidates, Some("other"), &preference),
        None,
        "an exact episode selection always takes precedence"
    );
    candidates[2].owner_url = "unrelated-addon".into();
    assert_eq!(recommended_stream(&candidates, None, &preference), Some(1));
    assert_eq!(
        recommended_stream(&candidates[..1], None, &preference),
        None
    );
    let technical = release("addon", "technical", "Show.S01E02.1080p.WEB-DL.H264");
    assert_eq!(
        recommended_stream(&[technical], None, &preference),
        Some(0),
        "a missing group can still match three technical facts"
    );
    let numbered = release("addon", "anime", "Show - 08");
    let numbered_preference = StreamPreference::from_row(&numbered);
    assert_eq!(
        recommended_stream(&[numbered], None, &numbered_preference),
        None,
        "an episode number cannot masquerade as a release group"
    );
    let webdl = release("addon", "plain", "Show WEB-DL");
    let webdl_preference = StreamPreference::from_row(&webdl);
    assert_eq!(
        recommended_stream(&[webdl], None, &webdl_preference),
        None,
        "a source suffix alone cannot masquerade as a release group"
    );
    let mut binge = release("addon", "binge", "Episode title");
    binge.card.binge_group = Some("family-hash".into());
    let binge_preference = StreamPreference::from_row(&binge);
    assert_eq!(
        recommended_stream(&[binge], None, &binge_preference),
        Some(0)
    );
}

#[test]
fn full_stream_snapshots_replace_one_owner_and_keep_ranked_insertions() {
    let mut other = row("other-owner", "other");
    other.addon = "Same label".into();
    let owned = |id: &str| {
        let mut row = row("owner", id);
        row.addon = "Same label".into();
        row
    };
    let mut rows = vec![other, owned("a")];
    replace_stream_snapshot(
        &mut rows,
        "owner",
        vec![owned("new"), owned("b"), owned("a")],
    );
    assert_eq!(
        rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        ["other", "new", "b", "a"]
    );
    replace_stream_snapshot(&mut rows, "owner", vec![owned("a"), owned("b"), owned("b")]);
    assert_eq!(
        rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        ["other", "a", "b"]
    );
    replace_stream_snapshot(&mut rows, "owner", vec![]);
    assert_eq!(
        rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        ["other"]
    );
}

#[test]
fn streams_sort_into_installed_addon_order_keeping_arrival_order() {
    let order = vec!["B".to_string(), "A".to_string()];
    let mut rows = vec![
        row("A", "a1"),
        row("C", "c1"),
        row("B", "b1"),
        row("A", "a2"),
    ];
    sort_streams_by_addon(&mut rows, &order);
    let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    // Installed order (B, then A), unknown addon (C) last, arrival order
    // within an addon preserved.
    assert_eq!(ids, vec!["b1", "a1", "a2", "c1"]);
}

#[test]
fn last_stream_promotes_one_match_after_downloads_without_reordering_the_rest() {
    let mut download = row("", "download:one");
    download.download = Some(DownloadJob::default());
    let mut chosen = row("B", "b2");
    chosen.choice_id = Some("choice".into());
    let duplicate = chosen.clone();
    let mut rows = vec![download, row("A", "a1"), row("B", "b1"), chosen, duplicate];
    promote_last_stream(&mut rows, Some("choice"));
    assert_eq!(
        rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        ["download:one", "b2", "a1", "b1", "b2"]
    );
    promote_last_stream(&mut rows, Some("missing"));
    assert_eq!(rows[0].id, "download:one");
    assert_eq!(rows[1].id, "b2");

    let mut local = row("", "local:one");
    local.source = StreamSource::Local {
        file_id: "one".into(),
    };
    local.choice_id = Some("own".into());
    rows.insert(0, local);
    rows.swap(2, 3);
    promote_last_stream(&mut rows, Some("own"));
    assert_eq!(rows[0].id, "local:one", "own files keep their place");
    promote_last_stream(&mut rows, Some("choice"));
    assert_eq!(rows[2].id, "b2", "after the files of this device");
}
