use super::*;

#[test]
fn completed_and_removed_download_refresh_retained_search_actions() {
    super::super::profile_actions_tests::isolated(
        concat!(
            module_path!(),
            "::completed_and_removed_download_refresh_retained_search_actions"
        ),
        |fixture| {
            let bridge = &fixture.bridge;
            let coordinator = &bridge.downloads;
            let root = temp_root("search-download-actions");
            fs::create_dir_all(&root).unwrap();
            let path = root.join("complete.bin");
            fs::write(&path, b"ready").unwrap();
            install_active(coordinator, "search-job", DownloadPhase::Downloading, false);
            {
                let mut state = coordinator.inner.state();
                let job = state
                    .manifest
                    .jobs
                    .iter_mut()
                    .find(|job| job.id == "search-job")
                    .unwrap();
                job.media_type = "movie".into();
                job.media_id = "search-movie".into();
                job.title = "Needle download".into();
            }
            let app = bridge.app().unwrap();
            app.set_search_text("Needle".into());
            bridge.shared.lock().unwrap().search = "Needle".into();
            app.set_discover_search_open(true);
            bridge.pick_search_scope(0);
            bridge.refresh_local_search("Needle");
            coordinator.finish(
                "search-job".into(),
                Ok(DownloadOutcome {
                    part_path: part_path(&path),
                    path: path.clone(),
                    file_name: "complete.bin".into(),
                    bytes_downloaded: 5,
                    total_bytes: Some(5),
                    bytes_per_second: 0,
                    etag: None,
                    last_modified: None,
                }),
            );
            let has_offline = || {
                bridge
                    .shared
                    .lock()
                    .unwrap()
                    .search_previews
                    .iter()
                    .any(|meta| {
                        meta.extra
                            .get("novaLocalSearchAction")
                            .and_then(|value| value.get("Download"))
                            .is_some()
                    })
            };
            let wait_for = |present| {
                let until = std::time::Instant::now() + Duration::from_secs(15);
                loop {
                    bridge.refresh_unified_search_downloads();
                    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(30));
                    profiles::invoke_account(|| slint::quit_event_loop().unwrap()).unwrap();
                    slint::run_event_loop().unwrap();
                    if has_offline() == present {
                        break;
                    }
                    assert!(
                        std::time::Instant::now() < until,
                        "offline action did not refresh"
                    );
                    std::thread::yield_now();
                }
            };
            wait_for(true);
            coordinator.remove("search-job");
            wait_for(false);
            let _ = fs::remove_dir_all(root);
        },
    );
}

#[test]
fn completed_artifact_observation_tracks_usability_without_changing_manifest() {
    super::super::profile_actions_tests::isolated(
        concat!(
            module_path!(),
            "::completed_artifact_observation_tracks_usability_without_changing_manifest"
        ),
        |fixture| {
            let coordinator = &fixture.bridge.downloads;
            let root = temp_root("artifact-observation");
            fs::create_dir_all(&root).unwrap();
            let path = root.join("complete.bin");
            fs::write(&path, b"ready").unwrap();
            install_active(coordinator, "observed", DownloadPhase::Completed, true);
            {
                let mut state = coordinator.inner.state();
                let job = state
                    .manifest
                    .jobs
                    .iter_mut()
                    .find(|job| job.id == "observed")
                    .unwrap();
                job.media_type = "movie".into();
                job.media_id = "observed-title".into();
                job.artifact_path = Some(path.clone());
            }
            let owner = profiles::ProfileStore::capture();
            let original = serde_json::to_value(coordinator.job("observed").unwrap()).unwrap();
            let before = coordinator.semantic_revision();
            assert!(!coordinator.observe_completed_artifacts(&owner, || true));
            assert!(!coordinator.observe_completed_artifacts(&owner, || true));
            assert_eq!(coordinator.semantic_revision(), before);
            fs::write(&path, b"").unwrap();
            assert!(!coordinator.observe_completed_artifacts(&owner, || false));
            assert_eq!(coordinator.semantic_revision(), before);
            assert!(coordinator.observe_completed_artifacts(&owner, || true));
            assert_eq!(coordinator.semantic_revision(), before + 1);
            assert!(!coordinator.observe_completed_artifacts(&owner, || true));
            fs::write(&path, b"restored").unwrap();
            assert!(coordinator.observe_completed_artifacts(&owner, || true));
            assert_eq!(coordinator.semantic_revision(), before + 2);
            assert_eq!(
                serde_json::to_value(coordinator.job("observed").unwrap()).unwrap(),
                original
            );
            fs::remove_file(&path).unwrap();
            // Change job identity after the off-lock read, before admission.
            let calls = AtomicUsize::new(0);
            assert!(!coordinator.observe_completed_artifacts(&owner, || {
                if calls.fetch_add(1, Ordering::AcqRel) == 2 {
                    coordinator
                        .inner
                        .state()
                        .manifest
                        .jobs
                        .iter_mut()
                        .find(|job| job.id == "observed")
                        .unwrap()
                        .artifact_path = Some(root.join("replacement"));
                }
                true
            }));
            assert_eq!(coordinator.semantic_revision(), before + 2);
            let _ = fs::remove_dir_all(root);
        },
    );
}

fn revisions(coordinator: &DownloadCoordinator) -> (u64, u64, u64) {
    (
        coordinator.revision(),
        coordinator.semantic_revision(),
        coordinator
            .inner
            .planner_invalidations
            .load(Ordering::Acquire),
    )
}

#[test]
fn ui09_projection_snapshot_separates_coherent_bytes_resources_and_structure() {
    let coordinator = DownloadCoordinator::new(temp_root("ui09-coherent-snapshot"));
    coordinator.inner.state().manifest.jobs.clear();
    install_active(&coordinator, "active", DownloadPhase::Resolving, false);
    coordinator.inner.state().manifest.jobs.push(DownloadJob {
        id: "completed".into(),
        phase: DownloadPhase::Completed,
        ..Default::default()
    });
    let initial = coordinator.projection_snapshot(None, 0);
    assert_eq!(initial.jobs.as_ref().unwrap().len(), 2);
    coordinator.update_progress(
        "active",
        DownloadProgress::new(0, None, 100).with_resources(0, 2000),
    );
    let phase = coordinator.projection_snapshot(
        Some(initial.revisions.structure),
        initial.revisions.progress,
    );
    assert!(
        phase.jobs.is_some(),
        "phase transitions require a structural snapshot"
    );
    let base = phase.revisions;
    let writer = coordinator.clone();
    let thread = std::thread::spawn(move || {
        for bytes in 1..=1000 {
            writer.update_progress(
                "active",
                DownloadProgress::new(bytes, None, bytes + 100).with_resources(bytes, 2000),
            );
        }
    });
    for _ in 0..2000 {
        let snapshot = coordinator.projection_snapshot(Some(base.structure), base.progress);
        assert!(
            snapshot.jobs.is_none(),
            "byte-only snapshots must never clone completed jobs"
        );
        assert_eq!(snapshot.revisions.structure, base.structure);
        if let Some(update) = snapshot.transfers.first() {
            assert_eq!(update.id, "active");
            assert_eq!(
                update.bytes_downloaded,
                snapshot.revisions.progress - base.progress
            );
            assert_eq!(update.bytes_per_second, update.bytes_downloaded + 100);
            assert_eq!(
                update.resource_progress,
                Some((update.bytes_downloaded, 2000))
            );
            let job = DownloadJob {
                phase: DownloadPhase::Downloading,
                bytes_downloaded: update.bytes_downloaded,
                bytes_per_second: update.bytes_per_second,
                resource_progress: update.resource_progress,
                ..Default::default()
            };
            assert_eq!(update.status_text(), DownloadCoordinator::status_text(&job));
            assert_eq!(
                update.progress_fraction(),
                DownloadCoordinator::progress_fraction(&job)
            );
        }
    }
    thread.join().unwrap();
    let current = coordinator.projection_snapshot(Some(base.structure), base.progress);
    assert_eq!(current.transfers[0].bytes_downloaded, 1000);
    let idle = coordinator.projection_snapshot(
        Some(current.revisions.structure),
        current.revisions.progress,
    );
    assert!(idle.jobs.is_none() && idle.transfers.is_empty());
    coordinator.pause("active");
    let paused = coordinator.projection_snapshot(Some(base.structure), current.revisions.progress);
    assert!(paused.jobs.is_some());
    assert!(paused.revisions.structure > base.structure);
}

#[test]
fn ui09_independent_cursors_accounting_and_readded_identity_do_not_share_stale_deltas() {
    let coordinator = DownloadCoordinator::new(temp_root("ui09-independent-cursors"));
    coordinator.inner.state().manifest.jobs.clear();
    install_active(&coordinator, "active", DownloadPhase::Downloading, false);
    {
        let mut state = coordinator.inner.state();
        state.manifest.jobs.push(DownloadJob {
            id: "paused".into(),
            phase: DownloadPhase::Paused,
            bytes_downloaded: 10,
            total_bytes: Some(100),
            artifact_path: Some("bundle/file".into()),
            ..Default::default()
        });
        state.manifest.jobs.last_mut().unwrap().offline.manual_keep = false;
    }
    let base = coordinator.projection_snapshot(None, 0).revisions;
    coordinator.update_progress(
        "active",
        DownloadProgress::new(20, None, 30).with_resources(2, 10),
    );
    let fast = coordinator.transfer_snapshot(base.progress);
    assert_eq!(fast.transfers.len(), 1);
    {
        let mut state = coordinator.inner.state();
        let changes = refresh_physical_accounting_with(&mut state.manifest.jobs, |_| 80);
        assert!(changes.numeric && !changes.completed);
        assert_eq!(changes.transfers.len(), 1);
        assert_eq!(changes.transfers[0].phase, DownloadPhase::Paused);
        coordinator.publish_accounting(&mut state, changes);
    }
    let fast_next = coordinator.projection_snapshot(Some(base.structure), fast.revisions.progress);
    assert!(fast_next.jobs.is_none());
    assert_eq!(fast_next.transfers.len(), 1);
    assert_eq!(fast_next.transfers[0].id, "paused");
    assert_eq!(fast_next.transfers[0].bytes_downloaded, 80);
    let slow = coordinator.transfer_snapshot(base.progress);
    assert_eq!(
        slow.transfers.len(),
        2,
        "one consumer cannot drain another consumer's deltas"
    );
    assert!(
        coordinator
            .transfer_snapshot(slow.revisions.progress)
            .transfers
            .is_empty()
    );
    {
        let mut state = coordinator.inner.state();
        state.manifest.jobs.push(DownloadJob {
            id: "done".into(),
            phase: DownloadPhase::Completed,
            bytes_downloaded: 10,
            artifact_path: Some("done/file".into()),
            ..Default::default()
        });
        state.manifest.jobs.last_mut().unwrap().offline.manual_keep = false;
        let changes = refresh_physical_accounting_with(&mut state.manifest.jobs, |_| 100);
        assert!(changes.numeric && changes.completed);
        coordinator.publish_accounting(&mut state, changes);
        assert!(state.transfer_updates.is_empty());
    }
    let changed = coordinator.projection_snapshot(Some(base.structure), slow.revisions.progress);
    assert!(
        changed.jobs.is_some(),
        "completed-byte changes rebuild completed structure"
    );
    let stale = coordinator.transfer_snapshot(0);
    {
        let mut state = coordinator.inner.state();
        state.manifest.jobs.retain(|job| job.id != "active");
        state.active = None;
        coordinator.bump_revision(&mut state);
    }
    install_active(&coordinator, "active", DownloadPhase::Downloading, false);
    {
        let mut state = coordinator.inner.state();
        let job = state
            .manifest
            .jobs
            .iter_mut()
            .find(|job| job.id == "active")
            .unwrap();
        job.media_type = "anime".into();
        job.media_id = "new-owner".into();
        job.request_id = "new-native".into();
        coordinator.bump_revision(&mut state);
    }
    assert_ne!(
        stale.revisions.structure,
        coordinator.semantic_revision(),
        "publication must reject a capture from the old structure"
    );
    let replacement =
        coordinator.projection_snapshot(Some(stale.revisions.structure), stale.revisions.progress);
    assert!(
        replacement
            .jobs
            .as_ref()
            .unwrap()
            .iter()
            .any(|job| job.id == "active" && job.request_id == "new-native")
    );
    assert!(replacement.transfers.is_empty());
    coordinator.update_progress(
        "active",
        DownloadProgress::new(1, None, 2).with_resources(1, 10),
    );
    let fresh = coordinator.projection_snapshot(
        Some(replacement.revisions.structure),
        replacement.revisions.progress,
    );
    assert!(fresh.jobs.is_none());
    assert_eq!(fresh.transfers.len(), 1);
    assert_eq!(fresh.transfers[0].bytes_downloaded, 1);
}

