use super::*;

#[test]
fn pending_queue_stop_uses_control_lane_without_a_native_session() {
    let mut remote = State {
        lookup_in_flight: true,
        snapshot: Some(PlaybackSnapshot {
            ready: true,
            queue: Some(nova_playback_api::QueueStatus {
                profile_id: "default".into(),
                run_id: 7,
                item_key: "item".into(),
                phase: "ready".into(),
                countdown: 0,
                autoplay: true,
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    remote.queued.push_back(Request::QueueStart {
        profile_id: "default".into(),
        item_key: None,
        expected_session: None,
    });
    let old_revision = remote.queue_revision;
    let request = remote.queue_stop_request().unwrap();
    assert!(
        !is_lookup_request(&request),
        "stop must pass an in-flight source lookup"
    );
    assert!(is_lookup_request(&Request::QueueStart {
        profile_id: "default".into(),
        item_key: None,
        expected_session: None
    }));
    assert_eq!(
        request,
        Request::QueueStop {
            profile_id: "default".into(),
            run_id: 7,
            expected_session: None
        }
    );
    assert!(!remote.lookup_in_flight);
    assert_eq!(
        remote.queued.len(),
        1,
        "queued starts cannot run after cancellation"
    );
    assert_ne!(
        remote.queue_revision, old_revision,
        "late lookup snapshots are rejected"
    );
}

#[cfg(feature = "desktop")]
#[test]
fn pending_queue_stop_cancels_intent_and_rejects_previous_run() {
    const ROOT: &str = "NOVA_PENDING_QUEUE_STOP_TEST_ROOT";
    let Some(root) = std::env::var_os(ROOT) else {
        let root = std::env::temp_dir().join(format!(
            "nova-pending-queue-stop-{}-{}",
            std::process::id(),
            nova_config::now_ms()
        ));
        let output=std::process::Command::new(std::env::current_exe().unwrap()).env(ROOT,&root).args(["--exact","app::remote_playback::tests::pending_queue_stop_cancels_intent_and_rejects_previous_run","--nocapture"]).output().unwrap();
        let _ = std::fs::remove_dir_all(root);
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
    let key = r#"["movie","movie-id","movie-id"]"#;
    storage::try_set_str(watch_queue::KEY,&serde_json::json!({"version":2,"entries":[{"type_":"movie","series_id":"movie-id","episode_id":"movie-id","title":"Queued movie","poster_url":"","episode_title":"","season":null,"episode":null}],"order":[key]}).to_string()).unwrap();
    bridge.start_queue(Some(key)).unwrap();
    let (run_id, _) = bridge.queue_run_entry().unwrap();
    let snapshot = bridge.playback_snapshot();
    assert!(
        snapshot.session.is_none(),
        "source lookup has no native session"
    );
    let peer = PeerContext::new("paired".into(), 1, 1, Arc::new(|| true));
    let request = Request::QueueStop {
        profile_id: profiles::current_id(),
        run_id,
        expected_session: None,
    };
    let response = Arc::new(Mutex::new(None));
    let observed = response.clone();
    bridge.receive_playback_request(
        peer.clone(),
        request.clone(),
        Box::new(move |value| *observed.lock().unwrap() = Some(value)),
    );
    assert!(matches!(
        response.lock().unwrap().as_ref(),
        Some(Response::Snapshot(_))
    ));
    assert!(bridge.queue_run_entry().is_none());
    assert!(!app.get_player_open());
    bridge.start_queue(Some(key)).unwrap();
    let (resolving, _) = bridge.queue_run_entry().unwrap();
    let pending = bridge.begin_playback_request();
    assert!(pending.is_current());
    let response = Arc::new(Mutex::new(None));
    let observed = response.clone();
    bridge.receive_playback_request(
        peer.clone(),
        Request::QueueStop {
            profile_id: profiles::current_id(),
            run_id: resolving,
            expected_session: bridge.playback_snapshot().session,
        },
        Box::new(move |value| *observed.lock().unwrap() = Some(value)),
    );
    assert!(matches!(
        response.lock().unwrap().as_ref(),
        Some(Response::Snapshot(_))
    ));
    assert!(!pending.is_current());
    assert!(!bridge.playback_request_is_current(&pending));
    assert!(bridge.queue_run_entry().is_none());
    bridge.start_queue(Some(key)).unwrap();
    let (replacement, _) = bridge.queue_run_entry().unwrap();
    assert_ne!(replacement, run_id);
    let response = Arc::new(Mutex::new(None));
    let observed = response.clone();
    bridge.receive_playback_request(
        peer,
        request,
        Box::new(move |value| *observed.lock().unwrap() = Some(value)),
    );
    assert_eq!(
        response.lock().unwrap().as_ref(),
        Some(&Response::Error(PlaybackError::StaleSession))
    );
    assert_eq!(bridge.queue_run_entry().unwrap().0, replacement);
    bridge.open_preview(
        MetaPreview {
            id: "unrelated".into(),
            type_: "movie".into(),
            name: "Another movie".into(),
            ..Default::default()
        },
        0,
        false,
        None,
        false,
    );
    let unrelated = bridge.begin_playback_request();
    assert!(unrelated.is_current());
    assert!(
        bridge.queue_run_entry().is_none(),
        "an unrelated accepted start cancels a pending queue rather than inheriting its EOF ownership"
    );
}
#[test]
fn offer_display_omits_source_locations_and_credentials() {
    assert_eq!(
        remote_display_text(
            "1080p https://host/video?token=secret\nRelease /private/video.mkv\nBearer credential",
            128
        ),
        "Release"
    );
    assert_eq!(
        remote_display_text(
            "Release https://host/video.mkv C:\\private\\video.mkv magnet:?xt=secret",
            128
        ),
        "Release"
    );
    let text = remote_display_text(&"ž".repeat(200), 127);
    assert!(text.len() <= 127);
    assert!(text.is_char_boundary(text.len()));
}
#[test]
fn current_entities_are_required_even_when_numeric_ids_are_reused() {
    let mut snapshot = PlaybackSnapshot {
        capabilities: PlaybackCapabilities {
            tracks: true,
            secondary_subtitles: true,
            chapters: true,
            bookmarks: true,
            intro_skip: true,
            subtitle_style: true,
            ..Default::default()
        },
        subtitle_tracks: vec![PlaybackTrack {
            id: -2,
            token: "new-addon".into(),
            label: "English".into(),
        }],
        secondary_subtitle_tracks: vec![PlaybackTrack {
            id: 7,
            token: "new-native".into(),
            label: "Croatian".into(),
        }],
        chapters: vec![PlaybackChapter {
            id: "chapter-current".into(),
            label: "Scene".into(),
            time: 30.0,
        }],
        bookmarks: vec![PlaybackBookmark {
            id: "bookmark-current".into(),
            note: "Scene".into(),
            time: 31.0,
        }],
        skip_token: "skip-current".into(),
        ..Default::default()
    };
    assert_eq!(
        validate_remote_action(
            &snapshot,
            PlaybackAction::SelectSubtitleTrackToken("new-addon".into())
        ),
        Ok(PlaybackAction::SelectSubtitleTrack(-2))
    );
    assert_eq!(
        validate_remote_action(
            &snapshot,
            PlaybackAction::SelectSubtitleTrackToken("old-addon".into())
        ),
        Err(PlaybackError::InvalidRequest)
    );
    assert_eq!(
        validate_remote_action(&snapshot, PlaybackAction::SelectSubtitleTrack(-2)),
        Err(PlaybackError::Unsupported)
    );
    assert_eq!(
        validate_remote_action(
            &snapshot,
            PlaybackAction::SelectSecondarySubtitleTrackToken("off".into())
        ),
        Ok(PlaybackAction::SelectSecondarySubtitleTrack(-1))
    );
    assert_eq!(
        validate_remote_action(
            &snapshot,
            PlaybackAction::SeekChapter {
                id: "chapter-old".into()
            }
        ),
        Err(PlaybackError::NotFound)
    );
    assert_eq!(
        validate_remote_action(
            &snapshot,
            PlaybackAction::EditBookmark {
                id: "bookmark-old".into(),
                note: "Keep draft".into()
            }
        ),
        Err(PlaybackError::NotFound)
    );
    assert_eq!(
        validate_remote_action(
            &snapshot,
            PlaybackAction::SkipSegment {
                token: "skip-old".into()
            }
        ),
        Err(PlaybackError::Unsupported)
    );
    assert_eq!(
        validate_remote_action(
            &snapshot,
            PlaybackAction::SetSubtitleStyle {
                control: 0,
                value: f64::INFINITY
            }
        ),
        Err(PlaybackError::InvalidRequest)
    );
    snapshot.capabilities.bookmarks = false;
    assert_eq!(
        validate_remote_action(
            &snapshot,
            PlaybackAction::AddBookmark {
                note: "Scene".into()
            }
        ),
        Err(PlaybackError::Unsupported)
    );
}

#[test]
fn bounded_track_lists_retain_the_selected_choice_and_profile_sessions_never_alias() {
    let rows = (0..100)
        .map(|id| PlaybackTrack {
            id,
            token: format!("t{id}"),
            label: id.to_string(),
        })
        .collect();
    let rows = bounded_tracks(rows, 99);
    assert_eq!(rows.len(), MAX_REMOTE_TRACKS);
    assert_eq!(rows[0].id, 0);
    assert_eq!(rows.last().unwrap().id, 99);
    let mut first_profile = State::default();
    first_profile.begin();
    let mut second_profile = State::default();
    second_profile.begin();
    assert_ne!(first_profile.session, second_profile.session);
    first_profile.ended();
    first_profile.begin();
    assert_ne!(first_profile.session, second_profile.session);
}

#[test]
fn concurrent_lookup_completion_preserves_addon_order_and_completes_once() {
    let row = |addon: &str| {
        (
            StreamUi {
                id: String::new(),
                choice_id: None,
                owner_url: String::new(),
                display: addon.into(),
                card: StreamCardText::default(),
                source: StreamSource::Unsupported,
                addon: addon.into(),
                download: None,
            },
            1,
        )
    };
    let mut batch = RemoteLookupBatch {
        remaining: 3,
        rows: vec![None; 3],
        done: Some(Box::new(|_| {})),
    };
    assert!(batch.push(2, vec![row("third")]).is_none());
    assert!(batch.push(2, vec![row("duplicate")]).is_none());
    assert!(batch.push(0, vec![row("first")]).is_none());
    let (rows, _) = batch.push(1, vec![row("second")]).unwrap();
    assert_eq!(
        rows.iter()
            .map(|(row, _)| row.addon.as_str())
            .collect::<Vec<_>>(),
        ["first", "second", "third"]
    );
    assert!(batch.push(1, vec![]).is_none());
}

fn scene_start() -> SceneStart {
    SceneStart {
        media: MediaIdentity {
            media_type: "series".into(),
            title_id: "show".into(),
            episode_id: "show:1:2".into(),
            ..Default::default()
        },
        position: 137.25,
        offer: "receiver-opaque-offer".into(),
        profile: profiles::active_context(),
    }
}
fn scene_snapshot(sequence: u64) -> PlaybackSnapshot {
    PlaybackSnapshot {
        ready: true,
        session: Some(SessionId {
            epoch: 77,
            sequence,
        }),
        phase: PlaybackPhase::Loading,
        ..Default::default()
    }
}

#[test]
fn saved_scene_binds_exact_start_and_seeks_once_after_dismissing_resume_prompt() {
    // Replacement confirmation retains both the content-bound offer and
    // exact scene, while its CAS session remains the old receiver session.
    let replacement = PendingReplacement {
        token: "confirmation".into(),
        offer: "receiver-opaque-offer".into(),
        session: scene_snapshot(1).session,
        scene: Some(scene_start()),
    };
    let mut waiting = State {
        scene_resume: Some(RemoteSceneResume::new(replacement.scene.unwrap())),
        ..Default::default()
    };
    let mut unrelated = scene_snapshot(90);
    unrelated.capabilities.seek = true;
    assert!(
        waiting.scene_resume_command(&unrelated).is_none(),
        "polling cannot bind a session before Start responds"
    );
    let mut scene = waiting.scene_resume.take().unwrap();
    let mut loading = scene_snapshot(2);
    assert!(!scene.accept_start("unrelated-offer", replacement.session, &loading));
    assert!(scene.session.is_none());
    assert!(!scene.accept_start(&replacement.offer, replacement.session, &scene_snapshot(1)));
    assert!(scene.accept_start(&replacement.offer, replacement.session, &loading));
    let mut state = State {
        scene_resume: Some(scene),
        ..Default::default()
    };
    assert!(state.scene_resume_command(&loading).is_none());
    loading.resume_prompt = true;
    loading.capabilities.resume = true;
    assert_eq!(
        state.scene_resume_command(&loading),
        Some(Request::Command {
            session: loading.session.unwrap(),
            action: PlaybackAction::Resume(false),
        })
    );
    assert!(
        state.scene_resume_command(&loading).is_none(),
        "do not repeat prompt commands"
    );
    loading.resume_prompt = false;
    loading.phase = PlaybackPhase::Playing;
    loading.capabilities.seek = true;
    assert_eq!(
        state.scene_resume_command(&loading),
        Some(Request::Command {
            session: loading.session.unwrap(),
            action: PlaybackAction::SeekAbsolute(137.25),
        })
    );
    assert!(
        state.scene_resume_command(&loading).is_none(),
        "never seek twice"
    );
}

#[test]
fn saved_scene_never_seeks_replaced_session_or_survives_profile_and_engine_changes() {
    let accepted = scene_snapshot(2);
    let pending = || {
        let mut scene = RemoteSceneResume::new(scene_start());
        assert!(scene.accept_start("receiver-opaque-offer", None, &accepted));
        scene
    };
    let mut state = State {
        scene_resume: Some(pending()),
        ..Default::default()
    };
    let mut unrelated = scene_snapshot(3);
    unrelated.capabilities.seek = true;
    assert!(state.scene_resume_command(&unrelated).is_none());
    assert!(state.scene_resume.is_none());
    let mut stale = pending();
    stale.start.profile.epoch = stale.start.profile.epoch.wrapping_add(1);
    state.scene_resume = Some(stale);
    assert!(state.scene_resume_command(&accepted).is_none());
    assert!(state.scene_resume.is_none());
    state.scene_resume = Some(pending());
    let old_generation = state.generation;
    state.invalidate_polling_engine();
    assert_ne!(state.generation, old_generation);
    assert!(state.scene_resume.is_none());
}

#[test]
fn roles_reserve_loading_and_release_after_close() {
    let mut state = State::default();
    assert!(state.can_play_locally());
    state.role = Role::Remote;
    assert!(!state.can_play_locally());
    state.role = Role::Idle;
    state.begin();
    assert_eq!(state.role, Role::Local);
    let first = state.session.unwrap();
    state.ended();
    state.begin();
    assert_ne!(state.session, Some(first));
}