#[test]
fn progress_callbacks_advance_presentation_without_reinvalidating_planning() {
    for torrent in [false, true] {
        let root = temp_root(if torrent {
            "semantic-torrent-progress"
        } else {
            "semantic-http-progress"
        });
        let coordinator = DownloadCoordinator::new(root.clone());
        install_active(&coordinator, "transfer", DownloadPhase::Resolving, false);
        let initial = revisions(&coordinator);
        let update = |bytes| {
            if torrent {
                coordinator.update_torrent_progress(
                    "transfer",
                    TorrentStats {
                        downloaded_bytes: bytes,
                        total_bytes: 20_000,
                        down_bps: bytes + 1,
                        ..Default::default()
                    },
                );
            } else {
                coordinator.update_progress(
                    "transfer",
                    DownloadProgress::new(bytes, Some(20_000), bytes + 1),
                );
            }
        };
        update(0);
        assert_eq!(
            revisions(&coordinator),
            (initial.0 + 1, initial.1 + 1, initial.2 + 1)
        );
        for bytes in 1..=10_000 {
            update(bytes);
        }
        assert_eq!(
            revisions(&coordinator),
            (initial.0 + 10_001, initial.1 + 1, initial.2 + 1)
        );
        assert_eq!(
            coordinator.job("transfer").unwrap().bytes_downloaded,
            10_000
        );
        assert_eq!(
            coordinator.job("transfer").unwrap().phase,
            DownloadPhase::Downloading
        );
        let _ = fs::remove_dir_all(root);
    }
}

#[test]
fn rejected_late_progress_does_not_publish_either_revision() {
    let root = temp_root("semantic-late-progress");
    let coordinator = DownloadCoordinator::new(root.clone());
    install_active(&coordinator, "transfer", DownloadPhase::Downloading, false);
    coordinator.pause("transfer");
    let paused = revisions(&coordinator);
    coordinator.update_progress("transfer", DownloadProgress::new(3, Some(10), 1));
    coordinator.update_torrent_progress("transfer", TorrentStats::default());
    coordinator.update_progress("unknown", DownloadProgress::new(3, Some(10), 1));
    assert_eq!(revisions(&coordinator), paused);
    assert_eq!(
        coordinator.job("transfer").unwrap().phase,
        DownloadPhase::Paused
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn ownership_policy_source_pause_failure_and_removal_still_invalidate_planning() {
    use crate::download::offline::Owner;
    let root = temp_root("semantic-mutations");
    let coordinator = DownloadCoordinator::new(root.clone());
    install_active(&coordinator, "transfer", DownloadPhase::Resolving, false);
    let assert_semantic = |before: (u64, u64, u64)| {
        let after = revisions(&coordinator);
        assert!(after.0 > before.0);
        assert_eq!(after.1 - before.1, after.0 - before.0);
        assert_eq!(after.2 - before.2, after.1 - before.1);
    };
    let owner = Owner {
        profile: "alice".into(),
        policy: "series".into(),
    };
    let before = revisions(&coordinator);
    coordinator.attach_smart_owner("transfer", owner.clone());
    assert_semantic(before);
    let before = revisions(&coordinator);
    coordinator.attach_smart_owner("transfer", owner.clone());
    assert_eq!(
        revisions(&coordinator),
        before,
        "identical ownership is not a mutation"
    );
    coordinator.keep_removed_policy(&owner, true, Some("transfer"));
    assert_semantic(before);
    let before = revisions(&coordinator);
    coordinator.pause("transfer");
    assert_semantic(before);
    let before = revisions(&coordinator);
    coordinator.resume("transfer");
    assert_semantic(before);
    coordinator.inner.state().resolvers.insert(
        "transfer".into(),
        ResolverDownload::for_offline(
            "authority".into(),
            |_, _, _| panic!("fixture must never fetch"),
            Arc::new(|| false),
        ),
    );
    let before = revisions(&coordinator);
    coordinator.cancel_stale_resolvers();
    assert_semantic(before);
    assert_eq!(
        coordinator.job("transfer").unwrap().phase,
        DownloadPhase::Failed
    );
    let before = revisions(&coordinator);
    coordinator.remove("transfer");
    assert_semantic(before);
    assert!(coordinator.job("transfer").is_none());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn transfer_completion_and_failure_keep_semantic_and_planner_revisions_in_step() {
    for success in [false, true] {
        let root = temp_root(if success {
            "semantic-finish-completed"
        } else {
            "semantic-finish-failure"
        });
        let coordinator = DownloadCoordinator::new(root.clone());
        install_active(&coordinator, "transfer", DownloadPhase::Downloading, false);
        let before = revisions(&coordinator);
        let outcome = if success {
            fs::create_dir_all(&root).unwrap();
            let path = root.join("complete.bin");
            fs::write(&path, b"complete").unwrap();
            Ok(DownloadOutcome {
                part_path: part_path(&path),
                path,
                file_name: "complete.bin".into(),
                bytes_downloaded: 8,
                total_bytes: Some(8),
                bytes_per_second: 0,
                etag: None,
                last_modified: None,
            })
        } else {
            Err("injected transfer failure".into())
        };
        coordinator.finish("transfer".into(), outcome);
        let after = revisions(&coordinator);
        assert_eq!(after, (before.0 + 1, before.1 + 1, before.2 + 1));
        assert_eq!(
            coordinator.job("transfer").unwrap().phase,
            if success {
                DownloadPhase::Completed
            } else {
                DownloadPhase::Failed
            }
        );
        let _ = fs::remove_dir_all(root);
    }
}

#[test]
fn ui09_shared_bundle_accounting_preserves_planner_and_admission() {
    use crate::download::offline::{DevicePolicy, Environment, Ledger, Owner, PauseReason};
    use std::collections::BTreeMap;
    const ROOT: &str = "NOVA_UI09_SHARED_ACCOUNTING_ROOT";
    let Some(data_root) = std::env::var_os(ROOT) else {
        let root = temp_root("ui09-shared-accounting");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
                .env(ROOT, &root)
                .args(["--exact", "app::downloads::tests::ui09_shared_bundle_accounting_preserves_planner_and_admission", "--nocapture"])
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
    let data_root = PathBuf::from(data_root);
    storage::init_at(&data_root.join("store"));
    let store = profiles::ProfileStore::for_profile("alice");
    let policy = smart_offline::Policy {
        media_type: "series".into(),
        title_id: "show".into(),
        source_owner: "https://addon.test/manifest.json".into(),
        ..Default::default()
    };
    let owner = Owner {
        profile: store.id().into(),
        policy: serde_json::to_string(&("series", "show")).unwrap(),
    };
    store
        .write(
            smart_offline::KEY,
            &serde_json::to_string(&BTreeMap::from([(owner.policy.clone(), policy.clone())]))
                .unwrap(),
        )
        .unwrap();
    store
        .write(
            &episodes_key("series", "show"),
            &serde_json::to_string(&vec![Video {
                id: "episode".into(),
                season: Some(1),
                episode: Some(1),
                released: Some("2020-01-01T00:00:00Z".into()),
                ..Default::default()
            }])
            .unwrap(),
        )
        .unwrap();
    let device = DevicePolicy {
        enabled_profiles: std::collections::BTreeSet::from([store.id().into()]),
        ..Default::default()
    };
    storage::try_set_str(
        smart_offline::DEVICE_KEY,
        &serde_json::to_string(&device).unwrap(),
    )
    .unwrap();
    smart_offline::set_environment(Environment {
        connected: true,
        wifi_or_ethernet: true,
        unmetered: true,
        charging: true,
    });
    let coordinator = DownloadCoordinator::new(data_root.join("downloads"));
    coordinator.inner.state().manifest.jobs.clear();
    install_active(&coordinator, "active", DownloadPhase::Downloading, false);
    let bundle = coordinator.inner.root.join("bundle");
    fs::create_dir_all(&bundle).unwrap();
    let path = bundle.join("growing.bin");
    fs::write(&path, vec![1; 16384]).unwrap();
    {
        let mut state = coordinator.inner.state();
        let job = &mut state.manifest.jobs[0];
        job.media_type = policy.media_type.clone();
        job.media_id = policy.title_id.clone();
        job.request_id = "episode".into();
        job.source = JobSource::torrent("1111111111111111111111111111111111111111", Some(0));
        job.torrent_directory = Some(bundle.clone());
        job.artifact_path = Some(path.clone());
        job.offline.manual_keep = false;
        job.offline.manual_origin = false;
        job.offline.owners.insert(owner.clone());
        job.offline.source_owner = policy.source_owner.clone();
        job.offline.source_revision = smart_offline::source_revision(&policy, &store);
        job.offline.reserved_bytes = 64 * 1024 * 1024;
        let template = job.clone();
        for id in ["done-a", "done-b"] {
            let mut sibling = template.clone();
            sibling.id = id.into();
            sibling.phase = DownloadPhase::Completed;
            sibling.total_bytes = Some(1024);
            state.manifest.jobs.push(sibling);
        }
    }
    assert_eq!(
        smart_offline::job_pause(&coordinator.job("active").unwrap()),
        None
    );
    let baseline = coordinator.projection_snapshot(None, 0).revisions;
    let planner = coordinator
        .inner
        .planner_invalidations
        .load(Ordering::Acquire);
    let mut cursor = baseline.progress;
    for blocks in 2..=9 {
        fs::write(&path, vec![1; blocks * 16384]).unwrap();
        assert!(coordinator.smart_write_admission("active", 0, 4096));
        let snapshot = coordinator.projection_snapshot(Some(baseline.structure), cursor);
        assert_eq!(snapshot.revisions.structure, baseline.structure);
        assert!(snapshot.jobs.is_none());
        assert_eq!(snapshot.transfers.len(), 1);
        assert_eq!(snapshot.transfers[0].id, "active");
        cursor = snapshot.revisions.progress;
        let state = coordinator.inner.state();
        let physical = crate::torrent::physical_bytes(&bundle);
        assert!(
            state
                .manifest
                .jobs
                .iter()
                .all(|job| job.bytes_downloaded == physical)
        );
        assert_eq!(
            Ledger::from_jobs(&state.manifest.jobs).automatic_bytes,
            physical
        );
        assert_eq!(
            coordinator
                .inner
                .planner_invalidations
                .load(Ordering::Acquire),
            planner
        );
    }
    // Legacy unknown totals display their accounting fallback size: publish
    // the changed presentation through the same structure receipt only.
    coordinator.inner.state().manifest.jobs[1].total_bytes = None;
    fs::write(&path, vec![1; 10 * 16384]).unwrap();
    assert!(coordinator.smart_write_admission("active", 0, 4096));
    let changed = coordinator.projection_snapshot(Some(baseline.structure), cursor);
    assert!(changed.jobs.is_some());
    assert_eq!(changed.revisions.structure, baseline.structure + 1);
    assert_eq!(
        coordinator
            .inner
            .planner_invalidations
            .load(Ordering::Acquire),
        planner
    );
    // Admission still uses conservative physical bytes and rejects a write
    // beyond the reserved peak without modifying the existing bundle.
    let physical = crate::torrent::physical_bytes(&bundle);
    coordinator.inner.state().manifest.jobs[0]
        .offline
        .reserved_bytes = physical + 8192;
    assert!(!coordinator.smart_write_admission("active", 0, 32768));
    assert_eq!(
        coordinator.job("active").unwrap().offline.pause_reason,
        Some(PauseReason::Budget)
    );
    assert_eq!(crate::torrent::physical_bytes(&bundle), physical);
    assert_eq!(
        coordinator
            .inner
            .planner_invalidations
            .load(Ordering::Acquire),
        planner + 1
    );
}

#[test]
fn smart_retry_refreshes_ordinary_sources_and_preserves_current_user_pause() {
    use crate::download::offline::{DevicePolicy, Environment, Owner, PauseReason};
    use std::collections::BTreeMap;
    const ROOT: &str = "NOVA_SMART_SOURCE_RETRY_ROOT";
    let Some(data_root) = std::env::var_os(ROOT) else {
        let root = temp_root("smart-source-retry");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
                .env(ROOT, &root)
                .args(["--exact", "app::downloads::tests::smart_retry_refreshes_ordinary_sources_and_preserves_current_user_pause", "--nocapture"])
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
    let data_root = PathBuf::from(data_root);
    storage::init_at(&data_root.join("store"));
    let store = profiles::ProfileStore::for_profile("alice");
    let policy = smart_offline::Policy {
        media_type: "series".into(),
        title_id: "show".into(),
        source_owner: "https://addon.test/manifest.json".into(),
        ..Default::default()
    };
    let owner = Owner {
        profile: store.id().into(),
        policy: serde_json::to_string(&("series", "show")).unwrap(),
    };
    store
        .write(
            smart_offline::KEY,
            &serde_json::to_string(&BTreeMap::from([(owner.policy.clone(), policy.clone())]))
                .unwrap(),
        )
        .unwrap();
    store
        .write(
            &episodes_key("series", "show"),
            &serde_json::to_string(&vec![Video {
                id: "episode".into(),
                season: Some(1),
                episode: Some(1),
                released: Some("2020-01-01T00:00:00Z".into()),
                ..Default::default()
            }])
            .unwrap(),
        )
        .unwrap();
    let device = DevicePolicy {
        enabled_profiles: std::collections::BTreeSet::from([store.id().into()]),
        ..Default::default()
    };
    storage::try_set_str(
        smart_offline::DEVICE_KEY,
        &serde_json::to_string(&device).unwrap(),
    )
    .unwrap();
    smart_offline::set_environment(Environment {
        connected: true,
        wifi_or_ethernet: true,
        unmetered: true,
        charging: true,
    });
    for torrent in [false, true] {
        let coordinator =
            DownloadCoordinator::new(data_root.join(if torrent { "torrent" } else { "http" }));
        install_active(&coordinator, "blocking", DownloadPhase::Downloading, false);
        let old_source = if torrent {
            JobSource::torrent("1111111111111111111111111111111111111111", Some(0))
        } else {
            JobSource::http("https://example.test/old.mp4")
        };
        let new_source = if torrent {
            JobSource::torrent("2222222222222222222222222222222222222222", Some(0))
        } else {
            JobSource::http("https://example.test/new.mp4")
        };
        let request = |source| NewDownload {
            source,
            source_owner: policy.source_owner.clone(),
            source_revision: smart_offline::source_revision(&policy, &store),
            media_type: policy.media_type.clone(),
            media_id: policy.title_id.clone(),
            request_id: "episode".into(),
            title: "Show".into(),
            year: String::new(),
            display: "Episode.mp4".into(),
            addon: "Addon".into(),
        };
        let id = coordinator
            .smart_admit(
                request(old_source.clone()),
                None,
                owner.clone(),
                Some(65536),
            )
            .unwrap();
        coordinator.pause(&id);
        coordinator.reconcile_smart_owners(
            &HashSet::from([(owner.clone(), "episode".into())]),
            None,
            true,
        );
        assert_eq!(
            coordinator.job(&id).unwrap().offline.pause_reason,
            Some(PauseReason::User)
        );
        coordinator.resume(&id);
        let current = coordinator.job(&id).unwrap();
        assert_eq!(current.phase, DownloadPhase::Queued);
        assert_eq!(current.source, old_source);
        assert!(current.offline.retry_at.is_none());

        coordinator.pause(&id);
        let bob = profiles::ProfileStore::for_profile("bob");
        bob.write(
            smart_offline::KEY,
            &store.read(smart_offline::KEY).unwrap().unwrap(),
        )
        .unwrap();
        bob.write(
            &episodes_key("series", "show"),
            &store
                .read(&episodes_key("series", "show"))
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        if let Some(settings) = store.read("settings").unwrap() {
            bob.write("settings", &settings).unwrap();
        }
        let sibling = Owner {
            profile: bob.id().into(),
            policy: owner.policy.clone(),
        };
        coordinator.attach_smart_owner(&id, sibling.clone());
        store
            .write(
                "settings",
                if torrent {
                    "{\"revision\":2}"
                } else {
                    "{\"revision\":1}"
                },
            )
            .unwrap();
        let shared = coordinator.job(&id).unwrap();
        assert!(smart_offline::source_revision_matches(
            &sibling,
            &shared.offline.source_revision
        ));
        assert_eq!(
            smart_offline::job_source_pause(&shared),
            Some(PauseReason::NeedsSource),
            "disabled Bob cannot lend his matching revision to enabled Alice"
        );
        for enabled in [vec!["alice", "bob"], vec!["bob"]] {
            let mut both = device.clone();
            both.enabled_profiles = enabled.into_iter().map(String::from).collect();
            storage::try_set_str(
                smart_offline::DEVICE_KEY,
                &serde_json::to_string(&both).unwrap(),
            )
            .unwrap();
            assert!(
                smart_offline::job_source_pause(&shared).is_none(),
                "one enabled owner with a matching revision suffices"
            );
        }
        storage::try_set_str(
            smart_offline::DEVICE_KEY,
            &serde_json::to_string(&device).unwrap(),
        )
        .unwrap();
        coordinator.resume(&id);
        let pending = coordinator.job(&id).unwrap();
        assert_eq!(pending.phase, DownloadPhase::Failed);
        assert!(pending.offline.retry_at.is_some_and(|at| at <= now_secs()));
        // The previous worker can still be unwinding when Retry is pressed.
        {
            let mut state = coordinator.inner.state();
            let active = state.active.as_mut().unwrap();
            active.id = id.clone();
            active.cancel.cancel();
        }
        assert_eq!(
            coordinator.smart_admit(
                request(new_source.clone()),
                None,
                owner.clone(),
                Some(65536)
            ),
            Err(PauseReason::Background)
        );
        coordinator.finish(id.clone(), Err("cancelled".into()));
        assert_eq!(coordinator.job(&id).unwrap().phase, DownloadPhase::Failed);
        install_active(
            &coordinator,
            "blocking-next",
            DownloadPhase::Downloading,
            false,
        );
        let refreshed = coordinator
            .smart_admit(
                request(new_source.clone()),
                None,
                owner.clone(),
                Some(65536),
            )
            .unwrap();
        let job = coordinator.job(&refreshed).unwrap();
        assert_eq!(job.phase, DownloadPhase::Queued);
        assert_eq!(job.source, new_source);
        assert_eq!(
            job.offline.source_revision,
            smart_offline::source_revision(&policy, &store)
        );
        assert!(smart_offline::job_pause(&job).is_none());
        if !torrent {
            hls_replacement_respects_physical_quota(&coordinator, &refreshed);
        }
        if torrent {
            assert_ne!(refreshed, id);
            assert!(coordinator.job(&id).is_none());
            assert_eq!(
                job.torrent_directory,
                Some(crate::torrent::download_directory(
                    "2222222222222222222222222222222222222222",
                    &coordinator.inner.root.join("torrents"),
                    None
                ))
            );
        }
        coordinator.remove(&refreshed);
        assert!(coordinator.job(&refreshed).is_none());
        assert_eq!(
            coordinator.smart_admit(request(new_source), None, owner.clone(), Some(65536)),
            Err(PauseReason::Disabled),
            "a lookup completed after manual removal must not recreate the job"
        );
        storage::try_set_str(
            smart_offline::DEVICE_KEY,
            &serde_json::to_string(&device).unwrap(),
        )
        .unwrap();
    }
}

fn hls_replacement_respects_physical_quota(coordinator: &DownloadCoordinator, id: &str) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for _ in 0..5 {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                if socket.read(&mut byte).unwrap() == 0 {
                    break;
                }
                request.push(byte[0]);
            }
            let manifest = String::from_utf8_lossy(&request).starts_with("GET /video.m3u8 ");
            let body = if manifest {
                b"#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\nsegment.ts?new\n#EXTINF:4,\nnext.ts\n#EXT-X-ENDLIST\n".to_vec()
            } else {
                vec![42; 65536]
            };
            let kind = if manifest {
                "application/vnd.apple.mpegurl"
            } else {
                "video/mp2t"
            };
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all(header.as_bytes());
            let _ = socket.write_all(&body);
        }
    });
    let mut job = coordinator.job(id).unwrap();
    let path = job.artifact_path.clone().unwrap();
    let bundle = path.parent().unwrap().join("hls");
    fs::create_dir_all(&bundle).unwrap();
    let old_asset = bundle.join("asset-0.ts");
    fs::write(&old_asset, vec![1; 512 * 1024]).unwrap();
    fs::write(
        bundle.join("asset-0.ts.done"),
        format!("{base}/segment.ts?old\n{}", 512 * 1024),
    )
    .unwrap();
    let retained_part = bundle.join("asset-9.ts.part");
    fs::write(&retained_part, vec![2; 4096]).unwrap();
    let physical = crate::torrent::physical_bytes(path.parent().unwrap());
    coordinator
        .inner
        .state()
        .manifest
        .jobs
        .iter_mut()
        .find(|job| job.id == id)
        .unwrap()
        .offline
        .reserved_bytes = physical + 8192;
    job.source = JobSource::http(format!("{base}/video.m3u8"));
    let client = crate::download::new_http_client().unwrap();
    let transfer = || {
        let token = CancellationToken::new();
        let captured = coordinator.clone();
        let id = id.to_owned();
        token.set_write_admission(Arc::new(move |next, incoming| {
            captured.smart_write_admission(&id, next, incoming)
        }));
        crate::download::download_http_for_job_blocking(&client, &job, &path, token, |_| {})
    };
    assert!(transfer().is_err_and(|error| error.is_cancelled()));
    assert_eq!(fs::read(&old_asset).unwrap(), vec![1; 512 * 1024]);
    assert_eq!(
        fs::metadata(bundle.join("asset-0.ts.part")).unwrap().len(),
        0
    );
    assert_eq!(
        crate::torrent::physical_bytes(path.parent().unwrap()),
        physical
    );
    assert_eq!(
        coordinator.job(id).unwrap().offline.pause_reason,
        Some(crate::download::offline::PauseReason::Budget)
    );
    // With sufficient peak capacity the replacement and next segment both
    // finish; logical progress is not charged a second time after writes.
    coordinator
        .inner
        .state()
        .manifest
        .jobs
        .iter_mut()
        .find(|job| job.id == id)
        .unwrap()
        .offline
        .reserved_bytes = physical + 1024 * 1024;
    assert!(transfer().is_ok());
    assert_eq!(fs::read(&old_asset).unwrap(), vec![42; 65536]);
    assert_eq!(
        fs::read(bundle.join("asset-1.ts")).unwrap(),
        vec![42; 65536]
    );
    assert!(retained_part.exists());
    server.join().unwrap();
}

#[test]
fn hls_replacement_projection_counts_incoming_without_double_counting_progress() {
    let existing = 528384;
    let reservation = 536576;
    assert!(projected_write_bytes(existing, 65536, 65536) > reservation);
    assert_eq!(projected_write_bytes(existing, 65536, 65536), 602112);
    // Normal sequential HTTP/HLS has no retained duplicate presentation.
    assert_eq!(projected_write_bytes(65536, 131072, 65536), 139264);
    assert_eq!(projected_write_bytes(1, 2, 1), 12289);
    assert_eq!(
        projected_write_bytes(u64::MAX, u64::MAX, u64::MAX),
        u64::MAX
    );
}

#[test]
fn removing_rule_keeps_only_completed_files_and_never_promotes_live_auto_work() {
    use crate::download::offline::Owner;
    let owner = Owner {
        profile: "alice".into(),
        policy: "show".into(),
    };
    let sibling = Owner {
        profile: "bob".into(),
        policy: "show".into(),
    };
    for phase in [
        DownloadPhase::Queued,
        DownloadPhase::Resolving,
        DownloadPhase::Downloading,
    ] {
        let coordinator = DownloadCoordinator {
            inner: Arc::new(DownloadInner {
                root: PathBuf::new(),
                state: Mutex::new(DownloadState {
                    manifest: DownloadManifest::default(),
                    active: None,
                    last_persist: Instant::now(),
                    resolvers: HashMap::new(),
                    transfer_structure: 0,
                    transfer_updates: HashMap::new(),
                }),
                next_id: AtomicU64::new(1),
                revision: AtomicU64::new(0),
                semantic_revision: AtomicU64::new(0),
                observed_artifacts: Mutex::new(HashMap::new()),
                #[cfg(test)]
                planner_invalidations: AtomicU64::new(0),
                foreground: AtomicBool::new(true),
            }),
        };
        install_active(&coordinator, "auto", phase, false);
        {
            let mut state = coordinator.inner.state();
            let job = &mut state.manifest.jobs[0];
            job.offline.manual_keep = false;
            job.offline.owners.insert(owner.clone());
        }
        let token = coordinator
            .inner
            .state()
            .active
            .as_ref()
            .unwrap()
            .cancel
            .clone();
        let mut state = coordinator.inner.state();
        let mut completed = DownloadJob::default();
        completed.id = "ready".into();
        completed.phase = DownloadPhase::Completed;
        completed.offline.manual_keep = false;
        completed.offline.owners.insert(owner.clone());
        state.manifest.jobs.push(completed);
        let mut shared = DownloadJob::default();
        shared.id = "shared".into();
        shared.offline.manual_keep = false;
        shared
            .offline
            .owners
            .extend([owner.clone(), sibling.clone()]);
        state.manifest.jobs.push(shared);
        let ids = detach_policy_jobs(&mut state, &owner, true, None);
        assert_eq!(ids, HashSet::from(["auto".into()]));
        assert!(!state.manifest.jobs[0].offline.manual_keep);
        assert!(
            state
                .manifest
                .jobs
                .iter()
                .find(|job| job.id == "ready")
                .unwrap()
                .offline
                .manual_keep
        );
        assert_eq!(
            state
                .manifest
                .jobs
                .iter()
                .find(|job| job.id == "shared")
                .unwrap()
                .offline
                .owners,
            std::collections::BTreeSet::from([sibling.clone()])
        );
        let _pending = coordinator.claim_removals(&mut state, &ids).unwrap();
        drop(state);
        assert!(token.is_cancelled());
        assert!(
            !coordinator.smart_byte_admission("auto", 1),
            "a removed automatic worker cannot bypass policy as manual"
        );
    }
}

#[test]
fn spoiler_download_inventory_hides_source_names_and_uses_safe_missing_metadata_fallbacks() {
    let jobs = ["cached", "show:1:2", "OpaqueSecret"]
        .into_iter()
        .map(|id| DownloadJob {
            id: id.into(),
            media_id: "show".into(),
            media_type: "series".into(),
            request_id: id.into(),
            title: "Safe show".into(),
            display: "SourceSecret".into(),
            file_name: Some("FinaleSecret.mkv".into()),
            total_bytes: Some(512),
            ..Default::default()
        })
        .collect::<Vec<_>>();
    let read = |_: &str, _: &str| {
        Some(vec![Video {
            id: "cached".into(),
            name: "Betrayal title".into(),
            season: Some(1),
            episode: Some(1),
            ..Default::default()
        }])
    };
    let protected = completed_episode_download_rows(jobs.clone(), read, |_| true);
    assert_eq!(
        protected
            .iter()
            .map(|row| row.subtitle.as_str())
            .collect::<Vec<_>>(),
        ["S1 E1", "S1 E2", "Episode"]
    );
    assert!(protected.iter().all(|row| row.title == "Safe show"
        && !row.details.contains("Secret")
        && row.details.contains("512")));
    let revealed = completed_episode_download_rows(jobs, read, |job| job.id != "cached");
    assert!(revealed[0].subtitle.contains("Betrayal title"));
    assert!(revealed[0].subtitle.contains("SourceSecret"));
    assert!(revealed[0].details.contains("FinaleSecret"));
    assert_eq!(revealed[2].subtitle.as_str(), "Episode");
}

#[test]
fn spoiler_download_notification_keeps_counts_and_progress_without_legacy_names() {
    let coordinator = DownloadCoordinator::new(temp_root("spoiler-notification"));
    coordinator.inner.state().manifest.jobs.clear();
    install_active(&coordinator, "active", DownloadPhase::Downloading, false);
    {
        let mut downloads = coordinator.inner.state();
        let job = &mut downloads.manifest.jobs[0];
        job.media_type = "series".into();
        job.media_id = "spoiler-downloads".into();
        job.request_id = "opaque".into();
        job.display = "Secret episode filename.mkv\n1080p".into();
        job.total_bytes = Some(100);
        job.bytes_downloaded = 50;
    }
    let mut state = Shared::default();
    state.cache_settings.spoiler_protection = true;
    let status = || {
        coordinator.background_status(|job| {
            spoiler::notification_hidden(&state, &job.media_type, &job.media_id, &job.request_id)
        })
    };
    let (title, body) = status();
    assert!(title.contains('1'));
    assert!(body.contains("50"));
    assert!(!body.contains("Secret"));
    spoiler::reveal("series", "spoiler-downloads", "opaque");
    assert!(
        !status().1.contains("Secret"),
        "foreground reveal cannot authorize lockscreen metadata"
    );
    Bridge::set_episode_watched_locked(&mut state.progress, "spoiler-downloads", "opaque", true);
    assert!(
        coordinator
            .background_status(|job| spoiler::notification_hidden(
                &state,
                &job.media_type,
                &job.media_id,
                &job.request_id
            ))
            .1
            .contains("Secret episode")
    );
    let _ = fs::remove_dir_all(&coordinator.inner.root);
}

#[test]
fn spoiler_download_notification_redacts_inactive_owner_after_profile_switch() {
    let coordinator = DownloadCoordinator::new(temp_root("spoiler-notification-owner"));
    coordinator.inner.state().manifest.jobs.clear();
    install_active(&coordinator, "owned", DownloadPhase::Downloading, false);
    {
        let mut downloads = coordinator.inner.state();
        let job = &mut downloads.manifest.jobs[0];
        job.media_type = "series".into();
        job.media_id = "show".into();
        job.request_id = "opaque".into();
        job.display = "Secret ending filename.mkv".into();
        job.total_bytes = Some(100);
        job.bytes_downloaded = 25;
        job.offline.manual_keep = false;
        job.offline.owners.insert(crate::download::offline::Owner {
            profile: "alice".into(),
            policy: "alice-show".into(),
        });
    }
    let mut alice = Shared::default();
    alice.cache_settings.spoiler_protection = true;
    let mut bob = Shared::default();
    assert!(!bob.cache_settings.spoiler_protection);
    // Bob's local watch flag cannot authorize Alice's device-wide job.
    Bridge::set_episode_watched_locked(&mut bob.progress, "show", "opaque", true);
    let before = coordinator.background_status(|job| {
        spoiler::download_notification_hidden(
            spoiler::notification_hidden(&alice, &job.media_type, &job.media_id, &job.request_id),
            "alice",
            job,
        )
    });
    let after = coordinator.background_status(|job| {
        spoiler::download_notification_hidden(
            spoiler::notification_hidden(&bob, &job.media_type, &job.media_id, &job.request_id),
            "bob",
            job,
        )
    });
    assert_eq!(before, after);
    assert!(after.0.contains('1'));
    assert!(after.1.contains("25"));
    assert!(!after.1.contains("Secret"));
    coordinator.inner.state().manifest.jobs[0]
        .offline
        .manual_keep = true;
    assert!(
        !coordinator
            .background_status(|job| spoiler::download_notification_hidden(
                spoiler::notification_hidden(&bob, &job.media_type, &job.media_id, &job.request_id),
                "bob",
                job
            ))
            .1
            .contains("Secret"),
        "retaining the file does not authorize an inactive owner's metadata"
    );
    coordinator.inner.state().manifest.jobs[0]
        .offline
        .owners
        .clear();
    assert!(
        coordinator
            .background_status(|job| spoiler::download_notification_hidden(
                spoiler::notification_hidden(&bob, &job.media_type, &job.media_id, &job.request_id),
                "bob",
                job
            ))
            .1
            .contains("Secret"),
        "ordinary local unprotected notifications retain their presentation"
    );
    let _ = fs::remove_dir_all(&coordinator.inner.root);
}

#[test]
fn downloaded_episode_labels_read_each_typed_title_once_per_publication() {
    let jobs = (0..500)
        .map(|index| {
            let mut job = DownloadJob::new(
                format!("label-{index}"),
                JobSource::http("https://example.test/video"),
            );
            job.media_id = if index < 498 { "same-id" } else { "missing" }.into();
            job.media_type = if index == 497 { "anime" } else { "series" }.into();
            job.request_id = "episode".into();
            job
        })
        .collect::<Vec<_>>();
    let mut calls = HashMap::new();
    let rows = completed_episode_download_rows(
        jobs.clone(),
        |kind, id| {
            *calls.entry((kind.to_owned(), id.to_owned())).or_insert(0) += 1;
            (id != "missing").then(|| {
                vec![Video {
                    id: "episode".into(),
                    name: format!("{kind} cached title"),
                    ..Default::default()
                }]
            })
        },
        |_| false,
    );
    assert_eq!(calls.len(), 3);
    assert!(calls.values().all(|count| *count == 1));
    assert_eq!(rows[0].subtitle.as_str(), "series cached title");
    assert_eq!(rows[497].subtitle.as_str(), "anime cached title");
    let refreshed = completed_episode_download_rows(
        jobs,
        |_, _| {
            Some(vec![Video {
                id: "episode".into(),
                name: "New metadata".into(),
                ..Default::default()
            }])
        },
        |_| false,
    );
    assert_eq!(
        refreshed[0].subtitle.as_str(),
        "New metadata",
        "memoization must end with each publication"
    );
}

#[test]
fn delayed_cleanup_cannot_reuse_a_restored_download_identity() {
    const ROOT: &str = "NOVA_REMOVAL_IDENTITY_TEST_ROOT";
    let Some(data_root) = std::env::var_os(ROOT) else {
        let root = temp_root("removal-identity");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .env(ROOT, &root)
            .args([
                "--exact",
                "app::downloads::tests::delayed_cleanup_cannot_reuse_a_restored_download_identity",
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
    let data_root = PathBuf::from(data_root);
    crate::storage::init_at(&data_root.join("store"));
    let root = data_root.join("downloads");
    let id = "download-0000000000000001";
    let path = root.join("http").join(id).join("old.mkv");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"old completed episode").unwrap();
    let mut restored = DownloadJob::new(id, JobSource::http("https://example.test/old"));
    restored.phase = DownloadPhase::Completed;
    restored.artifact_path = Some(path.clone());
    crate::storage::try_set_str(
        DOWNLOADS_KEY,
        &DownloadManifest::new(vec![restored]).to_json().unwrap(),
    )
    .unwrap();
    let coordinator = DownloadCoordinator::new(root);
    let pending = {
        let mut state = coordinator.inner.state();
        coordinator
            .claim_removals(&mut state, &HashSet::from([id.to_owned()]))
            .unwrap()
    };
    assert!(coordinator.job(id).is_none());
    assert!(path.is_file(), "claim leaves filesystem cleanup pending");

    // Occupy the worker slot so this real enqueue stays entirely local.
    install_active(&coordinator, "blocking", DownloadPhase::Downloading, false);
    let replacement_id = coordinator.enqueue(NewDownload {
        source_owner: String::new(),
        source_revision: String::new(),
        media_type: "series".into(),
        media_id: "replacement".into(),
        request_id: "replacement-episode".into(),
        title: "Replacement".into(),
        year: String::new(),
        display: String::new(),
        addon: String::new(),
        source: JobSource::http("https://example.test/new"),
    });
    assert_ne!(replacement_id, id, "pending cleanup still owns the old ID");
    let replacement_path = coordinator
        .job(&replacement_id)
        .unwrap()
        .artifact_path
        .unwrap();
    fs::create_dir_all(replacement_path.parent().unwrap()).unwrap();
    fs::write(&replacement_path, b"new completed episode").unwrap();
    coordinator
        .inner
        .state()
        .manifest
        .jobs
        .iter_mut()
        .find(|job| job.id == replacement_id)
        .unwrap()
        .phase = DownloadPhase::Completed;

    // Old cleanup now runs after the replacement owns completed bytes.
    coordinator.finish_removals(pending);
    assert!(!path.exists());
    assert_eq!(
        fs::read(&replacement_path).unwrap(),
        b"new completed episode"
    );
    assert_eq!(
        coordinator.job(&replacement_id).unwrap().phase,
        DownloadPhase::Completed
    );
    let persisted =
        DownloadManifest::from_json(&crate::storage::try_get_str(DOWNLOADS_KEY).unwrap().unwrap())
            .unwrap();
    assert!(persisted.jobs.iter().any(|job| job.id == replacement_id));
    assert!(!persisted.jobs.iter().any(|job| job.id == id));
}

#[test]
fn queued_watched_cleanup_uses_latest_progress_setting_and_playing_target() {
    let mut state = Shared::default();
    state.download_settings.auto_delete_watched = true;
    for episode in ["a", "b"] {
        Bridge::set_episode_watched_locked(&mut state.progress, "series", episode, true);
    }
    let requested = vec!["a".into(), "b".into(), "unknown".into()];
    // The user reversed one action while cleanup waited for its worker.
    Bridge::set_episode_watched_locked(&mut state.progress, "series", "a", false);
    state.playback = Some(PlaybackTarget {
        series_id: "series".into(),
        episode_id: "b".into(),
        ..Default::default()
    });
    let (episodes, playing) = watched_download_cleanup_targets(&state, "series", &requested);
    assert_eq!(episodes, HashSet::from(["b".into()]));
    assert_eq!(playing.as_deref(), Some("b"));
    state.download_settings.auto_delete_watched = false;
    assert!(
        watched_download_cleanup_targets(&state, "series", &requested)
            .0
            .is_empty()
    );
}

#[test]
fn delete_watched_takes_only_confirmed_watched_files_that_do_not_play() {
    let root = temp_root("delete-watched-claim");
    let coordinator = DownloadCoordinator::new(root.clone());
    let mut state = Shared::default();
    for (id, watched) in [
        ("gone", true),
        ("other", true),
        ("unwatched", false),
        ("playing", true),
    ] {
        let mut job = DownloadJob::new(id, JobSource::http("https://example.test/video"));
        job.media_id = "series".into();
        job.request_id = id.into();
        job.phase = DownloadPhase::Completed;
        coordinator.inner.state().manifest.jobs.push(job);
        Bridge::set_episode_watched_locked(&mut state.progress, "series", id, watched);
    }
    state.playback = Some(PlaybackTarget {
        series_id: "series".into(),
        episode_id: "playing".into(),
        ..Default::default()
    });
    let shared = profile_session::SessionState(profile_session::SessionDirectory::new());
    *shared.lock().unwrap() = state;
    // "other" is watched too, but the question did not name it; "absent"
    // is no download of Nova's.
    let confirmed: HashSet<String> = ["gone", "unwatched", "playing", "absent"]
        .map(String::from)
        .into();
    let busy = coordinator.inner.state();
    assert!(
        coordinator
            .try_claim_confirmed_watched(&shared, &confirmed)
            .is_err(),
        "a busy coordinator is asked again later"
    );
    drop(busy);
    let pending = coordinator
        .try_claim_confirmed_watched(&shared, &confirmed)
        .unwrap()
        .unwrap();
    assert_eq!(
        pending
            .jobs
            .iter()
            .map(|job| job.id.as_str())
            .collect::<Vec<_>>(),
        ["gone"]
    );
    for kept in ["other", "unwatched", "playing"] {
        assert!(coordinator.job(kept).is_some(), "{kept} stays");
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn watched_cleanup_claim_retries_nonblocking_and_observes_new_playback_or_unwatch() {
    const ROOT: &str = "NOVA_ATOMIC_WATCHED_CLAIM_ROOT";
    let Some(data_root) = std::env::var_os(ROOT) else {
        let root = temp_root("atomic-watched-claim-storage");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
                .env(ROOT, &root)
                .args(["--exact", "app::downloads::tests::watched_cleanup_claim_retries_nonblocking_and_observes_new_playback_or_unwatch", "--nocapture"])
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
    let data_root = PathBuf::from(data_root);
    storage::init_at(&data_root);
    let root = data_root.join("downloads");
    let coordinator = DownloadCoordinator::new(root.clone());
    let path = root.join("http/hls/episode.m3u8");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"playlist").unwrap();
    let mut job = DownloadJob::new("hls", JobSource::http("https://example.test/video"));
    job.media_id = "series".into();
    job.request_id = "episode".into();
    job.phase = DownloadPhase::Completed;
    job.artifact_path = Some(path.clone());
    coordinator.inner.state().manifest.jobs.push(job);
    let mut state = Shared::default();
    state.download_settings.auto_delete_watched = true;
    Bridge::set_episode_watched_locked(&mut state.progress, "series", "episode", true);
    let shared = profile_session::SessionState(profile_session::SessionDirectory::new());
    *shared.lock().unwrap() = state;
    let requested = vec!["episode".into()];
    // The IO-owning coordinator is busy: no Shared wait and no claim.
    let busy = coordinator.inner.state();
    assert!(
        coordinator
            .try_claim_watched_removals(&shared, "series", &requested)
            .is_err()
    );
    // Playback began before a retried claim; the playlist must survive.
    shared.lock().unwrap().playback = Some(PlaybackTarget {
        series_id: "series".into(),
        episode_id: "episode".into(),
        ..Default::default()
    });
    drop(busy);
    let busy_profile = shared.lock().unwrap();
    assert!(
        coordinator
            .try_claim_watched_removals(&shared, "series", &requested)
            .is_err(),
        "a busy profile must also retry without waiting"
    );
    drop(busy_profile);
    assert!(
        coordinator
            .try_claim_watched_removals(&shared, "series", &requested)
            .unwrap()
            .is_none()
    );
    assert!(coordinator.job("hls").is_some());
    assert!(path.is_file());
    {
        let mut state = shared.lock().unwrap();
        state.playback = None;
        Bridge::set_episode_watched_locked(&mut state.progress, "series", "episode", false);
    }
    assert!(
        coordinator
            .try_claim_watched_removals(&shared, "series", &requested)
            .unwrap()
            .is_none()
    );
    Bridge::set_episode_watched_locked(
        &mut shared.lock().unwrap().progress,
        "series",
        "episode",
        true,
    );
    let pending = coordinator
        .try_claim_watched_removals(&shared, "series", &requested)
        .unwrap()
        .unwrap();
    assert!(
        coordinator.job("hls").is_none(),
        "claim removes playback authority atomically"
    );
    assert!(path.is_file(), "claim performs no file cleanup");
    assert!(shared.try_lock().is_ok());
    // Execution must persist the current manifest, including newer jobs.
    let mut later = DownloadJob::new("later", JobSource::http("https://example.test/later"));
    later.phase = DownloadPhase::Completed;
    coordinator.inner.state().manifest.jobs.push(later);
    coordinator.finish_removals(pending);
    assert!(!path.exists());
    let persisted =
        DownloadManifest::from_json(&crate::storage::get_str(DOWNLOADS_KEY).unwrap()).unwrap();
    assert_eq!(
        persisted
            .jobs
            .iter()
            .map(|job| job.id.as_str())
            .collect::<Vec<_>>(),
        ["later"]
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn bulk_watched_cleanup_batches_manifest_and_preserves_playing_hls_and_other_titles() {
    let root = temp_root("bulk-watched-cleanup");
    let coordinator = DownloadCoordinator::new(root.clone());
    for (id, episode, series, extension) in [
        ("a", "a", "series", "mkv"),
        ("b", "b", "series", "mkv"),
        ("c", "c", "series", "m3u8"),
        ("other", "a", "other-series", "mkv"),
    ] {
        let path = root
            .join("http")
            .join(id)
            .join(format!("episode.{extension}"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"episode artifact").unwrap();
        let mut job = DownloadJob::new(id, JobSource::http("https://example.test/video"));
        job.media_id = series.into();
        job.request_id = episode.into();
        job.phase = DownloadPhase::Completed;
        job.artifact_path = Some(path);
        coordinator.inner.state().manifest.jobs.push(job);
    }
    let revision = coordinator.revision();
    assert!(coordinator.remove_for_watched_episodes(
        "series",
        &HashSet::from(["a".into(), "b".into(), "c".into()]),
        Some("c")
    ));
    assert_eq!(
        coordinator.revision(),
        revision + 1,
        "one bulk manifest mutation"
    );
    assert_eq!(
        coordinator
            .jobs()
            .iter()
            .map(|job| job.id.as_str())
            .collect::<Vec<_>>(),
        ["c", "other"]
    );
    assert!(!root.join("http/a").exists());
    assert!(!root.join("http/b").exists());
    assert!(root.join("http/c/episode.m3u8").is_file());
    assert!(root.join("http/other/episode.mkv").is_file());
    let _ = fs::remove_dir_all(root);
}

fn completed_intro_fixture(
    name: &str,
) -> (
    DownloadCoordinator,
    DownloadJob,
    DownloadIntroTimings,
    PathBuf,
) {
    let root = temp_root(name);
    let coordinator = DownloadCoordinator::new(root.clone());
    let path = root.join("http/intro/episode.mkv");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"downloaded episode").unwrap();
    let mut job = DownloadJob::new("intro", JobSource::http("https://example.test/episode"));
    job.phase = DownloadPhase::Completed;
    job.artifact_path = Some(path.clone());
    let timings = DownloadIntroTimings::capture(
        &path,
        1_440_000,
        vec![crate::download::DownloadIntroSegment {
            kind: 0,
            start_ms: 10_000,
            end_ms: 100_000,
            prompt_only: false,
            confidence_percent: None,
        }],
    )
    .unwrap();
    coordinator.inner.state().manifest.jobs = vec![job.clone()];
    (coordinator, job, timings, root)
}

#[test]
fn downloaded_intro_upgrades_cache_and_removal_rejects_late_publication() {
    let (coordinator, snapshot, timings, root) = completed_intro_fixture("intro-removal");
    assert!(coordinator.cached_intro(&snapshot).is_none());
    assert!(coordinator.retain_intro(&snapshot, timings.clone()));
    assert_eq!(coordinator.cached_intro(&snapshot), Some(timings.clone()));
    let manifest = coordinator.inner.state().manifest.to_json().unwrap();
    assert!(
        DownloadManifest::from_json(&manifest)
            .unwrap()
            .jobs
            .iter()
            .any(|job| job.intro_timings.is_some())
    );
    coordinator.remove(&snapshot.id);
    assert!(!snapshot.artifact_path.as_ref().unwrap().exists());
    assert!(coordinator.cached_intro(&snapshot).is_none());
    assert!(!coordinator.retain_intro(&snapshot, timings));
    assert!(coordinator.job(&snapshot.id).is_none());
    assert!(
        !coordinator
            .inner
            .state()
            .manifest
            .to_json()
            .unwrap()
            .contains("intro_timings")
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn downloaded_intro_rejects_reused_identity_phase_and_artifact_changes() {
    let (coordinator, snapshot, timings, root) = completed_intro_fixture("intro-stale");
    for change in 0..4 {
        let mut replacement = snapshot.clone();
        match change {
            0 => replacement.created_at += 1,
            1 => replacement.source = JobSource::http("https://example.test/replacement"),
            2 => replacement.phase = DownloadPhase::Paused,
            _ => replacement.artifact_path = Some(root.join("replacement.mkv")),
        }
        coordinator.inner.state().manifest.jobs = vec![replacement];
        assert!(!coordinator.retain_intro(&snapshot, timings.clone()));
        assert!(coordinator.cached_intro(&snapshot).is_none());
        assert!(
            coordinator
                .job(&snapshot.id)
                .unwrap()
                .intro_timings
                .is_none()
        );
    }
    coordinator.inner.state().manifest.jobs = vec![snapshot.clone()];
    std::fs::write(
        snapshot.artifact_path.as_ref().unwrap(),
        b"a different encode with a new size",
    )
    .unwrap();
    assert!(!coordinator.retain_intro(&snapshot, timings));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn cancelled_successful_download_does_not_publish_completed_or_revive_removed_job() {
    let coordinator = DownloadCoordinator::new(temp_root("intro-cancel-finish"));
    coordinator.inner.state().manifest.jobs.clear();
    install_active(&coordinator, "cancelled", DownloadPhase::Downloading, false);
    let path = coordinator.inner.root.join("http/cancelled/episode.mkv");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"finished bytes").unwrap();
    let outcome = DownloadOutcome {
        path: path.clone(),
        part_path: part_path(&path),
        file_name: "episode.mkv".into(),
        bytes_downloaded: 14,
        total_bytes: Some(14),
        bytes_per_second: 0,
        etag: None,
        last_modified: None,
    };
    coordinator.pause("cancelled");
    coordinator.finish("cancelled".into(), Ok(outcome.clone()));
    assert_eq!(
        coordinator.job("cancelled").unwrap().phase,
        DownloadPhase::Paused
    );
    install_active(&coordinator, "removed", DownloadPhase::Downloading, false);
    coordinator.remove("removed");
    coordinator.finish("removed".into(), Ok(outcome));
    assert!(coordinator.job("removed").is_none());
    assert!(coordinator.inner.state().active.is_none());
    std::fs::remove_dir_all(&coordinator.inner.root).unwrap();
}

#[test]
fn page_removal_requires_confirmation_for_current_completion_state() {
    let coordinator = DownloadCoordinator::new(temp_root("page-removal-confirmation"));
    let path = coordinator.inner.root.join("http/completed/episode.mkv");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"offline file").unwrap();
    coordinator.inner.state().manifest.jobs = vec![
        DownloadJob {
            id: "completed".into(),
            phase: DownloadPhase::Completed,
            artifact_path: Some(path.clone()),
            ..Default::default()
        },
        DownloadJob {
            id: "transfer".into(),
            phase: DownloadPhase::Paused,
            ..Default::default()
        },
    ];
    // A stale cancel callback after worker completion cannot delete files.
    assert!(!coordinator.remove_from_page("completed", false));
    assert!(path.exists());
    assert!(!coordinator.remove_from_page("transfer", true));
    assert!(!coordinator.remove_from_page("missing", true));
    assert!(coordinator.remove_from_page("completed", true));
    assert!(!path.exists());
    assert!(coordinator.job("completed").is_none());
    assert!(coordinator.job("transfer").is_some());
    assert!(!coordinator.remove_from_page("completed", true));
    assert!(coordinator.remove_from_page("transfer", false));
    fs::remove_dir_all(&coordinator.inner.root).unwrap();
}

#[test]
fn job_status_exposes_progress_and_action() {
    let mut job = DownloadJob::new("job-1", JobSource::http("https://cdn.example/movie.mp4"));
    job.display = "Addon\nMovie 1080p".into();
    job.phase = DownloadPhase::Downloading;
    job.bytes_downloaded = 512;
    job.total_bytes = Some(1024);
    job.bytes_per_second = 2048;
    let status = DownloadCoordinator::status_text(&job);
    assert!(status.contains("50%"));
    assert!(status.contains("2.0 KiB/s"));
    assert_eq!(DownloadCoordinator::action_kind(&job), 1);
    assert_eq!(DownloadCoordinator::action_label(&job), "Pause download");
    assert!((DownloadCoordinator::progress_fraction(&job) - 0.5).abs() < 0.001);
    job.total_bytes = None;
    job.resource_progress = Some((3, 12));
    assert!(DownloadCoordinator::status_text(&job).contains("25%"));
    assert_eq!(DownloadCoordinator::progress_fraction(&job), 0.25);
}

#[test]
fn resolver_download_identity_survives_generations_and_separates_results_and_owners() {
    let stream: addons::Stream = serde_json::from_value(serde_json::json!({
        "url": "https://fixture.example/file.mp4"
    }))
    .unwrap();
    let owner = "nova://supernova";
    let request = "tt123:2:3";
    let stable = nova_providers::stable_stream_identity(owner, request, &stream);
    let first = resolver_download_source(&format!("1:{stable}")).unwrap();
    let reloaded = resolver_download_source(&format!("99:{stable}")).unwrap();
    assert_eq!(first, reloaded);
    let manifest = DownloadManifest::new(vec![DownloadJob::new("existing-job", first.clone())]);
    assert_eq!(
        manifest
            .jobs
            .iter()
            .filter(|job| job.source == reloaded)
            .count(),
        1
    );
    let changed: addons::Stream = serde_json::from_value(serde_json::json!({
        "url": "https://fixture.example/other.mp4"
    }))
    .unwrap();
    for different in [
        nova_providers::stable_stream_identity(owner, request, &changed),
        nova_providers::stable_stream_identity("nova://other-owner", request, &stream),
        nova_providers::stable_stream_identity(owner, "tt123:2:4", &stream),
    ] {
        assert_ne!(
            first,
            resolver_download_source(&format!("2:{different}")).unwrap()
        );
    }
    assert!(resolver_download_source("1:https://private.example/?token=secret").is_none());
    assert!(resolver_download_source("invalid:stream-short").is_none());
}

#[test]
fn headless_windows_leave_resolver_smart_downloads_for_the_app() {
    let owner = crate::download::offline::Owner {
        profile: "default".into(),
        policy: "rule".into(),
    };
    let mut resolver = DownloadJob::new(
        "resolver",
        JobSource::http(format!("{RESOLVER_DOWNLOAD_PREFIX}stream-id")),
    );
    // New jobs default to manual keep; a smart owner makes them automatic.
    resolver.offline.manual_keep = false;
    resolver.offline.owners.insert(owner.clone());
    let mut plain = DownloadJob::new("plain", JobSource::http("https://example.com/a.mkv"));
    plain.offline.manual_keep = false;
    plain.offline.owners.insert(owner);
    let mut manual = resolver.clone();
    manual.offline.manual_keep = true;
    assert!(headless_deferred(false, &resolver));
    assert!(!headless_deferred(true, &resolver), "the app runs them");
    assert!(!headless_deferred(false, &plain), "ordinary HTTP resumes");
    assert!(
        !headless_deferred(false, &manual),
        "manual jobs are not smart work"
    );
}

#[test]
fn resolver_restart_requires_selection_but_keeps_completed_offline_file() {
    let root = temp_root("resolver-restart");
    let artifact = root.join("http/completed/movie.mp4");
    std::fs::create_dir_all(artifact.parent().unwrap()).unwrap();
    std::fs::write(&artifact, b"offline").unwrap();
    let mut incomplete = DownloadJob::new(
        "pending",
        JobSource::http(format!("{RESOLVER_DOWNLOAD_PREFIX}stable-id")),
    );
    incomplete.request_id = "tt123:2:3".into();
    incomplete.phase = DownloadPhase::Downloading;
    let mut completed = incomplete.clone();
    completed.id = "completed".into();
    completed.phase = DownloadPhase::Completed;
    completed.artifact_path = Some(artifact);
    let mut manifest = DownloadManifest::new(vec![incomplete, completed]);
    normalize_manifest(&mut manifest, &root);
    assert_eq!(manifest.jobs[0].phase, DownloadPhase::Failed);
    assert_eq!(manifest.jobs[0].error.as_deref(), Some(RESOLVER_RESELECT));
    assert_eq!(manifest.jobs[0].request_id, "tt123:2:3");
    assert_eq!(manifest.jobs[1].phase, DownloadPhase::Completed);
    let json = manifest.to_json().unwrap();
    assert!(!json.contains("https://"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn resolver_owner_invalidation_cancels_active_without_persisting_token() {
    let root = temp_root("resolver-owner");
    let coordinator = DownloadCoordinator::new(root.clone());
    install_active(&coordinator, "private", DownloadPhase::Resolving, false);
    let current = Arc::new(AtomicBool::new(true));
    let check = current.clone();
    {
        let mut state = coordinator.inner.state();
        state.manifest.jobs[0].source =
            JobSource::http(format!("{RESOLVER_DOWNLOAD_PREFIX}stream-id"));
        state.resolvers.insert(
            "private".into(),
            ResolverDownload {
                token: "runtime-only-private-token".into(),
                resolve: Arc::new(|_, _, _| {
                    panic!("owner invalidation test must not start resolver transport")
                }),
                is_current: Arc::new(move || check.load(Ordering::Acquire)),
            },
        );
        assert!(
            !state
                .manifest
                .to_json()
                .unwrap()
                .contains("runtime-only-private-token")
        );
    }
    coordinator.cancel_stale_resolvers();
    assert!(
        !coordinator
            .inner
            .state()
            .active
            .as_ref()
            .unwrap()
            .cancel
            .is_cancelled()
    );
    current.store(false, Ordering::Release);
    coordinator.cancel_stale_resolvers();
    let state = coordinator.inner.state();
    assert!(state.active.as_ref().unwrap().cancel.is_cancelled());
    assert_eq!(state.manifest.jobs[0].phase, DownloadPhase::Failed);
    assert_eq!(
        state.manifest.jobs[0].error.as_deref(),
        Some(RESOLVER_RESELECT)
    );
    drop(state);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn completed_job_status_keeps_filename() {
    let mut job = DownloadJob::new("job-2", JobSource::torrent("hash", Some(1)));
    job.file_name = Some("movie.mkv".into());
    job.phase = DownloadPhase::Completed;
    assert_eq!(DownloadCoordinator::status_text(&job), "Downloaded");
    assert_eq!(
        DownloadCoordinator::action_label(&job),
        "Play downloaded file"
    );
}

fn temp_root(name: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "nova-downloads-test-{name}-{}-{stamp}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn long_http_labels_use_stable_hash_paths_with_readable_job_metadata() {
    let root = temp_root("long-http-name");
    let label = format!("{}.mkv", "ć".repeat(300));
    let mut job = DownloadJob::new(
        "download-long",
        JobSource::http("https://cdn.example/video.mkv"),
    );
    job.title = "Readable episode title".into();
    job.display = label.clone();
    job.file_name = Some(job_file_name(&job));
    assert_eq!(job.file_name.as_ref().unwrap().len(), 240);
    let destination = http_job_destination(&root, &job);
    assert!(destination.file_name().unwrap().len() < 100);
    assert_eq!(destination.extension().unwrap(), "mkv");
    assert!(resume_sidecar(&destination).file_name().unwrap().len() <= 255);
    let restored: DownloadJob =
        serde_json::from_str(&serde_json::to_string(&job).unwrap()).unwrap();
    assert_eq!(http_job_destination(&root, &restored), destination);
    assert_eq!(restored.title, "Readable episode title");
    assert_eq!(restored.display, label);
    let directory = destination.parent().unwrap();
    std::fs::create_dir_all(directory).unwrap();
    let old_partial = part_path(directory.join(job.file_name.as_ref().unwrap()));
    std::fs::write(&old_partial, b"downloaded bytes").unwrap();
    migrate_legacy_http_partial(&job, &destination).unwrap();
    assert_eq!(
        std::fs::read(part_path(&destination)).unwrap(),
        b"downloaded bytes"
    );
    assert!(!old_partial.exists());
    migrate_legacy_http_partial(&restored, &destination).unwrap();
    assert_eq!(
        std::fs::read(part_path(&destination)).unwrap(),
        b"downloaded bytes"
    );
    let completed = directory.join(job.file_name.as_ref().unwrap());
    std::fs::write(&completed, b"completed old artifact").unwrap();
    job.phase = DownloadPhase::Completed;
    job.artifact_path = Some(completed.clone());
    assert_eq!(http_job_destination(&root, &job), completed);
    assert!(artifact_is_valid(&job, &root));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn legacy_http_destinations_and_partial_validators_remain_compatible() {
    let root = temp_root("legacy-http-name");
    let directory = root.join("http/download-legacy");
    std::fs::create_dir_all(&directory).unwrap();
    let mut job = DownloadJob::new(
        "download-legacy",
        JobSource::http("https://cdn.example/movie.mp4"),
    );
    job.file_name = Some("movie.mp4".into());
    let legacy = directory.join("movie.mp4");
    assert_eq!(http_job_destination(&root, &job), legacy);
    std::fs::write(&legacy, b"completed legacy file").unwrap();
    job.artifact_path = Some(legacy.clone());
    job.phase = DownloadPhase::Completed;
    assert!(artifact_is_valid(&job, &root));
    assert_eq!(http_job_destination(&root, &job), legacy);
    // Exercise the migration pair independently: both files must retain
    // their contents if a future saved destination needs a new basename.
    std::fs::write(part_path(&legacy), b"partial").unwrap();
    std::fs::write(resume_sidecar(&legacy), b"validator identity").unwrap();
    let hashed = directory.join(artifact_filename(&job.id, "movie.mp4"));
    migrate_legacy_http_partial(&job, &hashed).unwrap();
    assert_eq!(std::fs::read(part_path(&hashed)).unwrap(), b"partial");
    assert_eq!(
        std::fs::read(resume_sidecar(&hashed)).unwrap(),
        b"validator identity"
    );
    assert!(
        legacy.is_file(),
        "completed legacy artifact must remain unchanged"
    );
    assert!(!part_path(&legacy).exists());
    assert!(!resume_sidecar(&legacy).exists());
    // Never replace a body/validator already belonging to a resumed job.
    std::fs::write(part_path(&legacy), b"old partial").unwrap();
    std::fs::write(resume_sidecar(&legacy), b"old validator").unwrap();
    migrate_legacy_http_partial(&job, &hashed).unwrap();
    assert_eq!(std::fs::read(part_path(&hashed)).unwrap(), b"partial");
    assert_eq!(
        std::fs::read(resume_sidecar(&hashed)).unwrap(),
        b"validator identity"
    );
    assert_eq!(std::fs::read(part_path(&legacy)).unwrap(), b"old partial");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn partial_migration_copy_fallback_and_stale_siblings_never_overwrite() {
    let root = temp_root("http-migration-copy");
    let directory = root.join("http/download-copy");
    std::fs::create_dir_all(&directory).unwrap();
    let mut job = DownloadJob::new(
        "download-copy",
        JobSource::http("https://cdn.example/movie.mp4"),
    );
    job.file_name = Some("old.mp4".into());
    let legacy = directory.join("old.mp4");
    let destination = directory.join(artifact_filename(&job.id, "movie.mp4"));
    std::fs::write(part_path(&legacy), b"original body").unwrap();
    std::fs::write(resume_sidecar(&legacy), b"original validator").unwrap();
    std::fs::write(resume_sidecar(&destination), b"existing validator").unwrap();
    migrate_legacy_http_partial(&job, &destination).unwrap();
    assert!(!part_path(&destination).exists());
    assert_eq!(std::fs::read(part_path(&legacy)).unwrap(), b"original body");
    assert_eq!(
        std::fs::read(resume_sidecar(&legacy)).unwrap(),
        b"original validator"
    );
    assert_eq!(
        std::fs::read(resume_sidecar(&destination)).unwrap(),
        b"existing validator"
    );
    // Exercise the fallback directly, regardless of the test filesystem's
    // hard-link support. create_new preserves an already-owned body.
    assert!(copy_file_no_replace(&part_path(&legacy), &part_path(&destination)).unwrap());
    assert!(!copy_file_no_replace(&resume_sidecar(&legacy), &part_path(&destination)).unwrap());
    assert_eq!(
        std::fs::read(part_path(&destination)).unwrap(),
        b"original body"
    );
    assert_eq!(std::fs::read(part_path(&legacy)).unwrap(), b"original body");
    migrate_legacy_http_partial(&job, &destination).unwrap();
    assert_eq!(
        std::fs::read(resume_sidecar(&destination)).unwrap(),
        b"existing validator"
    );
    let rollback = directory.join("rollback.part");
    assert!(copy_file_no_replace(&directory.join("missing-source"), &rollback).is_err());
    assert!(!rollback.exists());
    assert!(copy_file_no_replace(&directory, &rollback).is_err());
    assert!(
        !rollback.exists(),
        "failed stream copy must remove its new file"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn removing_hls_episode_leaves_no_bundle_or_partial_data() {
    for completed in [false, true] {
        let root = temp_root("remove-hls");
        let coordinator = DownloadCoordinator::new(root.clone());
        let dir = root.join("http/download-hls");
        let bundle = dir.join("hls");
        std::fs::create_dir_all(&bundle).unwrap();
        for name in [
            "playlist-1.m3u8",
            "asset-0.ts",
            "asset-0.ts.done",
            "asset-1.ts.part",
            "asset-2.key",
            "asset-3.vtt",
        ] {
            std::fs::write(bundle.join(name), b"data").unwrap();
        }
        let mut job = DownloadJob::new(
            "download-hls",
            JobSource::http("https://provider.example/master.m3u8"),
        );
        if completed {
            job.phase = DownloadPhase::Completed;
            let entry = dir.join("episode.m3u8");
            std::fs::write(&entry, b"#EXTM3U\n").unwrap();
            job.artifact_path = Some(entry);
        } else {
            job.phase = DownloadPhase::Paused;
            std::fs::write(dir.join("episode.m3u8.part"), b"partial").unwrap();
        }
        coordinator.inner.state().manifest.jobs.push(job);
        coordinator.remove("download-hls");
        assert!(
            !dir.exists(),
            "all HLS files must be removed, completed={completed}"
        );
        assert!(coordinator.job("download-hls").is_none());
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn automatic_hls_cleanup_waits_until_playback_closes() {
    let root = temp_root("auto-remove-hls");
    let coordinator = DownloadCoordinator::new(root.clone());
    let dir = root.join("http/download-hls");
    std::fs::create_dir_all(dir.join("hls")).unwrap();
    let entry = dir.join("episode.m3u8");
    let segment = dir.join("hls/asset-0.ts");
    std::fs::write(&entry, b"#EXTM3U\n").unwrap();
    std::fs::write(&segment, b"video").unwrap();
    let mut job = DownloadJob::new(
        "download-hls",
        JobSource::http("https://provider.example/master.m3u8"),
    );
    job.media_id = "series".into();
    job.request_id = "episode".into();
    job.phase = DownloadPhase::Completed;
    job.artifact_path = Some(entry.clone());
    coordinator.inner.state().manifest.jobs.push(job);
    assert!(!coordinator.remove_for_watched_episode("series", "episode", true));
    assert!(entry.exists() && segment.exists());
    assert!(coordinator.remove_for_watched_episode("series", "episode", false));
    assert!(!dir.exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn hls_status_keeps_the_same_amount_format_during_and_between_segments() {
    let mut job = DownloadJob::new("hls", JobSource::http("https://example.com/master.m3u8"));
    for (bytes, completed) in [(99, 50), (100, 50), (124, 65), (125, 65)] {
        job.apply_progress(
            &DownloadProgress::new(bytes * 1024 * 1024, None, 1024).with_resources(completed, 100),
        );
        let status = DownloadCoordinator::status_text(&job);
        assert!(
            status.contains(&format!("{bytes} MiB ({completed}%)")),
            "{status}"
        );
        assert!(
            !status.contains(" / "),
            "no fabricated byte total: {status}"
        );
        assert!(
            (DownloadCoordinator::progress_fraction(&job) - completed as f32 / 100.0).abs() < 0.001
        );
    }
}

/// A completed job whose stored path is the same directory under a
/// different spelling (Android's `/data/user/0` vs `/data/data`) must not
/// be demoted: the old lexical `starts_with` check emptied the whole
/// Settings list while the files sat untouched on disk.
#[cfg(unix)]
#[test]
fn completed_job_validates_through_path_alias() {
    let root = temp_root("alias");
    let real = root.join("real");
    let file = real.join("http/download-abc/movie.mp4");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"hello").unwrap();
    let alias = root.join("alias");
    std::os::unix::fs::symlink(&real, &alias).unwrap();

    let mut job = DownloadJob::new("download-abc", JobSource::http("http://x/movie.mp4"));
    job.phase = DownloadPhase::Completed;
    job.artifact_path = Some(alias.join("http/download-abc/movie.mp4"));
    let mut manifest = DownloadManifest::new(vec![job]);
    normalize_manifest(&mut manifest, &real);
    assert_eq!(manifest.jobs[0].phase, DownloadPhase::Completed);
    let _ = std::fs::remove_dir_all(&root);
}

/// Deleting a completed job must remove the artifact even when the stored
/// path uses the other Android spelling of the downloads root. The old
/// lexical containment check skipped the delete, so the row vanished from
/// Settings while the file (and its app-storage footprint) stayed.
#[cfg(unix)]
#[test]
fn remove_deletes_artifact_through_path_alias() {
    let root = temp_root("remove-alias");
    let real = root.join("real");
    std::fs::create_dir_all(&real).unwrap();
    let alias = root.join("alias");
    std::os::unix::fs::symlink(&real, &alias).unwrap();

    // Build the coordinator before the artifact exists, so orphan
    // re-adoption does not add a second job under the same id.
    let coordinator = DownloadCoordinator::new(real.clone());
    let file = real.join("http/download-abc/movie.mp4");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"hello").unwrap();
    {
        let mut state = coordinator.inner.state();
        let mut job = DownloadJob::new("download-abc", JobSource::http("http://x/movie.mp4"));
        job.phase = DownloadPhase::Completed;
        // Stored path uses the other spelling of the same directory.
        job.artifact_path = Some(alias.join("http/download-abc/movie.mp4"));
        state.manifest.jobs.push(job);
    }
    coordinator.remove("download-abc");

    assert!(
        !file.exists(),
        "artifact must be deleted through the path alias"
    );
    assert!(coordinator.job("download-abc").is_none());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn removing_torrent_job_preserves_sibling_bundle_after_manifest_reload() {
    for reverse in [false, true] {
        let root = temp_root("torrent-siblings");
        let coordinator = DownloadCoordinator::new(root.clone());
        let hash = "abcdef0123456789abcdef0123456789abcdef01";
        let directory = root.join("torrents").join(hash);
        std::fs::create_dir_all(directory.join("season")).unwrap();
        let mut jobs = Vec::new();
        for (index, id) in ["a", "b"].into_iter().enumerate() {
            let path = directory.join("season").join(format!("{id}.mkv"));
            std::fs::write(&path, id).unwrap();
            let mut job = DownloadJob::new(
                id,
                JobSource::Torrent {
                    info_hash: hash.into(),
                    file_idx: Some(index as u32),
                },
            );
            job.phase = DownloadPhase::Completed;
            job.artifact_path = Some(path);
            job.torrent_directory = Some(directory.clone());
            job.torrent_file_idx = Some(index);
            jobs.push(job);
        }
        let json = DownloadManifest::new(jobs).to_json().unwrap();
        let mut manifest = DownloadManifest::from_json(&json).unwrap();
        normalize_manifest(&mut manifest, &root);
        assert!(
            manifest
                .jobs
                .iter()
                .all(|job| job.phase == DownloadPhase::Completed)
        );
        coordinator.inner.state().manifest = manifest;
        let (first, second) = if reverse { ("b", "a") } else { ("a", "b") };
        coordinator.remove(first);
        assert!(directory.join("season/a.mkv").exists());
        assert!(directory.join("season/b.mkv").exists());
        coordinator.remove(second);
        assert!(!directory.exists());
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn automatic_download_matching_requires_completed_exact_typed_title() {
    let root = temp_root("typed-media");
    let coordinator = DownloadCoordinator::new(root.clone());
    let mut wanted = DownloadJob::new("wanted", JobSource::http("https://example.test/wanted"));
    wanted.phase = DownloadPhase::Completed;
    wanted.media_type = "series".into();
    wanted.media_id = "title-a".into();
    wanted.request_id = "episode-1".into();
    let mut other_title = wanted.clone();
    other_title.id = "other-title".into();
    other_title.media_id = "title-b".into();
    let mut other_type = wanted.clone();
    other_type.id = "other-type".into();
    other_type.media_type = "anime".into();
    let mut pending = wanted.clone();
    pending.id = "pending".into();
    pending.phase = DownloadPhase::Downloading;
    coordinator.inner.state().manifest.jobs = vec![other_title, other_type, pending, wanted];
    let jobs = coordinator.jobs_for_media("series", "title-a", "episode-1");
    assert_eq!(
        jobs.iter().map(|job| job.id.as_str()).collect::<Vec<_>>(),
        vec!["wanted"]
    );
    assert!(
        coordinator
            .jobs_for_media("series", "title-a", "episode-2")
            .is_empty()
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn missing_artifact_marks_completed_job_failed() {
    let root = temp_root("missing");
    let mut job = DownloadJob::new("download-missing", JobSource::http("http://x/movie.mp4"));
    job.phase = DownloadPhase::Completed;
    job.artifact_path = Some(root.join("http/download-missing/movie.mp4"));
    let mut manifest = DownloadManifest::new(vec![job]);
    normalize_manifest(&mut manifest, &root);
    assert_eq!(manifest.jobs[0].phase, DownloadPhase::Failed);
    assert!(manifest.jobs[0].error.is_some());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn orphaned_completed_artifact_is_readopted() {
    let root = temp_root("adopt");
    let file = root.join("http/download-abc/movie.mp4");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"hello").unwrap();
    // An incomplete `.part` sibling must not be adopted as completed.
    std::fs::write(file.with_extension("mp4.part"), b"partial").unwrap();
    std::fs::write(
        file.with_extension("mp4.part.resume.json"),
        b"metadata larger than the media",
    )
    .unwrap();

    let mut manifest = DownloadManifest::default();
    adopt_orphaned_artifacts(&root, &mut manifest);
    assert_eq!(manifest.jobs.len(), 1);
    let job = &manifest.jobs[0];
    assert_eq!(job.id, "download-abc");
    assert_eq!(job.phase, DownloadPhase::Completed);
    assert_eq!(job.display, "movie.mp4");
    assert_eq!(job.artifact_path.as_deref(), Some(file.as_path()));
    assert!(job.media_type.is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn abandoned_partial_directories_are_swept() {
    let root = temp_root("sweep");
    let orphan = root.join("http/download-gone/movie.mp4.part");
    let owned = root.join("http/download-live/movie.mp4.part");
    for part in [&orphan, &owned] {
        std::fs::create_dir_all(part.parent().unwrap()).unwrap();
        std::fs::write(part, b"partial").unwrap();
    }
    let mut manifest = DownloadManifest::new(vec![DownloadJob::new(
        "download-live",
        JobSource::http("http://x/movie.mp4"),
    )]);
    adopt_orphaned_artifacts(&root, &mut manifest);
    assert!(!root.join("http/download-gone").exists());
    assert!(owned.exists());
    assert_eq!(manifest.jobs.len(), 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn adoption_skips_artifacts_already_in_manifest() {
    let root = temp_root("dedup");
    let file = root.join("http/download-abc/movie.mp4");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"hello").unwrap();

    let mut job = DownloadJob::new("download-abc", JobSource::http("http://x/movie.mp4"));
    job.phase = DownloadPhase::Completed;
    job.artifact_path = Some(file.clone());
    let mut manifest = DownloadManifest::new(vec![job]);
    adopt_orphaned_artifacts(&root, &mut manifest);
    assert_eq!(manifest.jobs.len(), 1);
    let _ = std::fs::remove_dir_all(&root);
}

/// Install a fake active job (and optional queued followers) directly in
/// the coordinator's state, bypassing the worker spawn.
fn install_active(
    coordinator: &DownloadCoordinator,
    id: &str,
    phase: DownloadPhase,
    finished: bool,
) {
    let mut state = coordinator.inner.state();
    let mut job = DownloadJob::new(id, JobSource::http("http://127.0.0.1:1/never"));
    job.phase = phase;
    state.manifest.jobs.push(job);
    state.active = Some(ActiveDownload {
        id: id.to_string(),
        torrent_engine: None,
        cancel: CancellationToken::new(),
        torrent_cancel: Arc::new(AtomicBool::new(false)),
        remove: Arc::new(AtomicBool::new(false)),
        finished: Arc::new(AtomicBool::new(finished)),
    });
}

#[test]
fn torrent_progress_populates_unknown_total_before_completion() {
    let coordinator = DownloadCoordinator::new(temp_root("torrent-byte-progress"));
    install_active(&coordinator, "torrent", DownloadPhase::Downloading, false);
    assert_eq!(coordinator.job("torrent").unwrap().total_bytes, None);
    coordinator.update_torrent_progress(
        "torrent",
        TorrentStats {
            downloaded_bytes: 25,
            total_bytes: 100,
            progress: 0.25,
            ..Default::default()
        },
    );
    let job = coordinator.job("torrent").unwrap();
    assert_eq!(job.total_bytes, Some(100));
    assert_eq!(job.bytes_downloaded, 25);
    assert_eq!(DownloadCoordinator::progress_fraction(&job), 0.25);
}

#[test]
fn late_progress_preserves_pause_and_resume_intent() {
    let coordinator = DownloadCoordinator::new(temp_root("pause-progress"));
    install_active(
        &coordinator,
        "download-race",
        DownloadPhase::Downloading,
        false,
    );
    coordinator.pause("download-race");
    coordinator.update_progress("download-race", DownloadProgress::new(3, Some(6), 1));
    assert_eq!(
        coordinator.job("download-race").unwrap().phase,
        DownloadPhase::Paused
    );
    coordinator.resume("download-race");
    coordinator.update_torrent_progress("download-race", TorrentStats::default());
    assert_eq!(
        coordinator.job("download-race").unwrap().phase,
        DownloadPhase::Queued
    );
    // Finalization schedules the retry; a refused loopback connection may
    // already have failed by the time we inspect it, but it must not pause.
    coordinator.finish("download-race".into(), Err("cancelled".into()));
    assert_ne!(
        coordinator.job("download-race").unwrap().phase,
        DownloadPhase::Paused
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while coordinator.inner.state().active.is_some() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(1));
    }
    assert!(coordinator.inner.state().active.is_none());
    let _ = std::fs::remove_dir_all(&coordinator.inner.root);
}

#[test]
fn reaping_a_dead_worker_fails_the_job_and_frees_the_slot() {
    let coordinator = DownloadCoordinator::new(temp_root("reap"));
    install_active(
        &coordinator,
        "download-dead",
        DownloadPhase::Resolving,
        true,
    );

    assert!(coordinator.reap_finished_worker());
    assert!(coordinator.inner.state().active.is_none());
    let job = coordinator.job("download-dead").unwrap();
    assert_eq!(job.phase, DownloadPhase::Failed);
    assert!(job.error.is_some());

    let root = coordinator.inner.root.clone();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn reaping_preserves_a_paused_job() {
    let coordinator = DownloadCoordinator::new(temp_root("reap-paused"));
    install_active(&coordinator, "download-paused", DownloadPhase::Paused, true);

    // The worker died after the user paused: the slot frees, but the
    // user's Paused intent must survive.
    assert!(coordinator.reap_finished_worker());
    assert!(coordinator.inner.state().active.is_none());
    assert_eq!(
        coordinator.job("download-paused").unwrap().phase,
        DownloadPhase::Paused
    );

    let root = coordinator.inner.root.clone();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn idle_queued_job_is_kicked_by_the_tick_healer() {
    let coordinator = DownloadCoordinator::new(temp_root("heal"));
    {
        let mut state = coordinator.inner.state();
        let mut job = DownloadJob::new(
            "download-queued",
            JobSource::http("http://127.0.0.1:1/never"),
        );
        job.phase = DownloadPhase::Queued;
        state.manifest.jobs.push(job);
    }

    assert!(coordinator.reap_finished_worker());
    // schedule_next moved it out of Queued synchronously (Resolving, or
    // already Failed once the loopback connection was refused).
    assert_ne!(
        coordinator.job("download-queued").unwrap().phase,
        DownloadPhase::Queued
    );

    let root = coordinator.inner.root.clone();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_live_worker_is_not_reaped() {
    let coordinator = DownloadCoordinator::new(temp_root("reap-live"));
    install_active(
        &coordinator,
        "download-live",
        DownloadPhase::Resolving,
        false,
    );

    assert!(!coordinator.reap_finished_worker());
    let state = coordinator.inner.state();
    assert!(state.active.is_some());
    assert_eq!(state.manifest.jobs[0].phase, DownloadPhase::Resolving);
    drop(state);

    let root = coordinator.inner.root.clone();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn state_lock_survives_a_poisoned_mutex() {
    let coordinator = DownloadCoordinator::new(temp_root("poison"));
    let poison = coordinator.clone();
    let _ = crate::app::profiles::thread::spawn(move || {
        let _guard = poison.inner.state();
        panic!("intentional test panic to poison the state mutex");
    })
    .join();

    // The helper must recover the poisoned guard, not cascade-panic.
    assert!(coordinator.inner.state().active.is_none());
    assert!(coordinator.job("missing").is_none());

    let root = coordinator.inner.root.clone();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn background_policy_tracks_active_queue_work() {
    let coordinator = DownloadCoordinator::new(temp_root("bg"));
    // Idle: no service should be requested.
    assert!(!coordinator.has_active_work());

    install_active(
        &coordinator,
        "download-bg",
        DownloadPhase::Downloading,
        false,
    );
    assert!(coordinator.has_active_work());
    let (title, _text) = coordinator.background_status(|_| false);
    assert!(title.contains('1'), "{title}");

    let root = coordinator.inner.root.clone();
    let _ = std::fs::remove_dir_all(&root);
}
