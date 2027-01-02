use super::*;

#[test]
fn restrictive_policy_gates_immediately_and_old_checkpoint_cannot_close_replacement() {
    crate::app::profile_actions_tests::isolated(
        concat!(
            module_path!(),
            "::restrictive_policy_gates_immediately_and_old_checkpoint_cannot_close_replacement"
        ),
        |fixture| {
            fixture.stop_actors();
            let bridge = &fixture.bridge;
            let owner = profiles::ProfileStore::capture();
            let entries:Vec<LibraryEntry>=serde_json::from_value(serde_json::json!([
                {"id":"banned","type_":"movie","name":"Banned"},{"id":"allowed","type_":"movie","name":"Allowed"}
            ])).unwrap();
            owner
                .persist_snapshot("library", &serde_json::to_string(&entries).unwrap(), false)
                .unwrap();
            {
                let mut state = bridge.shared.lock().unwrap();
                state.entries = entries;
                state.playback = Some(PlaybackTarget {
                    series_id: "banned".into(),
                    episode_id: "banned".into(),
                    session: 99,
                    last_pos: 70.0,
                    last_dur: 100.0,
                    history: Some(PlaybackHistory {
                        type_: "movie".into(),
                        title: "Banned".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                });
            }
            let app = bridge.app().unwrap();
            app.set_player_open(true);
            app.set_playback_started(true);
            let policy = profile_policy::ProfilePolicy {
                restricted: true,
                pin: "0012".into(),
                allowed_titles: vec![profile_policy::AllowedTitle {
                    media_type: "movie".into(),
                    title_id: "allowed".into(),
                }],
                ..Default::default()
            };
            let domain = owner.domain(profile_policy::DOMAIN);
            remote_row(
                &domain,
                "policy",
                Some(&serde_json::to_string(&policy).unwrap()),
            );
            let held: HeldProjectionReceipt = Arc::default();
            HOLD_PROJECTION_RECEIPT.with(|slot| *slot.borrow_mut() = Some(held.clone()));
            bridge.sync_apply(vec![domain]);
            persistence::flush().unwrap();
            let (gate, entered) = persistence::hold_next_save();
            let observed = Arc::new(AtomicBool::new(false));
            let watcher = std::thread::spawn({
                let bridge = bridge.clone();
                let observed = observed.clone();
                move || {
                    let mut held = (gate, entered);
                    loop {
                        let (gate, entered) = held;
                        entered.recv_timeout(Duration::from_secs(10)).unwrap();
                        let (next, next_hold) = std::sync::mpsc::channel();
                        let bridge = bridge.clone();
                        let observed = observed.clone();
                        profiles::invoke_account(move || {
                                let restricted = profiles::active_context()
                                    .session
                                    .as_ref()
                                    .unwrap()
                                    .applied_policy
                                    .lock()
                                    .unwrap()
                                    .restricted;
                                if !restricted {
                                    // Publication found something else saving and
                                    // queued itself again: not the checkpoint yet.
                                    next.send(Some(persistence::hold_next_save())).unwrap();
                                    gate.release();
                                    return;
                                }
                                assert!(
                                    !bridge.app().unwrap().get_player_open(),
                                    "forbidden native content must be stopped before its checkpoint can commit"
                                );
                                let mut state = bridge.shared.lock().unwrap();
                                assert_eq!(
                                    state.playback.as_ref().unwrap().session,
                                    99,
                                    "runtime finalization waits for the durable receipt"
                                );
                                // A later permitted source has its own playback identity.
                                state.playback = Some(PlaybackTarget {
                                    series_id: "allowed".into(),
                                    episode_id: "allowed".into(),
                                    session: 100,
                                    last_pos: 5.0,
                                    last_dur: 100.0,
                                    history: Some(PlaybackHistory {
                                        type_: "movie".into(),
                                        title: "Allowed".into(),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                });
                                drop(state);
                                bridge.app().unwrap().set_player_open(true);
                                observed.store(true, Ordering::Release);
                                next.send(None).unwrap();
                                gate.release();
                            })
                            .unwrap();
                        match next_hold.recv_timeout(Duration::from_secs(10)).unwrap() {
                            Some(next) => held = next,
                            None => break,
                        }
                    }
                }
            });
            profiles::invoke_account(held.lock().unwrap().take().unwrap()).unwrap();
            bridge.wait_sync_projection();
            watcher.join().unwrap();
            assert!(observed.load(Ordering::Acquire));
            assert!(
                bridge.app().unwrap().get_player_open(),
                "late old receipt must not close the permitted replacement"
            );
            assert_eq!(
                bridge
                    .shared
                    .lock()
                    .unwrap()
                    .playback
                    .as_ref()
                    .unwrap()
                    .session,
                100
            );
            let values: HashMap<String, EpisodeProgress> =
                serde_json::from_str(&owner.read(EPISODE_PROGRESS_KEY).unwrap().unwrap()).unwrap();
            assert_eq!(
                values[&progress_map_key("banned", "banned")].position_secs,
                70.0
            );
        },
    );
}

#[test]
fn replay_window_advances_past_a_stable_malformed_prefix() {
    projection_fixture(
        concat!(
            module_path!(),
            "::replay_window_advances_past_a_stable_malformed_prefix"
        ),
        |bridge| {
            let malformed: Vec<_> = (0..64)
                .map(|index| {
                    profiles::ProfileStore::for_profile(&format!("a{index:02}"))
                        .domain(DOMAIN_PROGRESS)
                })
                .collect();
            for domain in &malformed {
                remote_row(domain, "episode", Some("{invalid"));
            }
            let valid: Vec<_> = (0..16)
                .map(|index| profiles::ProfileStore::for_profile(&format!("z{index:02}")))
                .collect();
            for owner in &valid {
                remote_row(
                    &owner.domain(DOMAIN_PROGRESS),
                    "episode",
                    Some(&serde_json::to_string(&old_progress()).unwrap()),
                );
            }
            bridge.replay_sync_projection();
            bridge.wait_sync_projection();
            let handle = nova_sync::local_store().unwrap();
            let pending = handle.lock().unwrap().pending_domains();
            for domain in malformed {
                assert!(pending.contains(&domain), "malformed data stays pending");
            }
            for owner in valid {
                assert!(
                    !pending.contains(&owner.domain(DOMAIN_PROGRESS)),
                    "valid domains after the malformed prefix must receive a projection receipt"
                );
                let values: HashMap<String, EpisodeProgress> =
                    serde_json::from_str(&owner.read(EPISODE_PROGRESS_KEY).unwrap().unwrap())
                        .unwrap();
                assert_eq!(values["episode"].position_secs, 12.0);
            }
            let state = bridge.sync_projection.lock().unwrap();
            assert!(state.current.is_none());
            assert!(state.latest.is_empty());
            assert!(
                !state.replay_pending,
                "a finite pass stops instead of spinning over retained malformed domains"
            );
        },
    );
}

#[test]
fn async_projection_failed_head_retries_same_prepared_payload_before_followups() {
    projection_fixture(
        concat!(
            module_path!(),
            "::async_projection_failed_head_retries_same_prepared_payload_before_followups"
        ),
        |bridge| {
            let domain = profile_domain(DOMAIN_PROGRESS);
            let incoming = EpisodeProgress {
                position_secs: 70.0,
                ..old_progress()
            };
            remote_row(
                &domain,
                "episode",
                Some(&serde_json::to_string(&incoming).unwrap()),
            );
            nova_storage::register_collection(
                "sync:records:hlc",
                nova_storage::CollectionKind::Array {
                    id_field: "id".into(),
                },
            );
            bridge.sync_apply_and_wait(vec![domain.clone()]);
            let failed = bridge
                .sync_projection
                .lock()
                .unwrap()
                .last_work
                .as_ref()
                .unwrap()
                .upgrade()
                .unwrap();
            let captured = failed.prepared.lock().unwrap().as_ref().unwrap().clone();
            let original_basis = captured
                .domains
                .iter()
                .find(|row| row.domain == domain)
                .unwrap()
                .basis
                .clone();
            let followed = Arc::new(AtomicBool::new(false));
            let owner = profiles::ProfileStore::capture();
            let operation: Arc<dyn persistence::OrderedOperation> = Arc::new({
                let followed = followed.clone();
                move || {
                    let values: HashMap<String, EpisodeProgress> = serde_json::from_str(
                        &owner
                            .read(EPISODE_PROGRESS_KEY)
                            .map_err(|error| error.to_string())?
                            .unwrap(),
                    )
                    .map_err(|error| error.to_string())?;
                    assert_eq!(
                        values["episode"].position_secs, 70.0,
                        "followup must not overtake the failed projection head"
                    );
                    followed.store(true, Ordering::Release);
                    Ok(())
                }
            });
            assert!(
                persistence::try_ordered_operation(operation, None)
                    .unwrap()
                    .is_some()
            );
            assert!(!followed.load(Ordering::Acquire));
            nova_storage::register_collection(
                "sync:records:hlc",
                nova_storage::CollectionKind::Object,
            );
            bridge.sync_apply_and_wait(vec![domain.clone()]);
            assert!(followed.load(Ordering::Acquire));
            assert!(failed.attempts.load(Ordering::Acquire) >= 2);
            assert!(Arc::ptr_eq(
                &captured,
                failed.prepared.lock().unwrap().as_ref().unwrap()
            ));
            assert!(
                failed.committed.lock().unwrap().is_some(),
                "the retained payload must actually commit on retry"
            );
            assert_eq!(
                captured
                    .domains
                    .iter()
                    .find(|row| row.domain == domain)
                    .unwrap()
                    .basis,
                original_basis
            );
            assert_eq!(
                bridge.shared.lock().unwrap().progress["episode"].position_secs,
                70.0
            );
            assert!(
                !nova_sync::local_store()
                    .unwrap()
                    .lock()
                    .unwrap()
                    .pending_domains()
                    .contains(&domain)
            );
        },
    );
}

#[test]
fn synchronous_policy_barrier_does_not_hold_delivery_needed_by_queued_work() {
    crate::app::profile_actions_tests::isolated(
        concat!(
            module_path!(),
            "::synchronous_policy_barrier_does_not_hold_delivery_needed_by_queued_work"
        ),
        |fixture| {
            fixture.stop_actors();
            persistence::flush().unwrap();
            let owner = profiles::ProfileStore::capture();
            let (entered, entry) = std::sync::mpsc::channel();
            let (release, proceed) = std::sync::mpsc::channel();
            let proceed = Mutex::new(proceed);
            let (acquired, acquisition) = std::sync::mpsc::channel();
            let operation = Arc::new(move || {
                entered.send(()).unwrap();
                proceed
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
                let _delivery = release_reminders::delivery_guard();
                acquired.send(()).unwrap();
                Ok(())
            });
            assert!(
                persistence::try_ordered_operation(operation, None)
                    .unwrap()
                    .is_some()
            );
            entry.recv_timeout(Duration::from_secs(5)).unwrap();
            let (completed, completion) = std::sync::mpsc::channel();
            let caller = std::thread::spawn(move || {
                BEFORE_SNAPSHOT_BARRIER.with(|slot| {
                    *slot.borrow_mut() = Some(Box::new(move || release.send(()).unwrap()));
                });
                let raw = serde_json::to_string(&profile_policy::ProfilePolicy::default()).unwrap();
                completed
                    .send(
                        owner
                            .persist_snapshot(profile_policy::KEY, &raw, false)
                            .map_err(|error| error.to_string()),
                    )
                    .unwrap();
            });
            acquisition.recv_timeout(Duration::from_secs(5)).expect(
                    "queued writer must acquire delivery while synchronous caller waits for its receipt",
                );
            completion
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            caller.join().unwrap();
            persistence::flush().unwrap();
        },
    );
}

#[test]
fn empty_replay_keeps_receipts_without_cloning_the_store() {
    crate::app::profile_actions_tests::isolated(
        concat!(
            module_path!(),
            "::empty_replay_keeps_receipts_without_cloning_the_store"
        ),
        |fixture| {
            fixture.stop_actors();
            let bridge = &fixture.bridge;
            persistence::flush().unwrap();
            let handle = nova_sync::local_store().unwrap();
            // Establish a fully materialized fixture without changing any
            // raw snapshots. Actor-owned pending rows are fixture setup,
            // and are not the subject of this empty-window regression.
            {
                let mut store = handle.lock().unwrap();
                for domain in store.pending_domains() {
                    let basis = store.domain_digest(&domain).unwrap();
                    store.mark_projected(&domain, &basis).unwrap();
                }
            }
            let allocation = bridge.sessions.active();
            let before_digest = handle.lock().unwrap().digest();
            let before_clock = handle.lock().unwrap().clock();
            let before_progress = bridge.shared.lock().unwrap().progress.clone();
            let before_policy = profiles::ProfileStore::capture()
                .read(profile_policy::KEY)
                .unwrap();
            assert!(handle.lock().unwrap().pending_domains().is_empty());
            PROJECTION_STORE_CLONES.store(0, Ordering::Relaxed);
            bridge.replay_sync_projection();
            bridge.wait_sync_projection();
            assert_eq!(
                PROJECTION_STORE_CLONES.load(Ordering::Relaxed),
                0,
                "empty valid replay must not clone any Store history"
            );
            assert!(Arc::ptr_eq(&allocation, &bridge.sessions.active()));
            assert_eq!(handle.lock().unwrap().clock(), before_clock);
            assert_eq!(handle.lock().unwrap().digest(), before_digest);
            assert!(handle.lock().unwrap().pending_domains().is_empty());
            assert_eq!(bridge.shared.lock().unwrap().progress, before_progress);
            assert_eq!(
                profiles::ProfileStore::capture()
                    .read(profile_policy::KEY)
                    .unwrap(),
                before_policy
            );
            // Prove the counter observes the real preparation/transaction
            // path, and an incoming record still publishes and ACKs.
            let domain = profile_domain(DOMAIN_PROGRESS);
            remote_row(
                &domain,
                "episode",
                Some(&serde_json::to_string(&old_progress()).unwrap()),
            );
            bridge.sync_apply_and_wait(vec![domain.clone()]);
            assert!(PROJECTION_STORE_CLONES.load(Ordering::Relaxed) >= 2);
            assert_eq!(
                bridge.shared.lock().unwrap().progress["episode"],
                old_progress()
            );
            assert!(!handle.lock().unwrap().pending_domains().contains(&domain));
        },
    );
}

#[test]
fn rebuildable_caches_do_not_wait_for_queued_saves() {
    crate::app::profile_actions_tests::isolated(
        concat!(
            module_path!(),
            "::rebuildable_caches_do_not_wait_for_queued_saves"
        ),
        |fixture| {
            fixture.stop_actors();
            let bridge = &fixture.bridge;
            let (gate, entered) = persistence::hold_next_save();
            persistence::write_progress(&bridge.shared.lock().unwrap().progress);
            entered.recv_timeout(Duration::from_secs(5)).unwrap();
            let write = |key: &'static str| {
                let (done, written) = std::sync::mpsc::channel();
                profiles::thread::spawn(move || {
                    write_json(key, &1);
                    let _ = done.send(read_json::<i32>(key));
                });
                written
            };
            let cache = write("similar_titles:held");
            assert_eq!(cache.recv_timeout(Duration::from_secs(20)), Ok(Some(1)));
            // User data keeps its order with the saves before it.
            let user = write("held-user-data");
            assert!(user.recv_timeout(Duration::from_millis(100)).is_err());
            gate.release();
            assert_eq!(user.recv_timeout(Duration::from_secs(20)), Ok(Some(1)));
        },
    );
}

#[test]
fn async_sync_returns_while_writer_is_held_and_coalesces_latest_with_live_ui() {
    crate::app::profile_actions_tests::isolated(
        concat!(
            module_path!(),
            "::async_sync_returns_while_writer_is_held_and_coalesces_latest_with_live_ui"
        ),
        |fixture| {
            fixture.stop_actors();
            let bridge = &fixture.bridge;
            for held in [Duration::from_millis(250), Duration::from_secs(2)] {
                let domain = profile_domain(DOMAIN_PROGRESS);
                let (gate, entered) = persistence::hold_next_save();
                persistence::write_progress(&bridge.shared.lock().unwrap().progress);
                entered.recv_timeout(Duration::from_secs(5)).unwrap();
                remote_row(
                    &domain,
                    "held-episode",
                    Some(&serde_json::to_string(&old_progress()).unwrap()),
                );
                let (returned, return_receipt) = std::sync::mpsc::channel();
                let (ui_done, ui_receipt) = std::sync::mpsc::channel();
                let (_hold, hold_receipt) = std::sync::mpsc::channel::<()>();
                let blocked = Arc::new(AtomicBool::new(false));
                let released = Arc::new(AtomicBool::new(false));
                let watchdog = std::thread::spawn({
                    let gate = gate.clone();
                    let blocked = blocked.clone();
                    let released = released.clone();
                    move || {
                        if return_receipt.recv_timeout(Duration::from_secs(5)).is_err()
                            || ui_receipt.recv_timeout(Duration::from_secs(5)).is_err()
                        {
                            blocked.store(true, Ordering::Release);
                            released.store(true, Ordering::Release);
                            gate.release();
                            return;
                        }
                        assert!(matches!(
                            hold_receipt.recv_timeout(held),
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                        ));
                        profiles::invoke_account(move || {
                            released.store(true, Ordering::Release);
                            gate.release();
                        })
                        .unwrap();
                    }
                });
                let (generation, retried) = {
                    let state = bridge.sync_projection.lock().unwrap();
                    (state.next, state.retried)
                };
                let started = std::time::Instant::now();
                bridge.sync_apply(vec![domain.clone()]);
                for _ in 0..32 {
                    bridge.sync_apply(vec![domain.clone()]);
                }
                let callback = started.elapsed();
                assert!(
                    !released.load(Ordering::Acquire),
                    "request must return while the writer gate remains held"
                );
                assert_eq!(bridge.sync_projection.lock().unwrap().next, generation + 1);
                assert!(bridge.sync_projection.lock().unwrap().latest.len() <= 1);
                returned.send(()).unwrap();
                let marker = Arc::new(Mutex::new(None));
                profiles::invoke_account({
                    let marker = marker.clone();
                    let released = released.clone();
                    move || {
                        assert!(
                            !released.load(Ordering::Acquire),
                            "harmless UI event must dispatch before releasing the writer"
                        );
                        *marker.lock().unwrap() = Some(started.elapsed());
                        ui_done.send(()).unwrap();
                    }
                })
                .unwrap();
                bridge.wait_sync_projection();
                watchdog.join().unwrap();
                assert!(!blocked.load(Ordering::Acquire));
                {
                    let state = bridge.sync_projection.lock().unwrap();
                    assert!(
                        state.next <= generation + 2 + (state.retried - retried),
                        "repeated requests retain at most one latest batch"
                    );
                }
                assert!(
                    !nova_sync::local_store()
                        .unwrap()
                        .lock()
                        .unwrap()
                        .pending_domains()
                        .contains(&domain)
                );
                eprintln!(
                    "STATE05 actual sync held_ms={} callback_us={} harmless_event_us={} end_to_end_ms={}",
                    held.as_millis(),
                    callback.as_micros(),
                    marker.lock().unwrap().unwrap().as_micros(),
                    started.elapsed().as_millis()
                );
            }
        },
    );
}

#[test]
fn old_allocation_receipt_reprepares_after_a_late_owned_write_into_new_a() {
    crate::app::profile_actions_tests::isolated(
        concat!(
            module_path!(),
            "::old_allocation_receipt_reprepares_after_a_late_owned_write_into_new_a"
        ),
        |fixture| {
            let bridge = &fixture.bridge;
            let a = profiles::active_context().id;
            let b = profiles::create("B").unwrap();
            bridge.switch_profile(&b);
            bridge.wait_profile_activation();
            bridge.switch_profile(&a);
            bridge.wait_profile_activation();
            fixture.stop_actors();
            let old = profiles::active_context();
            let owner = profiles::ProfileStore::capture();
            let domain = owner.domain(DOMAIN_PROGRESS);
            let first = old_progress();
            owner
                .persist_snapshot(
                    EPISODE_PROGRESS_KEY,
                    &serde_json::to_string(&HashMap::from([("episode", first.clone())])).unwrap(),
                    false,
                )
                .unwrap();
            bridge.shared.lock().unwrap().progress =
                HashMap::from([("episode".into(), first.clone())]);
            remote_row(
                &domain,
                "episode",
                Some(&serde_json::to_string(&first).unwrap()),
            );
            let held: HeldProjectionReceipt = Arc::default();
            HOLD_PROJECTION_RECEIPT.with(|slot| *slot.borrow_mut() = Some(held.clone()));
            bridge.sync_apply(vec![domain.clone()]);
            persistence::flush().unwrap();
            assert!(held.lock().unwrap().is_some());
            let before = bridge.sync_projection.lock().unwrap().next;
            let (write, write_now) = std::sync::mpsc::channel();
            let (committed, commit_receipt) = std::sync::mpsc::channel();
            let writer = std::thread::spawn({
                let owner = owner.clone();
                let domain = domain.clone();
                let old = old.clone();
                move || {
                    write_now.recv_timeout(Duration::from_secs(10)).unwrap();
                    profiles::with_context(old, || {
                        let newer = EpisodeProgress {
                            position_secs: 70.0,
                            ..old_progress()
                        };
                        remote_row(
                            &domain,
                            "episode",
                            Some(&serde_json::to_string(&newer).unwrap()),
                        );
                        let _guard = ApplyingGuard::new();
                        owner
                            .persist_snapshot(
                                EPISODE_PROGRESS_KEY,
                                &serde_json::to_string(&HashMap::from([("episode", newer)]))
                                    .unwrap(),
                                false,
                            )
                            .unwrap();
                    });
                    committed.send(()).unwrap();
                }
            });
            bridge.switch_profile(&b);
            bridge.wait_profile_activation();
            bridge.switch_profile(&a);
            bridge.wait_profile_activation();
            fixture.stop_actors();
            let current = profiles::active_context();
            assert_eq!(current.id, old.id);
            assert_ne!(current.epoch, old.epoch);
            let allocation = bridge.sessions.active();
            assert_eq!(
                bridge.shared.lock().unwrap().progress["episode"].position_secs,
                12.0
            );
            write.send(()).unwrap();
            commit_receipt
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
            writer.join().unwrap();
            assert_eq!(
                bridge.shared.lock().unwrap().progress["episode"].position_secs,
                12.0,
                "late durable owner write has no authority to retarget new A Shared"
            );
            assert!(
                nova_sync::local_store()
                    .unwrap()
                    .lock()
                    .unwrap()
                    .pending_domains()
                    .contains(&domain)
            );
            let deliver = held.lock().unwrap().take().unwrap();
            profiles::invoke_account(deliver).unwrap();
            let checked = Arc::new(AtomicBool::new(false));
            profiles::invoke_account({
                let checked = checked.clone();
                let domain = domain.clone();
                let bridge = bridge.clone();
                move || {
                    assert!(
                        nova_sync::local_store()
                            .unwrap()
                            .lock()
                            .unwrap()
                            .pending_domains()
                            .contains(&domain),
                        "obsolete DTO cannot acknowledge new A"
                    );
                    assert_eq!(
                        bridge.shared.lock().unwrap().progress["episode"].position_secs,
                        12.0
                    );
                    checked.store(true, Ordering::Release);
                }
            })
            .unwrap();
            bridge.wait_sync_projection();
            assert!(checked.load(Ordering::Acquire));
            assert!(Arc::ptr_eq(&allocation, &bridge.sessions.active()));
            assert!(
                bridge.sync_projection.lock().unwrap().next > before,
                "matching publication requires fresh preparation"
            );
            assert_eq!(
                bridge.shared.lock().unwrap().progress["episode"].position_secs,
                70.0
            );
            assert!(
                !nova_sync::local_store()
                    .unwrap()
                    .lock()
                    .unwrap()
                    .pending_domains()
                    .contains(&domain)
            );
        },
    );
}

#[test]
fn settings_projection_reprepares_when_category_dependency_changes_before_commit() {
    projection_fixture(
        concat!(
            module_path!(),
            "::settings_projection_reprepares_when_category_dependency_changes_before_commit"
        ),
        |bridge| {
            let settings = profile_domain(DOMAIN_SETTINGS);
            let category = profile_domain(DOMAIN_CATEGORY);
            let original = bridge.shared.lock().unwrap().cache_settings.clone();
            remote_row(&settings, "date_relative", Some("false"));
            remote_row(&category, "first", Some("1"));
            let raw = storage::try_get_str("settings").unwrap();
            BEFORE_SNAPSHOT_COMMIT.with(|slot| {
                *slot.borrow_mut() = Some(Box::new({
                    let category = category.clone();
                    move || remote_row(&category, "second", Some("1"))
                }))
            });
            let checked = Arc::new(AtomicBool::new(false));
            BEFORE_PROJECTION_REPLACEMENT.with(|slot| {
                *slot.borrow_mut() = Some(Box::new({
                    let bridge = bridge.clone();
                    let checked = checked.clone();
                    let settings = settings.clone();
                    move || {
                        assert_eq!(
                            storage::try_get_str("settings").unwrap(),
                            raw,
                            "superseded preparation must not commit stale combined settings"
                        );
                        assert_eq!(bridge.shared.lock().unwrap().cache_settings, original);
                        assert!(
                            nova_sync::local_store()
                                .unwrap()
                                .lock()
                                .unwrap()
                                .pending_domains()
                                .contains(&settings)
                        );
                        checked.store(true, Ordering::Release);
                    }
                }))
            });
            bridge.sync_apply_and_wait(vec![settings.clone()]);
            assert!(checked.load(Ordering::Acquire));
            let state = bridge.shared.lock().unwrap();
            assert!(!state.cache_settings.date_relative);
            assert!(
                state
                    .cache_settings
                    .categories
                    .iter()
                    .any(|name| name == "first")
            );
            assert!(
                state
                    .cache_settings
                    .categories
                    .iter()
                    .any(|name| name == "second")
            );
            assert!(
                !nova_sync::local_store()
                    .unwrap()
                    .lock()
                    .unwrap()
                    .pending_domains()
                    .contains(&settings)
            );
        },
    );
}

#[test]
fn nested_profile_seeding_never_copies_another_owners_policy_into_target() {
    projection_fixture(
        concat!(
            module_path!(),
            "::nested_profile_seeding_never_copies_another_owners_policy_into_target"
        ),
        |_| {
            let source = profiles::ProfileStore::capture();
            let id = profiles::create("Empty target").unwrap();
            let target = profiles::ProfileStore::for_profile(&id);
            let policy = profile_policy::ProfilePolicy {
                allowed_addons: vec!["source-only".into()],
                ..Default::default()
            };
            source
                .write(
                    profile_policy::KEY,
                    &serde_json::to_string(&policy).unwrap(),
                )
                .unwrap();
            let source_raw = source.read(profile_policy::KEY).unwrap();
            assert!(target.read(profile_policy::KEY).unwrap().is_none());
            // Exercise exactly the incoming preparation's nested owner.
            target.run(seed_stored_profiles).unwrap();
            assert_eq!(source.read(profile_policy::KEY).unwrap(), source_raw);
            assert!(
                target.read(profile_policy::KEY).unwrap().is_none(),
                "an absent target policy must remain absent during another owner's seed"
            );
            let handle = nova_sync::local_store().unwrap();
            let store = handle.lock().unwrap();
            assert!(
                store
                    .record(&source.domain(profile_policy::DOMAIN), "policy")
                    .is_some()
            );
            assert!(
                store
                    .record(&target.domain(profile_policy::DOMAIN), "policy")
                    .is_none()
            );
            assert!(
                store
                    .domain_digest(&target.domain(profile_policy::DOMAIN))
                    .is_none()
            );
        },
    );
}

#[test]
fn newer_invalid_activity_keeps_guard_during_older_valid_correction() {
    projection_fixture(
        concat!(
            module_path!(),
            "::newer_invalid_activity_keeps_guard_during_older_valid_correction"
        ),
        |bridge| {
            let domain = profile_domain(DOMAIN_VIEWING_ACTIVITY);
            persist_sync_snapshot(VIEWING_ACTIVITY_KEY, "{}", false).unwrap();
            remote_row(&domain, "series", Some("{invalid"));
            bridge.sync_apply_and_wait(vec![domain.clone()]);
            assert!(!writable_key(VIEWING_ACTIVITY_KEY));
            let corrected = serde_json::to_string(&ViewingActivity {
                phase: ViewingPhase::Active,
            })
            .unwrap();
            remote_row(&domain, "series", Some(&corrected));
            let newer_domain = domain.clone();
            BEFORE_SNAPSHOT_COMMIT.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                    remote_row(&newer_domain, "series", Some("{new invalid"));
                    assert!(
                        projected_activity(&[("series".into(), "{new invalid".into())]).is_err()
                    );
                }));
            });
            let retained = storage::try_get_str(VIEWING_ACTIVITY_KEY).unwrap();
            let rejected = Arc::new(AtomicBool::new(false));
            BEFORE_PROJECTION_REPLACEMENT.with(|slot| {
                *slot.borrow_mut() = Some(Box::new({
                    let rejected = rejected.clone();
                    let retained = retained.clone();
                    let domain = domain.clone();
                    move || {
                        assert_eq!(
                            storage::try_get_str(VIEWING_ACTIVITY_KEY).unwrap(),
                            retained,
                            "superseded correction must not write its old raw payload"
                        );
                        assert!(!writable_key(VIEWING_ACTIVITY_KEY));
                        assert!(
                            nova_sync::local_store()
                                .unwrap()
                                .lock()
                                .unwrap()
                                .pending_domains()
                                .contains(&domain)
                        );
                        rejected.store(true, Ordering::Release);
                    }
                }))
            });
            bridge.sync_apply_and_wait(vec![domain.clone()]);
            assert!(rejected.load(Ordering::Acquire));
            let owner = nova_sync::local_store().unwrap();
            assert!(owner.lock().unwrap().pending_domains().contains(&domain));
            assert!(
                !writable_key(VIEWING_ACTIVITY_KEY),
                "a superseded correction cannot clear the newer invalid guard"
            );
            assert_eq!(
                storage::try_get_str(VIEWING_ACTIVITY_KEY).unwrap(),
                retained
            );
            assert_eq!(
                owner
                    .lock()
                    .unwrap()
                    .record(&domain, "series")
                    .unwrap()
                    .value
                    .as_deref(),
                Some("{new invalid")
            );
            bridge.sync_apply_and_wait(vec![domain.clone()]);
            assert!(!writable_key(VIEWING_ACTIVITY_KEY));
            remote_row(&domain, "series", Some(&corrected));
            bridge.sync_apply_and_wait(vec![domain.clone()]);
            assert!(!owner.lock().unwrap().pending_domains().contains(&domain));
            assert!(writable_key(VIEWING_ACTIVITY_KEY));
        },
    );
}

#[test]
fn malformed_viewing_activity_blocks_only_its_owner_until_corrected_commit() {
    projection_fixture(
        concat!(
            module_path!(),
            "::malformed_viewing_activity_blocks_only_its_owner_until_corrected_commit"
        ),
        |bridge| {
            let domain = profile_domain(DOMAIN_VIEWING_ACTIVITY);
            persist_sync_snapshot(VIEWING_ACTIVITY_KEY, "{}", false).unwrap();
            let snapshot = storage::try_get_str(VIEWING_ACTIVITY_KEY).unwrap();
            let owner = nova_sync::local_store().unwrap();
            remote_row(&domain, "series", Some("{invalid"));
            bridge.sync_apply_and_wait(vec![domain.clone()]);
            assert!(!writable_key(VIEWING_ACTIVITY_KEY));
            assert_eq!(
                storage::try_get_str(VIEWING_ACTIVITY_KEY).unwrap(),
                snapshot
            );
            assert!(owner.lock().unwrap().pending_domains().contains(&domain));
            let other = profiles::create("Unblocked owner").unwrap();
            profiles::ProfileStore::for_profile(&other)
                .run(|| assert!(writable_key(VIEWING_ACTIVITY_KEY)));

            let corrected = serde_json::to_string(&ViewingActivity {
                phase: ViewingPhase::Active,
            })
            .unwrap();
            remote_row(&domain, "series", Some(&corrected));
            let before = format!("{:?}", owner.lock().unwrap());
            nova_storage::register_collection(
                "sync:records:hlc",
                nova_storage::CollectionKind::Array {
                    id_field: "id".into(),
                },
            );
            bridge.sync_apply_and_wait(vec![domain.clone()]);
            nova_storage::register_collection(
                "sync:records:hlc",
                nova_storage::CollectionKind::Object,
            );
            assert!(
                !writable_key(VIEWING_ACTIVITY_KEY),
                "failed correction must retain the write guard"
            );
            assert_eq!(format!("{:?}", owner.lock().unwrap()), before);
            assert_eq!(
                storage::try_get_str(VIEWING_ACTIVITY_KEY).unwrap(),
                snapshot
            );
            assert!(owner.lock().unwrap().pending_domains().contains(&domain));

            bridge.sync_apply_and_wait(vec![domain.clone()]);
            assert!(writable_key(VIEWING_ACTIVITY_KEY));
            assert!(!owner.lock().unwrap().pending_domains().contains(&domain));
            assert_eq!(
                read_viewing_activity(),
                HashMap::from([(
                    "series".into(),
                    ViewingActivity {
                        phase: ViewingPhase::Active
                    }
                )])
            );
        },
    );
}

fn seed_projection_addon(bridge: &Bridge, url: &str, label: &str) {
    bridge.ensure_desired_addon(url, true, Some(false), Some(label.into()));
    let mut state = bridge.shared.lock().unwrap();
    let entry = state.installed.iter_mut().find(|a| a.url == url).unwrap();
    entry.available = true;
    entry.manifest.name = label.into();
}

fn projection_fixture(name: &str, test: impl FnOnce(&Bridge)) {
    crate::app::profile_actions_tests::isolated(name, |fixture| {
        // Startup actors also save the shared Store. Join them before
        // seeding pending work or comparing complete transaction state.
        fixture.stop_actors();
        persistence::flush().unwrap();
        test(&fixture.bridge);
    });
}

fn remote_row(domain: &str, key: &str, raw: Option<&str>) {
    let owner = nova_sync::local_store().unwrap();
    let mut store = owner.lock().unwrap();
    store.set(
        domain,
        key,
        raw.map(str::to_owned),
        0,
        nova_sync::local_device().unwrap(),
    );
    store.mark_pending(domain);
    store.save().unwrap();
}

fn projection_state(bridge: &Bridge) -> String {
    let state = bridge.shared.lock().unwrap();
    serde_json::to_string(&(
        &state.entries,
        &state.progress,
        &state.continue_hidden,
        state
            .installed
            .iter()
            .map(|a| (&a.url, &a.label, a.enabled, a.generation))
            .collect::<Vec<_>>(),
    ))
    .unwrap()
}

fn old_progress() -> EpisodeProgress {
    EpisodeProgress {
        series_id: "show".into(),
        episode_id: "episode".into(),
        position_secs: 12.0,
        ..Default::default()
    }
}

#[test]
fn malformed_active_domains_keep_snapshot_inventory_and_pending_until_corrected() {
    projection_fixture(
        concat!(
            module_path!(),
            "::malformed_active_domains_keep_snapshot_inventory_and_pending_until_corrected"
        ),
        |bridge| {
            let old = old_progress();
            let progress_raw =
                serde_json::to_string(&HashMap::from([("episode", old.clone())])).unwrap();
            persist_sync_snapshot(EPISODE_PROGRESS_KEY, &progress_raw, false).unwrap();
            bridge
                .shared
                .lock()
                .unwrap()
                .progress
                .insert("episode".into(), old.clone());
            seed_projection_addon(bridge, "https://one.example", "One");
            seed_projection_addon(bridge, "https://two.example", "Two");
            let library: LibraryEntry = serde_json::from_value(
                serde_json::json!({"id":"movie", "type_":"movie", "name":"Old"}),
            )
            .unwrap();
            persist_sync_snapshot(
                "library",
                &serde_json::to_string(&vec![library.clone()]).unwrap(),
                false,
            )
            .unwrap();
            bridge.shared.lock().unwrap().entries = vec![library];
            let owner = nova_sync::local_store().unwrap();
            for (base, key, row, bad, corrected) in [
                (DOMAIN_PROGRESS, EPISODE_PROGRESS_KEY, "episode", r#"{"series_id":"show","episode_id":"episode","position_secs":"credential-payload"}"#.to_string(), serde_json::to_string(&old).unwrap()),
                (DOMAIN_ADDONS, "addons", "https://two.example", r#"{"enabled":"credential-payload"}"#.to_string(), r#"{"enabled":true,"label":"Two"}"#.to_string()),
                (DOMAIN_ADDONS, "addons", ADDON_ORDER_KEY, r#"["https://one.example",13]"#.to_string(), r#"["https://one.example","https://two.example"]"#.to_string()),
                (DOMAIN_LIBRARY, "library", "bad-library-row", r#"{"id":13,"type_":"movie","name":"credential-payload"}"#.to_string(), r#"{"id":"bad-library-row","type_":"movie","name":"Corrected"}"#.to_string()),
            ] {
                let domain = profile_domain(base);
                remote_row(&domain, row, Some(&bad));
                // Progress admission adds action-register metadata before the
                // projector runs. Preserve that admitted value byte for byte.
                let admitted = owner.lock().unwrap().record(&domain, row).unwrap().value.clone();
                if base == DOMAIN_PROGRESS {
                    assert!(serde_json::from_str::<EpisodeProgress>(admitted.as_deref().unwrap()).is_err());
                }
                let before = projection_state(bridge);
                let disk = storage::try_get_str(key).unwrap();
                bridge.sync_apply_and_wait(vec![domain.clone()]);
                assert_eq!(projection_state(bridge), before, "failed {base} must not publish partial state");
                assert_eq!(storage::try_get_str(key).unwrap(), disk);
                let diagnostic = nova_storage::last_error().unwrap().message;
                assert!(diagnostic.contains(base));
                assert!(diagnostic.contains("key fingerprint"));
                assert!(!diagnostic.contains("credential-payload"));
                assert!(!diagnostic.contains("https://"));
                let store = owner.lock().unwrap();
                assert!(store.pending_domains().contains(&domain));
                assert_eq!(store.record(&domain, row).unwrap().value, admitted);
                drop(store);
                remote_row(&domain, row, Some(&corrected));
                bridge.sync_apply_and_wait(vec![domain.clone()]);
                // Library key migration can change its digest; the next replay
                // acknowledges the migrated candidate using its captured basis.
                bridge.sync_apply_and_wait(vec![domain.clone()]);
                assert!(!owner.lock().unwrap().pending_domains().contains(&domain));
            }
            let addons_domain = profile_domain(DOMAIN_ADDONS);
            remote_row(&addons_domain, "https://two.example", None);
            bridge.sync_apply_and_wait(vec![addons_domain]);
            assert!(
                !bridge
                    .shared
                    .lock()
                    .unwrap()
                    .installed
                    .iter()
                    .any(|a| a.url == "https://two.example")
            );
            let library_domain = profile_domain(DOMAIN_LIBRARY);
            remote_row(
                &library_domain,
                &library::library_key("movie", "bad-library-row"),
                None,
            );
            bridge.sync_apply_and_wait(vec![library_domain]);
            assert!(
                !bridge
                    .shared
                    .lock()
                    .unwrap()
                    .entries
                    .iter()
                    .any(|entry| entry.id == "bad-library-row")
            );
            let progress_domain = profile_domain(DOMAIN_PROGRESS);
            remote_row(&progress_domain, "episode", None);
            bridge.sync_apply_and_wait(vec![progress_domain.clone()]);
            assert!(bridge.shared.lock().unwrap().progress.is_empty());
            assert_eq!(
                storage::try_get_str(EPISODE_PROGRESS_KEY)
                    .unwrap()
                    .as_deref(),
                Some("{}")
            );
            assert!(
                !owner
                    .lock()
                    .unwrap()
                    .pending_domains()
                    .contains(&progress_domain)
            );
        },
    );
}

#[test]
fn failed_projection_commit_preserves_queued_work_and_cannot_leak_through_later_save() {
    projection_fixture(
        concat!(
            module_path!(),
            "::failed_projection_commit_preserves_queued_work_and_cannot_leak_through_later_save"
        ),
        |bridge| {
            let old = old_progress();
            persist_sync_snapshot(
                EPISODE_PROGRESS_KEY,
                &serde_json::to_string(&HashMap::from([("episode", old.clone())])).unwrap(),
                false,
            )
            .unwrap();
            bridge
                .shared
                .lock()
                .unwrap()
                .progress
                .insert("episode".into(), old.clone());
            seed_projection_addon(bridge, "https://one.example", "One");
            let owner = nova_sync::local_store().unwrap();
            for (base, key, row, value) in [
                (
                    DOMAIN_PROGRESS,
                    EPISODE_PROGRESS_KEY,
                    "episode",
                    serde_json::to_string(&EpisodeProgress {
                        position_secs: 70.0,
                        ..old.clone()
                    })
                    .unwrap(),
                ),
                (
                    DOMAIN_ADDONS,
                    "addons",
                    "https://one.example",
                    r#"{"enabled":false,"label":"Changed"}"#.to_string(),
                ),
                (
                    DOMAIN_LIBRARY,
                    "library",
                    "movie",
                    r#"{"id":"movie","type_":"movie","name":"Changed"}"#.to_string(),
                ),
            ] {
                let domain = profile_domain(base);
                remote_row(&domain, row, Some(&value));
                {
                    let mut store = owner.lock().unwrap();
                    store.set(
                        "state03_unrelated",
                        "dirty",
                        Some("keep".into()),
                        0,
                        nova_sync::local_device().unwrap(),
                    );
                    store.queue_extra("state03_extra", Some("keep extra".into()));
                }
                let before_live = format!("{:?}", owner.lock().unwrap());
                let before_state = projection_state(bridge);
                let before_disk = nova_storage::try_scan_prefix("").unwrap();
                let before_snapshot = storage::try_get_str(key).unwrap();
                nova_storage::register_collection(
                    "sync:records:hlc",
                    nova_storage::CollectionKind::Array {
                        id_field: "id".into(),
                    },
                );
                bridge.sync_apply_and_wait(vec![domain.clone()]);
                nova_storage::register_collection(
                    "sync:records:hlc",
                    nova_storage::CollectionKind::Object,
                );
                assert_eq!(format!("{:?}", owner.lock().unwrap()), before_live);
                assert_eq!(projection_state(bridge), before_state);
                assert_eq!(nova_storage::try_scan_prefix("").unwrap(), before_disk);
                {
                    let mut store = owner.lock().unwrap();
                    store.set(
                        "state03_unrelated",
                        "later",
                        Some(format!("later-{base}")),
                        0,
                        nova_sync::local_device().unwrap(),
                    );
                    store.save().unwrap();
                    assert!(store.pending_domains().contains(&domain));
                }
                assert_eq!(storage::try_get_str(key).unwrap(), before_snapshot);
                assert_eq!(
                    nova_storage::try_get_str("state03_extra")
                        .unwrap()
                        .as_deref(),
                    Some("keep extra")
                );
                bridge.sync_apply_and_wait(vec![domain.clone()]);
                bridge.sync_apply_and_wait(vec![domain.clone()]);
                assert!(!owner.lock().unwrap().pending_domains().contains(&domain));
            }
        },
    );
}

#[test]
fn projection_acknowledges_original_basis_despite_remote_interleaving_and_unrelated_errors() {
    projection_fixture(
        concat!(
            module_path!(),
            "::projection_acknowledges_original_basis_despite_remote_interleaving_and_unrelated_errors"
        ),
        |bridge| {
            let domain = profile_domain(DOMAIN_PROGRESS);
            let first = serde_json::to_string(&old_progress()).unwrap();
            remote_row(&domain, "episode", Some(&first));
            let next_domain = domain.clone();
            BEFORE_SNAPSHOT_COMMIT.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                    io::record_write_failure(storage::Error::new(
                        storage::ErrorKind::Transaction,
                        "unrelated worker error",
                    ));
                    remote_row(&next_domain, "newer", Some(&first));
                }))
            });
            let rejected = Arc::new(AtomicBool::new(false));
            BEFORE_PROJECTION_REPLACEMENT.with(|slot| {
                *slot.borrow_mut() = Some(Box::new({
                    let rejected = rejected.clone();
                    let domain = domain.clone();
                    let bridge = bridge.clone();
                    move || {
                        assert!(
                            nova_sync::local_store()
                                .unwrap()
                                .lock()
                                .unwrap()
                                .pending_domains()
                                .contains(&domain),
                            "the rejected captured basis cannot acknowledge newer records"
                        );
                        assert!(!bridge.shared.lock().unwrap().progress.contains_key("newer"));
                        rejected.store(true, Ordering::Release);
                    }
                }))
            });
            bridge.sync_apply_and_wait(vec![domain.clone()]);
            assert!(rejected.load(Ordering::Acquire));
            assert!(bridge.shared.lock().unwrap().progress.contains_key("newer"));
            assert!(
                !nova_sync::local_store()
                    .unwrap()
                    .lock()
                    .unwrap()
                    .pending_domains()
                    .contains(&domain)
            );
            // A successful projector must acknowledge despite an unrelated
            // worker reporting an error while this projector prepares its write.
            remote_row(&domain, "newer", None);
            BEFORE_SNAPSHOT_COMMIT.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(|| {
                    io::record_write_failure(storage::Error::new(
                        storage::ErrorKind::Transaction,
                        "unrelated worker error",
                    ));
                }))
            });
            bridge.sync_apply_and_wait(vec![domain.clone()]);
            assert!(
                !nova_sync::local_store()
                    .unwrap()
                    .lock()
                    .unwrap()
                    .pending_domains()
                    .contains(&domain)
            );
        },
    );
}

#[test]
fn malformed_inactive_progress_preserves_snapshot_and_corrected_rows_match_active_projection() {
    projection_fixture(
        concat!(
            module_path!(),
            "::malformed_inactive_progress_preserves_snapshot_and_corrected_rows_match_active_projection"
        ),
        |bridge| {
            let inactive = profiles::create("Inactive").unwrap();
            let domain = nova_sync::profile_domain(&inactive, DOMAIN_PROGRESS);
            let key = profiles::storage_key_for(&inactive, EPISODE_PROGRESS_KEY);
            let raw = serde_json::to_string(&old_progress()).unwrap();
            remote_row(&domain, "episode", Some(&raw));
            project_inactive_profile(&inactive, &domain, DOMAIN_PROGRESS).unwrap();
            let old = nova_storage::try_get_str(&key).unwrap();
            remote_row(&domain, "episode", Some(r#"{"position_secs":"bad"}"#));
            assert!(project_inactive_profile(&inactive, &domain, DOMAIN_PROGRESS).is_err());
            assert_eq!(nova_storage::try_get_str(&key).unwrap(), old);
            assert!(
                nova_sync::local_store()
                    .unwrap()
                    .lock()
                    .unwrap()
                    .pending_domains()
                    .contains(&domain)
            );
            remote_row(&domain, "episode", Some(&raw));
            project_inactive_profile(&inactive, &domain, DOMAIN_PROGRESS).unwrap();
            let active_domain = profile_domain(DOMAIN_PROGRESS);
            remote_row(&active_domain, "episode", Some(&raw));
            bridge.sync_apply_and_wait(vec![active_domain]);
            let inactive_map: HashMap<String, EpisodeProgress> =
                serde_json::from_str(&nova_storage::try_get_str(&key).unwrap().unwrap()).unwrap();
            assert_eq!(
                serde_json::to_value(&inactive_map).unwrap(),
                serde_json::to_value(&bridge.shared.lock().unwrap().progress).unwrap()
            );
        },
    );
}

#[test]
fn malformed_inactive_domains_and_failed_commits_preserve_all_pending_work() {
    projection_fixture(
        concat!(
            module_path!(),
            "::malformed_inactive_domains_and_failed_commits_preserve_all_pending_work"
        ),
        |_bridge| {
            let id = profiles::create("Inactive").unwrap();
            let owner = nova_sync::local_store().unwrap();
            let progress = serde_json::to_string(&old_progress()).unwrap();
            let library_key = library::library_key("movie", "inactive-movie");
            for (base, snapshot, row, valid, bad) in [
                (
                    DOMAIN_PROGRESS,
                    EPISODE_PROGRESS_KEY,
                    "episode".to_string(),
                    progress,
                    r#"{"position_secs":"bad"}"#.to_string(),
                ),
                (
                    DOMAIN_LIBRARY,
                    "library",
                    library_key,
                    r#"{"id":"inactive-movie","type_":"movie","name":"Fixture"}"#.to_string(),
                    r#"{"id":false}"#.to_string(),
                ),
                (
                    DOMAIN_ADDONS,
                    "addons",
                    "https://inactive.example".to_string(),
                    r#"{"enabled":true,"label":"Fixture"}"#.to_string(),
                    r#"{"enabled":"credential"}"#.to_string(),
                ),
                (
                    DOMAIN_ADDONS,
                    "addons",
                    ADDON_ORDER_KEY.to_string(),
                    r#"["https://inactive.example"]"#.to_string(),
                    r#"[false]"#.to_string(),
                ),
            ] {
                let domain = nova_sync::profile_domain(&id, base);
                let snapshot_key = profiles::storage_key_for(&id, snapshot);
                remote_row(&domain, &row, Some(&valid));
                project_inactive_profile(&id, &domain, base).unwrap();
                let old_snapshot = nova_storage::try_get_str(&snapshot_key).unwrap();
                remote_row(&domain, &row, Some(&bad));
                let before_live = format!("{:?}", owner.lock().unwrap());
                let before_disk = nova_storage::try_scan_prefix("").unwrap();
                assert!(project_inactive_profile(&id, &domain, base).is_err());
                assert_eq!(format!("{:?}", owner.lock().unwrap()), before_live);
                assert_eq!(nova_storage::try_scan_prefix("").unwrap(), before_disk);
                remote_row(&domain, &row, Some(&valid));
                {
                    let mut store = owner.lock().unwrap();
                    store.set(
                        "state03_inactive_dirty",
                        "keep",
                        Some(base.into()),
                        0,
                        nova_sync::local_device().unwrap(),
                    );
                    store.queue_extra("state03_inactive_extra", Some("keep".into()));
                }
                let before_live = format!("{:?}", owner.lock().unwrap());
                let before_disk = nova_storage::try_scan_prefix("").unwrap();
                nova_storage::register_collection(
                    "sync:records:hlc",
                    nova_storage::CollectionKind::Array {
                        id_field: "id".into(),
                    },
                );
                assert!(project_inactive_profile(&id, &domain, base).is_err());
                nova_storage::register_collection(
                    "sync:records:hlc",
                    nova_storage::CollectionKind::Object,
                );
                assert_eq!(format!("{:?}", owner.lock().unwrap()), before_live);
                assert_eq!(nova_storage::try_scan_prefix("").unwrap(), before_disk);
                owner.lock().unwrap().save().unwrap();
                assert_eq!(
                    nova_storage::try_get_str(&snapshot_key).unwrap(),
                    old_snapshot
                );
                assert!(owner.lock().unwrap().pending_domains().contains(&domain));
                project_inactive_profile(&id, &domain, base).unwrap();
                assert!(!owner.lock().unwrap().pending_domains().contains(&domain));
            }
        },
    );
}

#[test]
fn fresh_uncached_addon_keeps_exact_identity_after_failed_commit_and_publication() {
    projection_fixture(
        concat!(
            module_path!(),
            "::fresh_uncached_addon_keeps_exact_identity_after_failed_commit_and_publication"
        ),
        |bridge| {
            // Addon::new normalizes this transport URL to a trailing slash.
            // The desired record's identity must remain exactly as received.
            let url = "http://127.0.0.1:1";
            let domain = profile_domain(DOMAIN_ADDONS);
            let owner = nova_sync::local_store().unwrap();
            remote_row(&domain, url, Some(r#"{"enabled":true,"label":"Fresh"}"#));
            owner
                .lock()
                .unwrap()
                .queue_extra("state03_fresh_unrelated", Some("keep".into()));
            let before_store = format!("{:?}", owner.lock().unwrap());
            let before_snapshot = storage::try_get_str("addons").unwrap();
            let before_state = projection_state(bridge);
            nova_storage::register_collection(
                "sync:records:hlc",
                nova_storage::CollectionKind::Array {
                    id_field: "id".into(),
                },
            );
            bridge.sync_apply_and_wait(vec![domain.clone()]);
            nova_storage::register_collection(
                "sync:records:hlc",
                nova_storage::CollectionKind::Object,
            );
            assert_eq!(format!("{:?}", owner.lock().unwrap()), before_store);
            assert_eq!(projection_state(bridge), before_state);
            assert!(bridge.shared.lock().unwrap().refreshing.is_empty());
            owner.lock().unwrap().save().unwrap();
            assert_eq!(storage::try_get_str("addons").unwrap(), before_snapshot);
            bridge.sync_apply_and_wait(vec![domain.clone()]);
            let rows = bridge.shared.lock().unwrap().installed.clone();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].url, url);
            assert_ne!(rows[0].generation, 0);
            assert!(bridge.shared.lock().unwrap().refreshing.contains(url));
            assert!(
                !bridge
                    .shared
                    .lock()
                    .unwrap()
                    .refreshing
                    .contains(&format!("{url}/"))
            );
            let snapshot = vec![AddonStore {
                url: url.into(),
                enabled: true,
                configure_ok: None,
                label: "Fresh".into(),
                capabilities: None,
            }];
            let durable: serde_json::Value =
                serde_json::from_str(&storage::try_get_str("addons").unwrap().unwrap()).unwrap();
            assert_eq!(durable, serde_json::to_value(&snapshot).unwrap());
            assert_eq!(
                owner
                    .lock()
                    .unwrap()
                    .records(&domain)
                    .iter()
                    .filter(|(key, _)| key != ADDON_ORDER_KEY)
                    .count(),
                1
            );
            assert!(!owner.lock().unwrap().pending_domains().contains(&domain));
        },
    );
}

#[test]
fn malformed_addon_identities_and_order_are_rejected_for_active_and_inactive_profiles() {
    projection_fixture(
        concat!(
            module_path!(),
            "::malformed_addon_identities_and_order_are_rejected_for_active_and_inactive_profiles"
        ),
        |bridge| {
            let inactive = profiles::create("Inactive").unwrap();
            for id in [profiles::current_id(), inactive.clone()] {
                let domain = nova_sync::profile_domain(&id, DOMAIN_ADDONS);
                let snapshot = profiles::storage_key_for(&id, "addons");
                for (key, raw) in [
                    (
                        "http://[",
                        r#"{"enabled":true,"label":"credential-payload"}"#,
                    ),
                    (ADDON_ORDER_KEY, r#"["http://["]"#),
                ] {
                    remote_row(&domain, key, Some(raw));
                    let before_store =
                        format!("{:?}", nova_sync::local_store().unwrap().lock().unwrap());
                    let before_disk = nova_storage::try_get_str(&snapshot).unwrap();
                    let before_state = projection_state(bridge);
                    if id == inactive {
                        let error = project_inactive_profile(&id, &domain, DOMAIN_ADDONS)
                            .unwrap_err()
                            .to_string();
                        assert!(error.contains("addons") && error.contains("key fingerprint"));
                        assert!(
                            !error.contains("http://[") && !error.contains("credential-payload")
                        );
                    } else {
                        bridge.sync_apply_and_wait(vec![domain.clone()]);
                        let error = nova_storage::last_error().unwrap().message;
                        assert!(error.contains("addons") && error.contains("key fingerprint"));
                        assert!(
                            !error.contains("http://[") && !error.contains("credential-payload")
                        );
                    }
                    assert_eq!(
                        format!("{:?}", nova_sync::local_store().unwrap().lock().unwrap()),
                        before_store
                    );
                    assert_eq!(nova_storage::try_get_str(&snapshot).unwrap(), before_disk);
                    assert_eq!(projection_state(bridge), before_state);
                    remote_row(&domain, key, None);
                    if id == inactive {
                        project_inactive_profile(&id, &domain, DOMAIN_ADDONS).unwrap();
                    } else {
                        bridge.sync_apply_and_wait(vec![domain.clone()]);
                    }
                    assert!(
                        !nova_sync::local_store()
                            .unwrap()
                            .lock()
                            .unwrap()
                            .pending_domains()
                            .contains(&domain)
                    );
                }
            }
        },
    );
}

#[test]
fn large_projection_maps_decode_each_record_once() {
    thread_local! { static PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
    #[derive(Serialize)]
    struct Counted(EpisodeProgress);
    impl<'de> Deserialize<'de> for Counted {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            PARSES.with(|count| count.set(count.get() + 1));
            EpisodeProgress::deserialize(deserializer).map(Self)
        }
    }
    let raw = serde_json::to_string(&old_progress()).unwrap();
    for count in [100, 10_000, 100_000] {
        let records: Vec<_> = (0..count)
            .map(|i| (format!("episode-{i}"), raw.clone()))
            .collect();
        PARSES.with(|parses| parses.set(0));
        let started = std::time::Instant::now();
        let result = projected_map::<Counted>(DOMAIN_PROGRESS, &records).unwrap();
        let elapsed = started.elapsed();
        assert_eq!(PARSES.with(std::cell::Cell::get), count);
        assert!(!result.is_empty());
        eprintln!(
            "STATE-03 map workload records={count}, parses={count}, elapsed_us={}",
            elapsed.as_micros()
        );
    }
}

#[test]
fn retiring_activity_keeps_disabled_release_and_fences_stale_release() {
    let generation = AtomicU64::new(4);
    retire_sync_request(&generation, 4);
    assert_eq!(generation.load(Ordering::Acquire), 5);
    assert!(release_sync_request(5, 4, true));
    // A recreated Activity enables sync and starts a newer request.
    generation.store(6, Ordering::Release);
    assert!(!release_sync_request(6, 4, false));
    // A retiring old Activity cannot invalidate the new request.
    retire_sync_request(&generation, 4);
    assert_eq!(generation.load(Ordering::Acquire), 6);
}

#[test]
fn spoiler_preference_sync_is_independent_and_respects_device_overrides() {
    let base = CacheSettings {
        show_unwatched_thumbs: false,
        ..Default::default()
    };
    let fields = vec![("spoiler_protection".into(), "true".into())];
    let merged = merge_settings_fields(&base, &fields);
    assert!(merged.spoiler_protection);
    assert!(!merged.show_unwatched_thumbs);
    let mut overridden = base.clone();
    overridden
        .sync_overrides
        .insert("spoiler_protection".into(), serde_json::json!(false));
    let retained = merge_settings_fields(&overridden, &fields);
    assert!(!retained.spoiler_protection);
    assert!(!retained.show_unwatched_thumbs);
}

#[test]
fn typed_library_migration_preserves_clocks_baselines_and_legacy_removals() {
    let mut store = nova_sync::Store::default();
    let domain = nova_sync::profile_domain("typed-test", DOMAIN_LIBRARY);
    let baseline_key = format!("sync:baseline:{domain}");
    // This is a socket/storage-free Store test: provide both local extras
    // that migration reads instead of falling through to the global DB.
    store.queue_extra(
        &format!("sync:library_legacy_removals:{domain}"),
        Some("{}".into()),
    );
    let film = serde_json::json!({"id":"123", "type_":"movie", "name":"Film"}).to_string();
    let show = serde_json::json!({"id":"123", "type_":"series", "name":"Show"}).to_string();
    store.queue_extra(
        &baseline_key,
        Some(serde_json::json!({"123":film}).to_string()),
    );
    store.set(&domain, "123", Some(film.clone()), 0, 1);
    let original = store.record(&domain, "123").unwrap().clone();
    migrate_library_keys(&mut store, &domain).unwrap();
    let movie_key = library::library_key("movie", "123");
    let series_key = library::library_key("series", "123");
    assert!(store.record(&domain, "123").is_none());
    assert_eq!(store.record(&domain, &movie_key), Some(&original));
    let baseline: std::collections::BTreeMap<String, String> =
        serde_json::from_str(&store.extra_value(&baseline_key).unwrap().unwrap()).unwrap();
    assert_eq!(baseline.get(&movie_key), Some(&film));
    let rows = [(movie_key.clone(), film, 0), (series_key.clone(), show, 0)];
    nova_sync::prepare_snapshot(&mut store, 1, &domain, &rows, None, false, false).unwrap();
    assert_eq!(store.records(&domain).len(), 2);
    // A real typed delete removes only the movie, preserving its series.
    nova_sync::prepare_snapshot(&mut store, 1, &domain, &rows[1..], None, false, false).unwrap();
    assert!(store.record(&domain, &movie_key).unwrap().is_deleted());
    assert!(!store.record(&domain, &series_key).unwrap().is_deleted());
    // A legacy bare-ID deletion still defeats older records from an
    // offline device upgraded later. A later explicit add may defeat it.
    store.set(&domain, "123", None, 0, 2);
    let removal = store.record(&domain, "123").unwrap().clone();
    let mut legacy = nova_sync::Store::default();
    let barriers_key = format!("sync:library_legacy_removals:{domain}");
    legacy.queue_extra(&barriers_key, Some("{}".into()));
    legacy.apply(&domain, "123", removal.clone());
    migrate_library_removals(&mut legacy, &domain).unwrap();
    assert!(legacy.record(&domain, "123").is_none());
    store.remove_migrated_record(&domain, "123");
    store.queue_extra(&barriers_key, legacy.extra_value(&barriers_key).unwrap());
    migrate_library_keys(&mut store, &domain).unwrap();
    assert_eq!(store.record(&domain, &series_key), Some(&removal));
    store.set(&domain, &series_key, Some(rows[1].1.clone()), 0, 1);
    migrate_library_keys(&mut store, &domain).unwrap();
    assert!(!store.record(&domain, &series_key).unwrap().is_deleted());
}

#[test]
fn legacy_live_rekey_preserves_ids_equal_to_another_titles_typed_key() {
    for reverse in [false, true] {
        let mut store = nova_sync::Store::default();
        let domain = nova_sync::profile_domain("legacy-collision", DOMAIN_LIBRARY);
        store.queue_extra(&format!("sync:baseline:{domain}"), Some("{}".into()));
        store.queue_extra(
            &format!("sync:library_legacy_removals:{domain}"),
            Some("{}".into()),
        );
        let opaque = library::library_key("movie", "x");
        let mut rows = vec![("x".to_owned(), "movie"), (opaque.clone(), "series")];
        if reverse {
            rows.reverse();
        }
        for (id, type_) in rows {
            store.set(
                &domain,
                &id,
                Some(serde_json::json!({"id":id,"type_":type_,"name":type_}).to_string()),
                0,
                1,
            );
        }
        migrate_library_keys(&mut store, &domain).unwrap();
        assert_eq!(store.records(&domain).len(), 2);
        let film: LibraryEntry = serde_json::from_str(
            store
                .record(&domain, &opaque)
                .unwrap()
                .value
                .as_ref()
                .unwrap(),
        )
        .unwrap();
        let show: LibraryEntry = serde_json::from_str(
            store
                .record(&domain, &library::library_key("series", &opaque))
                .unwrap()
                .value
                .as_ref()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(film.type_, "movie");
        assert_eq!(show.type_, "series");
        assert_eq!(show.id, opaque);
    }
}

#[test]
fn typed_tombstone_cannot_remove_an_unrelated_title_with_a_tuple_shaped_id() {
    let mut store = nova_sync::Store::default();
    let domain = nova_sync::profile_domain("tuple-test", DOMAIN_LIBRARY);
    store.queue_extra(&format!("sync:baseline:{domain}"), Some("{}".into()));
    store.queue_extra(
        &format!("sync:library_legacy_removals:{domain}"),
        Some("{}".into()),
    );
    let opaque_id = library::library_key("movie", "x");
    let series_key = library::library_key("series", &opaque_id);
    let raw =
        serde_json::json!({"id":opaque_id,"type_":"series","name":"Unrelated show"}).to_string();
    store.set(&domain, &series_key, Some(raw), 0, 1);
    store.set(&domain, &opaque_id, None, 0, 1);
    migrate_library_keys(&mut store, &domain).unwrap();
    assert!(!store.record(&domain, &series_key).unwrap().is_deleted());
    assert!(store.record(&domain, &opaque_id).unwrap().is_deleted());
}

#[test]
fn inactive_profiles_materialize_without_changing_local_selection() {
    const ROOT: &str = "NOVA_SYNC_PROFILE_TEST_ROOT";
    let Some(root) = std::env::var_os(ROOT) else {
        let root = std::env::temp_dir().join(format!(
            "nova-sync-profiles-{}-{}",
            std::process::id(),
            nova_config::now_ms()
        ));
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .env(ROOT, &root)
            .args([
                "--exact",
                "app::sync::tests::inactive_profiles_materialize_without_changing_local_selection",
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
    nova_storage::init_at(&PathBuf::from(root));
    let active = profiles::current_id();
    let active_key = profiles::storage_key_for(&active, "library");
    nova_storage::try_set_str(&active_key, "[]").unwrap();
    let bob_library = nova_sync::profile_domain("bob", DOMAIN_LIBRARY);
    let bob_settings = nova_sync::profile_domain("bob", DOMAIN_SETTINGS);
    let owner = nova_sync::local_store().unwrap();
    {
        let mut store = owner.lock().unwrap();
        store.set(
            &bob_library,
            &library::library_key("movie", "show"),
            Some(serde_json::to_string(&entry("show", 1)).unwrap()),
            0,
            9,
        );
        store.set(
            &bob_settings,
            "language",
            Some(serde_json::to_string(&nova_config::Language::Croatian).unwrap()),
            0,
            9,
        );
        store.save().unwrap();
    }
    let before = owner.lock().unwrap().digest();
    project_inactive_profile("bob", &bob_library, DOMAIN_LIBRARY).unwrap();
    project_inactive_profile("bob", &bob_settings, DOMAIN_SETTINGS).unwrap();
    assert_eq!(profiles::current_id(), active);
    assert_eq!(
        nova_storage::try_get_str(&active_key).unwrap().as_deref(),
        Some("[]")
    );
    let bob_raw = nova_storage::try_get_str(&profiles::storage_key_for("bob", "library"))
        .unwrap()
        .unwrap();
    let bob_entries: Vec<LibraryEntry> = serde_json::from_str(&bob_raw).unwrap();
    assert_eq!(bob_entries[0].id, "show");
    let settings: CacheSettings = serde_json::from_str(
        &nova_storage::try_get_str(&profiles::storage_key_for("bob", "settings"))
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(settings.language, nova_config::Language::Croatian);
    assert_eq!(
        owner.lock().unwrap().digest(),
        before,
        "projection cannot create a new action"
    );
    {
        let mut store = owner.lock().unwrap();
        store.set("profile_deletions", "bob", Some("1".into()), 0, 9);
        store.apply(
            &bob_library,
            &library::library_key("movie", "stale"),
            nova_sync::Record {
                value: Some(serde_json::to_string(&entry("stale", 2)).unwrap()),
                version: nova_sync::Version::new(nova_config::now_ms(), 0, 9, false),
            },
        );
        store.save().unwrap();
    }
    let mut stale_peer = nova_sync::Store::default();
    {
        let store = owner.lock().unwrap();
        for outbound in store.outbound(&std::collections::BTreeMap::new()) {
            stale_peer.apply(&outbound.domain, &outbound.key, outbound.record);
        }
    }
    project_inactive_profile("bob", &bob_library, DOMAIN_LIBRARY).unwrap();
    let retired_digest = {
        let store = owner.lock().unwrap();
        assert!(store.records(&bob_library).is_empty());
        assert!(
            store
                .record(&bob_library, &library::library_key("movie", "stale"))
                .unwrap()
                .is_deleted()
        );
        assert!(!store.pending_domains().contains(&bob_library));
        for outbound in store.outbound(&stale_peer.digest()) {
            stale_peer.apply(&outbound.domain, &outbound.key, outbound.record);
        }
        store.digest()
    };
    assert!(stale_peer.records(&bob_library).is_empty());
    assert_eq!(stale_peer.digest(), retired_digest);
    project_inactive_profile("bob", &bob_library, DOMAIN_LIBRARY).unwrap();
    assert_eq!(
        owner.lock().unwrap().digest(),
        retired_digest,
        "replaying retirement must not generate more actions"
    );
    assert_eq!(
        nova_storage::try_get_str(&profiles::storage_key_for("bob", "library"))
            .unwrap()
            .as_deref(),
        Some(bob_raw.as_str())
    );
    assert_eq!(profiles::current_id(), active);
}

#[cfg(feature = "desktop")]
#[test]
fn alias_projection_preserves_destination_types_without_new_actions() {
    let inventory = |kind: &str, parent: &str, episode: &str, aliases: &[&str]| {
        media_identity::TitleInventory {
            media_type: kind.into(),
            series_id: parent.into(),
            videos: vec![Video {
                id: episode.into(),
                extra: [
                    ("novaStreamIds".into(), serde_json::json!(aliases)),
                    (
                        "novaMetadataRevision".into(),
                        serde_json::json!(nova_providers::metadata_revision()),
                    ),
                ]
                .into(),
                ..Default::default()
            }],
        }
    };
    let native = ("native-season-a".to_owned(), "native-episode".to_owned());
    let canonical = ("tt100".to_owned(), "tt100:1:1".to_owned());
    let index = media_identity::IdentityIndex::new([
        inventory("anime", &native.0, &native.1, &[&canonical.1]),
        inventory("series", &canonical.0, &canonical.1, &[]),
    ]);
    let domain = "typed-alias-test";
    let mut store = nova_sync::Store::default();
    let old = EpisodeProgress {
        series_id: native.0.clone(),
        episode_id: native.1.clone(),
        history: Some(PlaybackHistory {
            type_: "anime".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let winner = EpisodeProgress {
        series_id: canonical.0.clone(),
        episode_id: canonical.1.clone(),
        history: Some(PlaybackHistory {
            type_: "series".into(),
            ..Default::default()
        }),
        watched: true,
        position_secs: 900.,
        duration_secs: 1800.,
        updated_at_secs: 100,
        play_count: 3,
        ..Default::default()
    };
    store.set(
        domain,
        &progress_map_key(&native.0, &native.1),
        Some(serde_json::to_string(&old).unwrap()),
        0,
        1,
    );
    store.set(
        domain,
        &progress_map_key(&canonical.0, &canonical.1),
        Some(serde_json::to_string(&winner).unwrap()),
        0,
        1,
    );
    let records = store.records(domain);
    let versions = records
        .iter()
        .map(|(key, _)| (key.clone(), store.record(domain, key).unwrap().clone()))
        .collect::<Vec<_>>();
    let clock = store.clock();
    let projected = resolve_progress_alias_groups(&store, domain, &index);
    let native_view = &projected[&progress_map_key(&native.0, &native.1)];
    assert_eq!(native_view.history.as_ref().unwrap().type_, "anime");
    assert_eq!(
        projected[&progress_map_key(&canonical.0, &canonical.1)]
            .history
            .as_ref()
            .unwrap()
            .type_,
        "series"
    );
    assert!(native_view.watched);
    assert_eq!(native_view.play_count, winner.play_count);
    assert_eq!(native_view.updated_at_secs, winner.updated_at_secs);
    assert_eq!(native_view.position_secs, winner.position_secs);
    assert_eq!(native_view.duration_secs, winner.duration_secs);
    assert_eq!(store.clock(), clock);
    assert_eq!(store.records(domain), records);
    for (key, record) in versions {
        assert_eq!(store.record(domain, &key), Some(&record));
    }

    // Received canonical history may have no cached inventory. Its known
    // destination type still survives a newer native anime action.
    let mut newer = winner.clone();
    newer.series_id = native.0.clone();
    newer.episode_id = native.1.clone();
    newer.history.as_mut().unwrap().type_ = "anime".into();
    store.set(
        domain,
        &progress_map_key(&native.0, &native.1),
        Some(serde_json::to_string(&newer).unwrap()),
        0,
        1,
    );
    let history_only = media_identity::IdentityIndex::with_progress(
        [inventory("anime", &native.0, &native.1, &[&canonical.1])],
        [canonical.clone()],
    );
    let projected = resolve_progress_alias_groups(&store, domain, &history_only);
    assert_eq!(
        projected[&progress_map_key(&canonical.0, &canonical.1)]
            .history
            .as_ref()
            .unwrap()
            .type_,
        "series"
    );

    // A manual canonical register may have no title history at all. A
    // newer native action must share facts without inventing an anime
    // canonical title when neither inventory nor history proves its type.
    let mut untyped = winner.clone();
    untyped.history = None;
    store.set(
        domain,
        &progress_map_key(&canonical.0, &canonical.1),
        Some(serde_json::to_string(&untyped).unwrap()),
        0,
        1,
    );
    store.set(
        domain,
        &progress_map_key(&native.0, &native.1),
        Some(serde_json::to_string(&newer).unwrap()),
        0,
        1,
    );
    let projected = resolve_progress_alias_groups(&store, domain, &history_only);
    let canonical_view = &projected[&progress_map_key(&canonical.0, &canonical.1)];
    assert!(canonical_view.history.is_none());
    assert_eq!(canonical_view.play_count, newer.play_count);
    assert_eq!(canonical_view.position_secs, newer.position_secs);
    assert!(canonical_view.watched);

    // Two inventories claiming different types for the same storage key
    // cannot license choosing either destination type arbitrarily.
    let ambiguous = media_identity::IdentityIndex::new([
        inventory("anime", &native.0, &native.1, &[&canonical.1]),
        inventory("series", &native.0, &native.1, &[&canonical.1]),
        inventory("series", &canonical.0, &canonical.1, &[]),
    ]);
    assert_eq!(ambiguous.progress_types.get(&native), Some(&None));
    let projected = resolve_progress_alias_groups(&store, domain, &ambiguous);
    assert!(!projected.contains_key(&progress_map_key(&native.0, &native.1)));
}

#[test]
fn synced_episode_aliases_agree_on_completion_and_explicit_unwatch() {
    const ROOT: &str = "NOVA_SYNC_ALIAS_TEST_ROOT";
    let Some(root) = std::env::var_os(ROOT) else {
        let root = std::env::temp_dir().join(format!(
            "nova-sync-alias-{}-{}",
            std::process::id(),
            nova_config::now_ms()
        ));
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .env(ROOT, &root)
            .args([
                "--exact",
                "app::sync::tests::synced_episode_aliases_agree_on_completion_and_explicit_unwatch",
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
    let series = "tt26743760";
    let native = "kitsu:50021:2";
    let canonical = "tt26743760:3:2";
    let updated = now_secs();
    let videos = |id: &str| {
        serde_json::from_value::<Vec<Video>>(serde_json::json!([
            {"id":id, "season":3, "episode":2, "name":"The Fire-Rat Cloak", "released":"2000-01-01",
             "novaMetadataRevision":nova_providers::metadata_revision(), "novaStreamIds":[native, canonical]},
            {"id":"tt26743760:3:3", "season":3, "episode":3, "released":"2999-01-01"}
        ])).unwrap()
    };
    write_episodes_cache_for("series", series, &videos(native));
    let mut source = nova_sync::Store::default();
    for (episode, position, watched, dev) in [(native, 1150.0, false, 1), (canonical, 0.0, true, 2)]
    {
        let p = EpisodeProgress {
            series_id: series.into(),
            episode_id: episode.into(),
            position_secs: position,
            duration_secs: 1440.0,
            watched,
            updated_at_secs: updated,
            ..Default::default()
        };
        source.set(
            &profile_domain(DOMAIN_PROGRESS),
            &progress_map_key(series, episode),
            Some(serde_json::to_string(&p).unwrap()),
            0,
            dev,
        );
    }
    let mut saved = entry(series, 1);
    saved.type_ = "series".into();
    source.set(
        &profile_domain(DOMAIN_LIBRARY),
        &library::library_key("series", series),
        Some(serde_json::to_string(&saved).unwrap()),
        0,
        2,
    );
    let owner = nova_sync::local_store().unwrap();
    {
        let mut target = owner.lock().unwrap();
        for (episode, _) in source.records(&profile_domain(DOMAIN_PROGRESS)) {
            target.apply(
                &profile_domain(DOMAIN_PROGRESS),
                &episode,
                source
                    .record(&profile_domain(DOMAIN_PROGRESS), &episode)
                    .unwrap()
                    .clone(),
            );
        }
        target.apply(
            &profile_domain(DOMAIN_LIBRARY),
            &library::library_key("series", series),
            source
                .record(
                    &profile_domain(DOMAIN_LIBRARY),
                    &library::library_key("series", series),
                )
                .unwrap()
                .clone(),
        );
        target.save().unwrap();
    }
    let digest = owner.lock().unwrap().digest();
    bridge.sync_apply_synchronously(vec![DOMAIN_LIBRARY.into(), DOMAIN_PROGRESS.into()]);
    assert!(
        bridge.shared.lock().unwrap().progress[&progress_map_key(series, native)].watched,
        "the native episode must honor completion under its confirmed canonical alias"
    );
    assert_eq!(app.get_home_continue().row_count(), 0);
    assert_eq!(app.get_home_upcoming().row_count(), 1);
    bridge.open_library_item(0);
    assert!(app.get_episode_rows().row_data(0).unwrap().watched);
    assert_eq!(
        app.get_episode_rows().row_data(0).unwrap().progress,
        0.0,
        "manual completion at zero position keeps its checkmark without a fake playback rail"
    );
    assert_eq!(
        owner.lock().unwrap().digest(),
        digest,
        "view reconciliation must not invent sync actions"
    );
    // This fixture bootstraps Shared directly without publishing a loaded
    // profile allocation. Keep its alias/digest checks in the explicit
    // synchronous compatibility scope after starting the checkpoint writer.
    let worker = persistence::start().unwrap();
    let native_record = owner
        .lock()
        .unwrap()
        .record(
            &profile_domain(DOMAIN_PROGRESS),
            &progress_map_key(series, native),
        )
        .unwrap()
        .clone();
    let map = {
        let mut state = bridge.shared.lock().unwrap();
        state.progress.insert(
            progress_map_key("other", "other:1:1"),
            EpisodeProgress {
                series_id: "other".into(),
                episode_id: "other:1:1".into(),
                position_secs: 100.0,
                duration_secs: 1000.0,
                updated_at_secs: now_secs(),
                ..Default::default()
            },
        );
        state.progress.clone()
    };
    write_progress_map(&map);
    persistence::flush().unwrap();
    assert_eq!(
        owner
            .lock()
            .unwrap()
            .record(
                &profile_domain(DOMAIN_PROGRESS),
                &progress_map_key(series, native)
            )
            .unwrap(),
        &native_record,
        "an unrelated save must not turn an alias view into a new watch action"
    );
    {
        let mut state = bridge.shared.lock().unwrap();
        Bridge::set_episode_watched_locked(&mut state.progress, series, native, false);
        let p = state
            .progress
            .get_mut(&progress_map_key(series, native))
            .unwrap();
        p.updated_at_secs = updated;
        p.unwatched_at_secs = updated;
    }
    bridge.persist_and_refresh_progress();
    bridge.sync_apply_synchronously(vec![DOMAIN_PROGRESS.into()]);
    assert!(!app.get_episode_rows().row_data(0).unwrap().watched);
    assert_eq!(app.get_episode_rows().row_data(0).unwrap().progress, 0.0);
    assert_eq!(app.get_home_upcoming().row_count(), 0);
    let after_unwatch = owner.lock().unwrap().digest();
    // Another device can display the canonical ID from a cold cache.
    // Completion/unwatch agree in either representation, even within the
    // same Unix second; action HLCs, not timestamp heuristics, decide.
    let canonical_videos = videos(canonical);
    write_episodes_cache_for("series", series, &canonical_videos);
    bridge.show_episode_picker(series.into(), canonical_videos);
    assert!(!app.get_episode_rows().row_data(0).unwrap().watched);
    assert_eq!(owner.lock().unwrap().digest(), after_unwatch);
    {
        let mut state = bridge.shared.lock().unwrap();
        Bridge::set_episode_watched_locked(&mut state.progress, series, canonical, true);
        state
            .progress
            .get_mut(&progress_map_key(series, canonical))
            .unwrap()
            .updated_at_secs = updated;
    }
    bridge.persist_and_refresh_progress();
    bridge.sync_apply_synchronously(vec![DOMAIN_PROGRESS.into()]);
    assert!(app.get_episode_rows().row_data(0).unwrap().watched);
    let after_rewatch = owner.lock().unwrap().digest();
    let native_videos = videos(native);
    write_episodes_cache_for("series", series, &native_videos);
    bridge.show_episode_picker(series.into(), native_videos);
    assert!(app.get_episode_rows().row_data(0).unwrap().watched);
    assert_eq!(app.get_home_continue().row_count(), 0);
    assert_eq!(app.get_home_upcoming().row_count(), 1);
    assert_eq!(owner.lock().unwrap().digest(), after_rewatch);
    assert!(
        !bridge.sync_reconcile_progress_aliases(),
        "repeated reconciliation is idle"
    );
    drop(worker);
    let restored = nova_sync::Store::try_load().unwrap();
    assert_eq!(restored.digest(), after_rewatch);
    assert!(read_progress_map()[&progress_map_key(series, native)].watched);
}

#[test]
fn progress_aliases_reject_stale_ambiguous_and_number_only_links() {
    let video = |id: &str, alias: Option<&str>, revision: u64| {
        let mut v = Video {
            id: id.into(),
            season: Some(3),
            episode: Some(2),
            ..Default::default()
        };
        if let Some(alias) = alias {
            v.extra
                .insert("novaMetadataRevision".into(), serde_json::json!(revision));
            v.extra
                .insert("novaStreamIds".into(), serde_json::json!([alias]));
        }
        v
    };
    let revision = nova_providers::metadata_revision();
    assert!(
        episode_progress_alias_groups(&[video("a", None, revision), video("b", None, revision)])
            .is_empty()
    );
    assert!(
        episode_progress_alias_groups(&[video("a", Some("tt1:3:2"), revision.wrapping_add(1))])
            .is_empty()
    );
    assert!(
        episode_progress_alias_groups(&[
            video("a", Some("tt1:3:2"), revision),
            video("b", Some("tt1:3:2"), revision)
        ])
        .is_empty()
    );
    assert_eq!(
        episode_progress_alias_groups(&[video("a", Some("tt1:3:2"), revision)]),
        vec![("a".into(), vec!["a".into(), "tt1:3:2".into()])]
    );
}

#[test]
fn projection_origin_is_nested_and_thread_local() {
    let outer = ApplyingGuard::new();
    {
        let _inner = ApplyingGuard::new();
        assert!(applying());
    }
    assert!(applying());
    assert!(!std::thread::spawn(applying).join().unwrap());
    drop(outer);
    assert!(!applying());
}

fn entry(id: &str, added_at_secs: u64) -> LibraryEntry {
    LibraryEntry {
        id: id.into(),
        type_: "movie".into(),
        name: id.into(),
        year: String::new(),
        poster_url: String::new(),
        background_url: String::new(),
        genres: Vec::new(),
        description: String::new(),
        categories: Vec::new(),
        watch_status: WatchStatus::Auto,
        imported_tracking_status: None,
        added_at_secs,
    }
}

#[test]
fn backfill_assigns_saved_order_once() {
    let mut entries = vec![entry("a", 0), entry("b", 0), entry("c", 5)];
    assert!(backfill_added_at(&mut entries));
    assert_eq!(entries[0].added_at_secs, 1);
    assert_eq!(entries[1].added_at_secs, 2);
    assert_eq!(entries[2].added_at_secs, 5);
    // Idempotent: a second pass changes nothing.
    assert!(!backfill_added_at(&mut entries));
}

fn stores(urls: &[&str]) -> Vec<AddonStore> {
    urls.iter()
        .map(|u| AddonStore {
            capabilities: None,
            url: u.to_string(),
            enabled: true,
            configure_ok: None,
            label: u.to_string(),
        })
        .collect()
}

#[test]
fn addon_order_record_round_trips() {
    let addons = stores(&["https://b.example", "https://a.example"]);
    let (key, json, ts) = addon_order_record(&addons);
    assert_eq!(key, ADDON_ORDER_KEY);
    assert_eq!(ts, 0);
    let back: Vec<String> = serde_json::from_str(&json).unwrap();
    assert_eq!(back, vec!["https://b.example", "https://a.example"]);
}

#[test]
fn sort_by_order_lists_known_first_and_appends_unknown() {
    let current = vec!["a".to_string(), "b".to_string(), "c".to_string()];
    // Reversed mesh order wins wholesale.
    assert_eq!(
        sort_by_order(current.clone(), &["c".to_string(), "a".to_string()]),
        vec!["c".to_string(), "a".to_string(), "b".to_string()]
    );
    // Unknown urls keep trailing relative order; stale entries drop out.
    assert_eq!(
        sort_by_order(current.clone(), &["c".to_string(), "z".to_string()]),
        vec!["c".to_string(), "a".to_string(), "b".to_string()]
    );
    // Empty order keeps everything as-is.
    assert_eq!(sort_by_order(current.clone(), &Vec::new()), current);
}

#[test]
fn pairing_a_device_with_a_shorter_addon_order_keeps_the_users_order() {
    let v = |s: &[&str]| s.iter().map(|u| u.to_string()).collect::<Vec<_>>();
    // The phone's long-standing order versus a new device's newer list
    // that only knows Cinemeta, or plain Torrentio and Cinemeta.
    let phone = v(&["tb-torrentio", "torrentio", "cinemeta"]);
    assert_eq!(merge_addon_order(&v(&["cinemeta"]), &phone), phone);
    assert_eq!(
        merge_addon_order(&v(&["torrentio", "cinemeta"]), &phone),
        phone
    );
    // A newer explicit reorder of every addon still wins outright.
    let reordered = v(&["cinemeta", "torrentio", "tb-torrentio"]);
    assert_eq!(merge_addon_order(&reordered, &phone), reordered);
    // Addons only the older side has keep their neighbours.
    assert_eq!(
        merge_addon_order(&v(&["b", "d"]), &v(&["a", "b", "c", "d", "e"])),
        v(&["a", "b", "c", "d", "e"])
    );

    // Commutative over record order: the newer version is authoritative.
    let record = |urls: &[&str], ts: u64, dev: u64| nova_sync::Record {
        value: Some(serde_json::to_string(urls).unwrap()),
        version: nova_sync::Version::new(ts, 0, dev, false),
    };
    let old = record(&["tb-torrentio", "torrentio", "cinemeta"], 1_000, 1);
    let new = record(&["cinemeta"], 2_000, 2);
    let merged = merge_addon_order_records(&old, &new).unwrap();
    assert_eq!(merge_addon_order_records(&new, &old).unwrap(), merged);
    assert_eq!(serde_json::from_str::<Vec<String>>(&merged).unwrap(), phone);
}

#[test]
fn synced_order_leaves_unlisted_addons_in_local_order() {
    let v = |s: &[&str]| s.iter().map(|u| u.to_string()).collect::<Vec<_>>();
    // Records arrive sorted by URL; the local order must decide for any
    // addon the winning order does not list.
    assert_eq!(
        sort_by_synced_order(
            v(&[
                "https://a-torrentio",
                "https://b-tb-torrentio",
                "https://cinemeta"
            ]),
            &v(&[
                "https://b-tb-torrentio",
                "https://a-torrentio",
                "https://cinemeta"
            ]),
            &v(&["https://cinemeta"]),
        ),
        v(&[
            "https://cinemeta",
            "https://b-tb-torrentio",
            "https://a-torrentio"
        ])
    );
}

#[test]
fn interval_preset_round_trips_and_clamps() {
    assert_eq!(SYNC_INTERVAL_PRESETS.len(), 4);
    for (i, secs) in SYNC_INTERVAL_PRESETS.iter().enumerate() {
        assert_eq!(sync_interval_preset(i as i32), *secs);
        assert_eq!(sync_interval_index(*secs), i as i32);
    }
    // Out-of-range indices clamp instead of panicking.
    assert_eq!(sync_interval_preset(-1), 30);
    assert_eq!(sync_interval_preset(99), 900);
    // In-between and out-of-range values snap to the nearest preset.
    assert_eq!(sync_interval_index(0), 0);
    assert_eq!(sync_interval_index(61), 1);
    assert_eq!(sync_interval_index(200), 2);
    assert_eq!(sync_interval_index(600), 3);
    assert_eq!(sync_interval_index(10_000), 3);
}

#[test]
fn progress_values_ignore_unknown_fields() {
    // A newer peer may add fields to the record; older builds must still
    // read it instead of dropping the episode's progress.
    let p: EpisodeProgress = serde_json::from_str(
            r#"{"series_id":"s","episode_id":"e","position_secs":12.5,"duration_secs":600.0,"watched":false,"play_count":3,"updated_at_secs":99,"future_field":true}"#,
        )
        .unwrap();
    assert_eq!(p.position_secs, 12.5);
    assert_eq!(p.play_count, 3);
    assert_eq!(p.updated_at_secs, 99);
}

fn prog(
    pos: f64,
    dur: f64,
    watched: bool,
    unwatched_at: u64,
    plays: u32,
    at: u64,
) -> EpisodeProgress {
    EpisodeProgress {
        series_id: "s".into(),
        episode_id: "e".into(),
        position_secs: pos,
        duration_secs: dur,
        watched,
        unwatched_at_secs: unwatched_at,
        play_count: plays,
        updated_at_secs: at,
        history: None,
        manual_watch_action: None,
    }
}

#[test]
fn merge_stale_unwatched_never_clobbers_watched() {
    // The regression: B watched to 30% (newer) while A had finished.
    let local = prog(1800.0, 1800.0, true, 0, 2, 100);
    let remote = prog(900.0, 1800.0, false, 0, 1, 110);
    let merged = merge_progress(Some(&local), &remote);
    assert!(merged.watched);
    assert_eq!(merged.position_secs, 1800.0);
    assert_eq!(merged.play_count, 2);
    assert_eq!(merged.updated_at_secs, 110);
    // Symmetric: watched on the remote side wins too.
    let merged = merge_progress(Some(&remote), &local);
    assert!(merged.watched);
    assert_eq!(merged.position_secs, 1800.0);
}

#[test]
fn merge_explicit_unwatch_wins_and_rewatch_recovers() {
    // Explicit unwatch (zeroed position + fresh intent) beats stale watched.
    let watched = prog(1800.0, 1800.0, true, 0, 2, 100);
    let unwatch = prog(0.0, 1800.0, false, 110, 2, 110);
    let merged = merge_progress(Some(&watched), &unwatch);
    assert!(!merged.watched);
    assert_eq!(merged.position_secs, 0.0);
    // Watching again clears the intent: the rewatch wins next time.
    let rewatch = prog(1800.0, 1800.0, true, 0, 3, 120);
    let merged = merge_progress(Some(&unwatch), &rewatch);
    assert!(merged.watched);
    assert_eq!(merged.play_count, 3);
    // And the stale unwatch never resurrects against the rewatch.
    let merged = merge_progress(Some(&rewatch), &unwatch);
    assert!(merged.watched);
}

#[test]
fn merge_both_unwatched_is_recency() {
    // Deliberate rewinds survive: newer (lower) position wins.
    let older = prog(900.0, 1800.0, false, 0, 1, 100);
    let newer = prog(120.0, 1800.0, false, 0, 1, 110);
    let merged = merge_progress(Some(&older), &newer);
    assert!(!merged.watched);
    assert_eq!(merged.position_secs, 120.0);
    // A cleared resume (fresh zero, no unwatch intent) wins as an update.
    let cleared = prog(0.0, 1800.0, false, 0, 1, 120);
    let merged = merge_progress(Some(&newer), &cleared);
    assert_eq!(merged.position_secs, 0.0);
}

#[test]
fn merge_none_local_passes_through() {
    let remote = prog(10.0, 100.0, false, 0, 1, 50);
    assert_eq!(
        serde_json::to_string(&merge_progress(None, &remote)).unwrap(),
        serde_json::to_string(&remote).unwrap()
    );
}

#[test]
fn format_ago_buckets() {
    // The language is process-wide: run under the same lock the `text`
    // tests take so a concurrent Croatian test cannot shift these strings.
    crate::app::text::with_language(Language::English, || {
        let now = now_secs();
        assert_eq!(format_ago(now), "0s ago");
        assert_eq!(format_ago(now.saturating_sub(45)), "45s ago");
        assert_eq!(format_ago(now.saturating_sub(180)), "3m ago");
        assert_eq!(format_ago(now.saturating_sub(7200)), "2h ago");
        // Future timestamps (clock skew) clamp to zero, never underflow.
        assert_eq!(format_ago(now + 1000), "0s ago");
    });
}

#[test]
fn status_text_reports_states() {
    crate::app::text::with_language(Language::English, || {
        let mut status = nova_sync::SyncStatus::default();
        assert_eq!(sync_status_text(&status), "Add a peer to start syncing");
        status.peer_count = 2;
        assert_eq!(sync_status_text(&status), "Not synced yet");
        status.syncing = true;
        assert_eq!(sync_status_text(&status), "Syncing…");
        status.syncing = false;
        status.last_error = Some("boom".into());
        assert_eq!(sync_status_text(&status), "Last sync failed: boom");
    });
}

#[test]
fn sync_completion_includes_addon_transfers_validation_and_retry_states() {
    use addon_packages::PackageSyncStatus;
    crate::app::text::with_language(Language::English, || {
        let mut records = nova_sync::SyncStatus {
            peer_count: 1,
            last_sync_secs: now_secs(),
            ..Default::default()
        };
        let mut packages = PackageSyncStatus {
            pending: 1,
            transferring: 1,
            ..Default::default()
        };
        assert_eq!(
            sync_status_with_packages(&records, packages),
            "Syncing addons… (1 remaining)"
        );
        records.syncing = true;
        assert_eq!(
            sync_status_with_packages(&records, packages),
            "Syncing…\nSyncing addons… (1 remaining)"
        );
        records.syncing = false;
        packages.transferring = 0;
        packages.retry_secs = Some(20);
        assert_eq!(
            sync_status_with_packages(&records, packages),
            "Addon sync incomplete: 1 pending · retrying in 20s"
        );
        packages.retry_secs = None;
        assert_eq!(
            sync_status_with_packages(&records, packages),
            "Sync incomplete: waiting for addons (1)"
        );
        records.last_error = Some("offline".into());
        assert_eq!(
            sync_status_with_packages(&records, packages),
            "Last sync failed: offline\nSync incomplete: waiting for addons (1)"
        );
        records.last_error = None;
        records.peer_count = 0;
        assert_eq!(
            sync_status_with_packages(&records, packages),
            "Add a peer to start syncing\nSync incomplete: waiting for addons (1)"
        );
        records.peer_count = 1;
        packages = PackageSyncStatus {
            sending: 1,
            ..Default::default()
        };
        assert_eq!(
            sync_status_with_packages(&records, packages),
            "Sending addons… (1)"
        );
        assert!(
            sync_status_with_packages(&records, PackageSyncStatus::default())
                .starts_with("Last synced ")
        );
    });
    crate::app::text::with_language(Language::Croatian, || {
        let records = nova_sync::SyncStatus {
            peer_count: 1,
            ..Default::default()
        };
        assert_eq!(
            sync_status_with_packages(
                &records,
                PackageSyncStatus {
                    pending: 2,
                    transferring: 1,
                    ..Default::default()
                }
            ),
            "Sinkronizacija dodataka… (preostalo: 2)"
        );
    });
}

#[test]
fn automatic_source_retry_is_device_local_and_rejects_remote_changes() {
    let local = CacheSettings {
        auto_retry_streams: true,
        ..Default::default()
    };
    assert!(!setting_can_override("auto_retry_streams"));
    assert!(
        !settings_fields(&local)
            .iter()
            .any(|(key, _, _)| key == "auto_retry_streams")
    );
    let merged = merge_settings_fields(&local, &[("auto_retry_streams".into(), "false".into())]);
    assert!(merged.auto_retry_streams);
    let older: CacheSettings = serde_json::from_value(
        serde_json::json!({"enabled": false,"format":"webp","quality":85,"downscale":true}),
    )
    .unwrap();
    assert!(!older.auto_retry_streams);
}

#[test]
fn listening_effects_stay_device_local_on_publish_and_receive() {
    let local = CacheSettings {
        dialogue_boost: true,
        loudness_normalization: false,
        night_mode: true,
        ..CacheSettings::default()
    };
    let fields = ["dialogue_boost", "loudness_normalization", "night_mode"];
    let published = settings_fields(&local);
    for field in fields {
        assert!(!setting_can_override(field));
        assert!(!published.iter().any(|(key, _, _)| key == field));
    }
    let remote = vec![
        ("dialogue_boost".into(), "false".into()),
        ("loudness_normalization".into(), "true".into()),
        ("night_mode".into(), "false".into()),
    ];
    let merged = merge_settings_fields(&local, &remote);
    assert!(merged.dialogue_boost && merged.night_mode);
    assert!(!merged.loudness_normalization);
}

#[test]
fn tmdb_recommendation_key_syncs_and_preserves_unrelated_settings() {
    assert!(setting_can_override("tmdb_api_key"));
    let local = CacheSettings {
        tmdb_api_key: "0123456789abcdef0123456789abcdef".into(),
        ..Default::default()
    };
    let fields = settings_fields(&local);
    let key = fields
        .iter()
        .find(|(field, _, _)| field == "tmdb_api_key")
        .unwrap();
    let merged =
        merge_settings_fields(&CacheSettings::default(), &[(key.0.clone(), key.1.clone())]);
    assert_eq!(merged.tmdb_api_key, local.tmdb_api_key);
    assert_eq!(merged.language, Language::English);
    let cleared = merge_settings_fields(&merged, &[("tmdb_api_key".into(), "\"\"".into())]);
    assert!(cleared.tmdb_api_key.is_empty());
}

#[test]
fn casting_remux_buffer_syncs_validated_choices_and_preserves_device_override() {
    let key = "casting_remux_buffer";
    assert!(setting_can_override(key));
    let local = CacheSettings {
        casting_remux_buffer: nova_config::CastingRemuxBuffer::Mib128,
        ..Default::default()
    };
    let fields: HashMap<_, _> = settings_fields(&local)
        .into_iter()
        .map(|(key, value, _)| (key, value))
        .collect();
    assert_eq!(fields[key], "\"128_mib\"");
    let remote = vec![(key.into(), "\"256_mib\"".into())];
    let merged = merge_settings_fields(&local, &remote);
    assert_eq!(
        merged.casting_remux_buffer,
        nova_config::CastingRemuxBuffer::Mib256
    );
    assert_eq!(
        merged.keep_controls_visible_while_paused,
        local.keep_controls_visible_while_paused
    );
    let mut local = local;
    local
        .sync_overrides
        .insert(key.into(), serde_json::json!("128_mib"));
    let merged = merge_settings_fields(&local, &remote);
    assert_eq!(
        merged.casting_remux_buffer,
        nova_config::CastingRemuxBuffer::Mib128
    );
    assert_eq!(merged.sync_overrides[key], serde_json::json!("256_mib"));
    let published: HashMap<_, _> = settings_fields_for_records(&merged, &remote)
        .into_iter()
        .map(|(key, value, _)| (key, value))
        .collect();
    assert_eq!(published[key], "\"256_mib\"");
}

#[test]
fn paused_controls_sync_independently_and_support_device_override() {
    let local = CacheSettings {
        keep_controls_visible_while_paused: true,
        ..Default::default()
    };
    let fields: HashMap<_, _> = settings_fields(&local)
        .into_iter()
        .map(|(key, value, _)| (key, value))
        .collect();
    assert_eq!(
        fields
            .get("keep_controls_visible_while_paused")
            .map(String::as_str),
        Some("true")
    );
    assert!(setting_can_override("keep_controls_visible_while_paused"));
    let merged = merge_settings_fields(
        &local,
        &[("keep_controls_visible_while_paused".into(), "false".into())],
    );
    assert!(!merged.keep_controls_visible_while_paused);
    assert_eq!(merged.auto_next_episode, local.auto_next_episode);
    assert_eq!(merged.show_chapters, local.show_chapters);
    let mut overridden = local;
    overridden.sync_overrides.insert(
        "keep_controls_visible_while_paused".into(),
        serde_json::json!(true),
    );
    let remote = vec![("keep_controls_visible_while_paused".into(), "false".into())];
    let merged = merge_settings_fields(&overridden, &remote);
    assert!(
        merged.keep_controls_visible_while_paused,
        "device value remains effective"
    );
    assert_eq!(
        merged.sync_overrides["keep_controls_visible_while_paused"],
        serde_json::json!(false)
    );
    let published: HashMap<_, _> = settings_fields_for_records(&merged, &remote)
        .into_iter()
        .map(|(key, value, _)| (key, value))
        .collect();
    assert_eq!(
        published["keep_controls_visible_while_paused"], "false",
        "local override must never publish into account settings"
    );
}

#[test]
fn automatic_next_episode_syncs_independently_and_supports_override() {
    let local = CacheSettings {
        auto_next_episode: true,
        ..Default::default()
    };
    let fields: HashMap<_, _> = settings_fields(&local)
        .into_iter()
        .map(|(key, value, _)| (key, value))
        .collect();
    assert_eq!(
        fields.get("auto_next_episode").map(String::as_str),
        Some("true")
    );
    assert!(setting_can_override("auto_next_episode"));
    let merged = merge_settings_fields(&local, &[("auto_next_episode".into(), "false".into())]);
    assert!(!merged.auto_next_episode);
    assert!(merged.prefetch_next_episode_streams);
}

#[test]
fn automatic_intro_skip_is_independent_and_can_be_overridden() {
    let settings = CacheSettings {
        intro_skip_mode: nova_config::IntroSkipMode::Auto,
        intro_skip_confidence: nova_config::IntroSkipConfidence::High,
        ..Default::default()
    };
    let fields: HashMap<_, _> = settings_fields(&settings)
        .into_iter()
        .map(|(key, value, _)| (key, value))
        .collect();
    assert_eq!(
        fields.get("intro_skip_mode").map(String::as_str),
        Some("\"auto\"")
    );
    assert!(setting_can_override("intro_skip_mode"));
    assert!(setting_can_override("intro_skip_confidence"));
    assert_eq!(
        fields.get("intro_skip_confidence").map(String::as_str),
        Some("\"high\"")
    );
    let merged = merge_settings_fields(
        &settings,
        &[("intro_skip_confidence".into(), "\"low\"".into())],
    );
    assert_eq!(
        merged.intro_skip_confidence,
        nova_config::IntroSkipConfidence::Low
    );
    assert_eq!(merged.intro_skip_mode, nova_config::IntroSkipMode::Auto);
    assert_eq!(
        CacheSettings::default().intro_skip_mode,
        nova_config::IntroSkipMode::Prompt
    );
}

#[test]
fn next_episode_prefetch_syncs_and_can_be_overridden() {
    let settings = CacheSettings {
        prefetch_next_episode_streams: false,
        ..Default::default()
    };
    let fields: HashMap<_, _> = settings_fields(&settings)
        .into_iter()
        .map(|(key, value, _)| (key, value))
        .collect();
    assert_eq!(
        fields
            .get("prefetch_next_episode_streams")
            .map(String::as_str),
        Some("false")
    );
    assert!(setting_can_override("prefetch_next_episode_streams"));
}

#[test]
fn loading_status_text_syncs_and_respects_a_local_override() {
    let local = CacheSettings::default();
    assert!(setting_can_override("show_stream_loading_text"));
    assert!(
        settings_fields(&local)
            .iter()
            .any(|(key, value, _)| key == "show_stream_loading_text" && value == "true")
    );
    let incoming = vec![("show_stream_loading_text".into(), "false".into())];
    assert!(!merge_settings_fields(&local, &incoming).show_stream_loading_text);
    let local = CacheSettings {
        sync_overrides: std::collections::BTreeMap::from([(
            "show_stream_loading_text".into(),
            serde_json::json!(true),
        )]),
        ..local
    };
    assert!(merge_settings_fields(&local, &incoming).show_stream_loading_text);
}

#[test]
fn chapter_display_syncs_and_can_be_overridden() {
    let local = CacheSettings::default();
    assert!(local.show_chapters);
    assert!(setting_can_override("show_chapters"));
    let fields: HashMap<_, _> = settings_fields(&local)
        .into_iter()
        .map(|(key, value, _)| (key, value))
        .collect();
    assert_eq!(
        fields.get("show_chapters").map(String::as_str),
        Some("true")
    );
    let merged = merge_settings_fields(&local, &[("show_chapters".into(), "false".into())]);
    assert!(!merged.show_chapters);
    assert_eq!(merged.intro_skip_mode, local.intro_skip_mode);
}

#[test]
fn episode_start_behavior_syncs_as_an_independent_setting() {
    let local = CacheSettings {
        episode_start_behavior: nova_config::EpisodeStartBehavior::Ask,
        ..Default::default()
    };
    let fields: HashMap<_, _> = settings_fields(&local)
        .into_iter()
        .map(|(key, value, _)| (key, value))
        .collect();
    assert_eq!(
        fields.get("episode_start_behavior").map(String::as_str),
        Some("\"Ask\"")
    );
    let merged = merge_settings_fields(
        &local,
        &[("episode_start_behavior".into(), "\"StartOver\"".into())],
    );
    assert_eq!(
        merged.episode_start_behavior,
        nova_config::EpisodeStartBehavior::StartOver
    );
}

#[test]
fn legacy_stream_filter_override_splits_without_publishing_local_values() {
    let baseline = nova_config::StreamFilterRules {
        enabled: true,
        max_height: Some(1080),
        audio_languages: vec!["ja".into()],
        use_preferred_audio_languages: false,
        ..Default::default()
    };
    let mut local = CacheSettings::default();
    local.stream_filters.max_height = Some(480);
    local.stream_filters.audio_languages = vec!["hr".into()];
    local.sync_overrides.insert(
        "stream_filters".into(),
        serde_json::to_value(&baseline).unwrap(),
    );
    let legacy = vec![(
        "stream_filters".into(),
        serde_json::to_string(&baseline).unwrap(),
    )];
    let merged = merge_settings_fields(&local, &legacy);
    assert_eq!(merged.stream_filters, local.stream_filters);
    assert!(!merged.sync_overrides.contains_key("stream_filters"));
    assert_eq!(
        merged.sync_overrides.len(),
        stream_filters::RULE_SCOPES.len()
    );
    let published: HashMap<_, _> = settings_fields_for_records(&merged, &legacy)
        .into_iter()
        .map(|(key, value, _)| (key, value))
        .collect();
    assert_eq!(published["stream_filters_resolution"], "1080");
    let audio: serde_json::Value =
        serde_json::from_str(&published["stream_filters_audio"]).unwrap();
    assert_eq!(audio["audio_languages"], serde_json::json!(["ja"]));
    assert!(!published.contains_key("stream_filters"));
}

#[test]
fn independent_stream_rule_override_keeps_new_records_ahead_of_legacy_aggregate() {
    let mut local = CacheSettings::default();
    local.stream_filters.max_height = Some(480);
    local
        .sync_overrides
        .insert("stream_filters_resolution".into(), serde_json::json!(1080));
    let old = nova_config::StreamFilterRules {
        max_height: Some(720),
        max_bytes: Some(1 << 30),
        ..Default::default()
    };
    let mut records = vec![
        (
            "stream_filters".into(),
            serde_json::to_string(&old).unwrap(),
        ),
        ("stream_filters_resolution".into(), "2160".into()),
        ("stream_filters_size".into(), "8589934592".into()),
        (
            "stream_filters_excluded_codecs".into(),
            r#"["hevc"]"#.into(),
        ),
    ];
    for _ in 0..2 {
        let merged = merge_settings_fields(&local, &records);
        assert_eq!(merged.stream_filters.max_height, Some(480));
        assert_eq!(merged.stream_filters.max_bytes, Some(8 << 30));
        assert_eq!(
            merged.stream_filters.excluded_video_codecs,
            [nova_config::stream_filters::VideoCodec::Hevc]
        );
        assert_eq!(
            merged.sync_overrides.len(),
            1,
            "overriding resolution cannot override other rules"
        );
        assert_eq!(
            merged.sync_overrides["stream_filters_resolution"],
            serde_json::json!(2160)
        );
        records.reverse();
    }
}

#[test]
fn inferred_catalog_grouping_syncs_with_an_independent_device_override() {
    let mut local = CacheSettings::default();
    assert!(!local.catalog_grouping_infer_series);
    assert!(setting_can_override("catalog_grouping_infer_series"));
    local.sync_overrides.insert(
        "catalog_grouping_infer_series".into(),
        serde_json::json!(false),
    );
    let incoming = vec![("catalog_grouping_infer_series".into(), "true".into())];
    let merged = merge_settings_fields(&local, &incoming);
    assert!(!merged.catalog_grouping_infer_series);
    assert_eq!(
        merged.sync_overrides["catalog_grouping_infer_series"],
        serde_json::json!(true)
    );
    let fields: HashMap<_, _> = settings_fields_for_records(&merged, &incoming)
        .into_iter()
        .map(|(key, value, _)| (key, value))
        .collect();
    assert_eq!(fields["catalog_grouping_infer_series"], "true");
    let mut shared = merged;
    shared
        .sync_overrides
        .remove("catalog_grouping_infer_series");
    assert!(merge_settings_fields(&shared, &incoming).catalog_grouping_infer_series);
    assert_eq!(
        shared.catalog_grouping_default,
        nova_config::CatalogGroupingMode::Original
    );
}

#[test]
fn resolution_lists_sync_independently_with_device_overrides() {
    let mut local = CacheSettings::default();
    local.stream_filters.resolution_priority = vec![1080, 2160];
    local.sync_overrides.insert(
        "stream_filters_resolution_priority".into(),
        serde_json::json!([720]),
    );
    let incoming = vec![
        (
            "stream_filters_excluded_resolutions".into(),
            "[480,720]".into(),
        ),
        (
            "stream_filters_resolution_priority".into(),
            "[2160,1080]".into(),
        ),
        ("stream_filters_require_resolution".into(), "true".into()),
    ];
    let merged = merge_settings_fields(&local, &incoming);
    assert_eq!(merged.stream_filters.excluded_resolutions, [480, 720]);
    assert_eq!(merged.stream_filters.resolution_priority, [1080, 2160]);
    assert!(merged.stream_filters.require_preferred_resolution);
    assert_eq!(
        merged.sync_overrides["stream_filters_resolution_priority"],
        serde_json::json!([2160, 1080])
    );
    assert_eq!(merged.sync_overrides.len(), 1);
    let fields: HashMap<_, _> = settings_fields_for_records(&merged, &incoming)
        .into_iter()
        .map(|(key, value, _)| (key, value))
        .collect();
    assert_eq!(fields["stream_filters_resolution_priority"], "[2160,1080]");
    assert_eq!(fields["stream_filters_excluded_resolutions"], "[480,720]");
    assert_eq!(fields["stream_filters_require_resolution"], "true");
    for key in [
        "stream_filters_excluded_resolutions",
        "stream_filters_resolution_priority",
        "stream_filters_require_resolution",
    ] {
        assert!(setting_can_override(key));
    }
}

#[test]
fn legacy_lossless_cache_sync_and_overrides_remain_lossy() {
    let mut local = CacheSettings {
        format: CacheImageFormat::JxlLossless,
        jxl_lossless_jpeg: true,
        ..Default::default()
    };
    local
        .sync_overrides
        .insert("format".into(), serde_json::json!("jxl_lossless"));
    local
        .sync_overrides
        .insert("jxl_lossless_jpeg".into(), serde_json::json!(true));
    let records: Vec<_> = settings_fields(&local)
        .into_iter()
        .map(|(key, value, _)| (key, value))
        .collect();
    let cache: serde_json::Value =
        serde_json::from_str(&records.iter().find(|(key, _)| key == "cache").unwrap().1).unwrap();
    assert_eq!(cache["format"], "jxl_lossy");
    assert_eq!(cache["jxl_lossless_jpeg"], false);
    let legacy = vec![(
        "cache".into(),
        serde_json::json!({
            "format": "jxl_lossless", "jxl_lossless_jpeg": true, "jxl_quality": 71
        })
        .to_string(),
    )];
    for base in [&local, &CacheSettings::default()] {
        let merged = merge_settings_fields(base, &legacy);
        assert_eq!(merged.format, CacheImageFormat::JxlLossy);
        assert!(!merged.jxl_lossless_jpeg);
        assert_eq!(merged.jxl_quality, 71);
        if !merged.sync_overrides.is_empty() {
            assert_eq!(merged.sync_overrides["format"], "jxl_lossy");
            assert_eq!(merged.sync_overrides["jxl_lossless_jpeg"], false);
        }
    }
}

#[test]
fn settings_fields_split_per_field_and_group_cache() {
    let settings = CacheSettings {
        image_disk_cache_limit_mb: Some(2048),
        format: CacheImageFormat::Avif,
        quality: 91,
        avif_quality: 78,
        jxl_quality: 79,
        jxl_lossless_jpeg: true,
        detail_poster_max_side: Some(720),
        detail_backdrop_max_side: None,
        episode_thumbnail_max_side: Some(360),
        player_episode_backdrop_max_side: None,
        animations: false,
        categories: vec!["Anime".into()],
        android_hwdec: AndroidHwdec::Sw,
        player_external: true,
        desktop_external_app: DesktopExternalApp::Vlc,
        playback_speed: 1.5,
        home_catalog_sources: vec![HomeCatalogSource {
            addon_url: "https://example.test/manifest.json".into(),
            type_: "series".into(),
            catalog_id: "trending".into(),
            genre: "Action".into(),
        }],
        ..Default::default()
    };

    let fields: HashMap<String, String> = settings_fields(&settings)
        .into_iter()
        .map(|(name, json, _)| (name, json))
        .collect();
    // Independent settings sync as their own records.
    assert_eq!(fields.get("animations").map(String::as_str), Some("false"));
    assert_eq!(fields["image_disk_cache_limit_mb"], "2048");
    // Cache settings are coupled into one whole-record blob.
    let cache: serde_json::Value =
        serde_json::from_str(fields.get("cache").expect("cache group")).unwrap();
    assert_eq!(cache["format"], "avif");
    assert_eq!(cache["quality"], 91);
    assert_eq!(cache["avif_quality"], 78);
    assert_eq!(cache["jxl_quality"], 79);
    assert_eq!(cache["jxl_lossless_jpeg"], false);
    assert!(cache.get("image_disk_cache_limit_mb").is_none());
    let unlimited = merge_settings_fields(
        &settings,
        &[("image_disk_cache_limit_mb".into(), "null".into())],
    );
    assert_eq!(unlimited.image_disk_cache_limit_mb, None);
    let mut local = settings.clone();
    local
        .sync_overrides
        .insert("image_disk_cache_limit_mb".into(), serde_json::json!(2048));
    let merged = merge_settings_fields(
        &local,
        &[("image_disk_cache_limit_mb".into(), "4096".into())],
    );
    assert_eq!(merged.image_disk_cache_limit_mb, Some(2048));
    assert_eq!(
        merged.sync_overrides["image_disk_cache_limit_mb"],
        serde_json::json!(4096)
    );
    assert_eq!(cache["cache_images"], true);
    assert_eq!(cache["detail_poster_max_side"], 720);
    assert_eq!(cache["detail_backdrop_max_side"], serde_json::Value::Null);
    assert_eq!(cache["episode_thumbnail_max_side"], 360);
    assert_eq!(
        cache["player_episode_backdrop_max_side"],
        serde_json::Value::Null
    );
    assert!(!fields.contains_key("quality"));
    assert!(!fields.contains_key("avif_quality"));
    // Categories use their own union domain; player and display choices
    // below are device-specific.
    assert!(!fields.contains_key("categories"));
    assert!(!fields.contains_key("android_hwdec"));
    assert!(!fields.contains_key("desktop_hwdec"));
    assert!(!fields.contains_key("player_external"));
    assert!(!fields.contains_key("remote_control_enabled"));
    assert_eq!(fields["completion_rating_prompts_enabled"], "true");
    assert!(
        !merge_settings_fields(
            &settings,
            &[("completion_rating_prompts_enabled".into(), "false".into())]
        )
        .completion_rating_prompts_enabled
    );
    assert!(!fields.contains_key("desktop_external_app"));
    assert!(fields.contains_key("playback_speed"));
    assert!(fields.contains_key("subtitle_style"));
    assert!(setting_can_override("subtitle_style"));
    let style = settings.subtitle_style.with_value(2, 90.0);
    let style_records = [(
        "subtitle_style".into(),
        serde_json::to_string(&style).unwrap(),
    )];
    assert_eq!(
        merge_settings_fields(&settings, &style_records)
            .subtitle_style
            .margin,
        90.0
    );
    let mut local_style = settings.clone();
    local_style.sync_overrides.insert(
        "subtitle_style".into(),
        serde_json::to_value(style).unwrap(),
    );
    assert_eq!(
        merge_settings_fields(&local_style, &style_records).subtitle_style,
        settings.subtitle_style
    );
    assert!(fields.contains_key("default_audio_language"));
    assert!(fields.contains_key("default_subtitle_language"));
    assert!(!fields.contains_key("android_auto_continue"));
    assert!(!fields.contains_key("android_pip_enabled"));
    assert!(!fields.contains_key("android_auto_rotate"));
    assert!(!setting_can_override("android_auto_rotate"));
    let remote_pip = [
        ("android_pip_enabled".into(), "false".into()),
        ("android_auto_rotate".into(), "false".into()),
    ];
    assert!(merge_settings_fields(&settings, &remote_pip).android_pip_enabled);
    assert!(merge_settings_fields(&settings, &remote_pip).android_auto_rotate);
    assert_eq!(fields["background_style"], "\"default\"");
    let base = CacheSettings {
        background_style: nova_config::BackgroundStyle::TrueBlack,
        ..Default::default()
    };
    let legacy = [("true_black".into(), "false".into())];
    let merged = merge_settings_fields(&base, &legacy);
    assert_eq!(
        merged.background_style,
        nova_config::BackgroundStyle::Default
    );
    let remote = [("background_style".into(), "\"accent_tinted\"".into())];
    let merged = merge_settings_fields(&base, &remote);
    assert_eq!(
        merged.background_style,
        nova_config::BackgroundStyle::AccentTinted
    );
    for both in [
        vec![legacy[0].clone(), remote[0].clone()],
        vec![remote[0].clone(), legacy[0].clone()],
    ] {
        assert_eq!(
            merge_settings_fields(&base, &both).background_style,
            nova_config::BackgroundStyle::AccentTinted
        );
    }
    let mut overridden = base;
    overridden
        .sync_overrides
        .insert("background_style".into(), serde_json::json!("default"));
    let merged = merge_settings_fields(&overridden, &remote);
    assert_eq!(
        merged.background_style,
        nova_config::BackgroundStyle::TrueBlack
    );
    assert_eq!(
        merged.sync_overrides["background_style"],
        serde_json::json!("accent_tinted")
    );
    let published: HashMap<_, _> = settings_fields(&merged)
        .into_iter()
        .map(|(k, v, _)| (k, v))
        .collect();
    assert_eq!(published["background_style"], "\"accent_tinted\"");
    let home_sources: serde_json::Value = serde_json::from_str(
        fields
            .get("home_catalog_sources")
            .expect("Home catalog selections sync as one setting"),
    )
    .unwrap();
    assert_eq!(home_sources[0]["catalogId"], "trending");
    assert_eq!(home_sources[0]["genre"], "Action");
}

#[test]
fn migrated_home_layout_couples_removal_and_ignores_untouched_legacy_snapshots() {
    let mut edited = CacheSettings::default();
    edited.set_home_rows(Vec::new());
    let grouped = settings_fields(&edited)
        .into_iter()
        .find(|(key, _, _)| key == "home_layout")
        .map(|(key, value, _)| (key, value))
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&grouped.1).unwrap();
    assert_eq!(value["home_rows"], serde_json::json!([]));
    assert_eq!(value["home_recommendations_migrated"], true);
    assert!(!setting_can_override("home_recommendations_migrated"));

    let untouched = CacheSettings {
        home_rows: Some(vec![nova_config::HomeRow {
            source: HomeRowSource::Upcoming,
            enabled: true,
        }]),
        ..Default::default()
    };
    let old_records: HashMap<_, _> = settings_fields(&untouched)
        .into_iter()
        .map(|(key, value, _)| (key, value))
        .collect();
    assert!(old_records.contains_key("home_rows"));
    assert!(!old_records.contains_key("home_layout"));
    assert!(!old_records.contains_key("home_recommendations_migrated"));
    let legacy = vec![
        ("home_rows".into(), old_records["home_rows"].clone()),
        ("home_recommendations_migrated".into(), "false".into()),
    ];
    assert_eq!(
        shared_setting_value(&legacy, "home_rows"),
        Some(serde_json::to_value(&untouched.home_rows).unwrap())
    );
    for records in [
        vec![grouped.clone(), legacy[0].clone(), legacy[1].clone()],
        vec![legacy[1].clone(), legacy[0].clone(), grouped.clone()],
    ] {
        let merged = merge_settings_fields(&untouched, &records);
        assert!(merged.home_recommendations_migrated);
        assert!(merged.effective_home_rows().is_empty());
        assert_eq!(
            shared_setting_value(&records, "home_rows"),
            Some(serde_json::json!([]))
        );
        // A full settings publication from the second device may run
        // before its UI projection. It must retain the received group,
        // rather than tombstoning it or publishing the stale false bit.
        let republished: HashMap<_, _> = settings_fields_for_records(&untouched, &records)
            .into_iter()
            .map(|(key, value, _)| (key, value))
            .collect();
        assert_eq!(republished["home_layout"], grouped.1);
        assert!(!republished.contains_key("home_rows"));
        assert!(!republished.contains_key("home_recommendations_migrated"));
    }
}

#[test]
fn home_layout_override_keeps_local_migration_and_publishes_account_pair() {
    let mut account = CacheSettings::default();
    account.set_home_rows(Vec::new());
    let records = settings_fields(&account)
        .into_iter()
        .filter(|(key, _, _)| key == "home_layout")
        .map(|(key, value, _)| (key, value))
        .collect::<Vec<_>>();
    let mut local = CacheSettings::default();
    local
        .sync_overrides
        .insert("home_rows".into(), serde_json::Value::Null);
    let merged = merge_settings_fields(&local, &records);
    assert!(!merged.home_recommendations_migrated);
    assert!(merged.home_row_enabled(&HomeRowSource::BecauseYouWatched));
    assert_eq!(merged.sync_overrides["home_rows"], serde_json::json!([]));
    let published: HashMap<_, _> = settings_fields_for_records(&merged, &records)
        .into_iter()
        .map(|(key, value, _)| (key, value))
        .collect();
    assert_eq!(published["home_layout"], records[0].1);
}

#[test]
fn recommendation_dismissals_union_independent_devices_and_stale_publications() {
    let first = watch_history::title_key("movie", "tt123");
    let second = watch_history::title_key("series", "tmdb:456");
    let mut device_a = CacheSettings::default();
    device_a.home_recommendations_hidden.insert(first.clone());
    let mut device_b = CacheSettings::default();
    device_b.home_recommendations_hidden.insert(second.clone());
    let dismissal_records = |settings: &CacheSettings| {
        settings_fields(settings)
            .into_iter()
            .filter(|(key, _, _)| key.starts_with(RECOMMENDATION_HIDDEN_PREFIX))
            .map(|(key, value, _)| (key, value))
            .collect::<Vec<_>>()
    };
    let mut records = dismissal_records(&device_a);
    records.extend(dismissal_records(&device_b));
    assert_eq!(records.len(), 2);
    assert!(!setting_can_override("home_recommendations_hidden"));
    let expected: BTreeSet<_> = [first.clone(), second.clone()].into_iter().collect();
    for local in [&device_a, &device_b, &CacheSettings::default()] {
        let merged = merge_settings_fields(local, &records);
        assert_eq!(merged.home_recommendations_hidden, expected);
        let restored: CacheSettings =
            serde_json::from_str(&serde_json::to_string(&merged).unwrap()).unwrap();
        assert_eq!(restored.home_recommendations_hidden, expected);
        // A fresh or stale settings snapshot cannot tombstone a received
        // dismissal that its UI has not projected yet.
        let published: HashMap<_, _> = settings_fields_for_records(local, &records)
            .into_iter()
            .map(|(key, value, _)| (key, value))
            .collect();
        assert!(!published.contains_key("home_recommendations_hidden"));
        for identity in &expected {
            assert_eq!(
                published[&format!("{RECOMMENDATION_HIDDEN_PREFIX}{identity}")],
                "true"
            );
        }
    }

    // Older array snapshots migrate into per-identity records and cannot
    // clear identities even when their latest whole-array value is empty.
    let legacy = vec![(
        "home_recommendations_hidden".into(),
        serde_json::to_string(&vec![second.clone()]).unwrap(),
    )];
    let migrated = merge_settings_fields(&device_a, &legacy);
    assert_eq!(migrated.home_recommendations_hidden, expected);
    assert_eq!(dismissal_records(&migrated).len(), 2);
    let emptied = merge_settings_fields(
        &migrated,
        &[("home_recommendations_hidden".into(), "[]".into())],
    );
    assert_eq!(emptied.home_recommendations_hidden, expected);
    let malformed = vec![
        (
            format!("{RECOMMENDATION_HIDDEN_PREFIX}not-json"),
            "true".into(),
        ),
        (
            format!("{RECOMMENDATION_HIDDEN_PREFIX}{first}"),
            "false".into(),
        ),
        (
            format!(
                "{RECOMMENDATION_HIDDEN_PREFIX}{}",
                watch_history::title_key("movie", "")
            ),
            "true".into(),
        ),
    ];
    assert!(
        merge_settings_fields(&CacheSettings::default(), &malformed)
            .home_recommendations_hidden
            .is_empty()
    );
}

#[test]
fn accent_color_syncs_and_respects_device_override() {
    use nova_config::AccentColor;
    let mut local = CacheSettings {
        accent_color: AccentColor::Orange,
        ..Default::default()
    };
    assert!(setting_can_override("accent_color"));
    let remote = [("accent_color".into(), "\"teal\"".into())];
    assert_eq!(
        merge_settings_fields(&local, &remote).accent_color,
        AccentColor::Teal
    );
    local
        .sync_overrides
        .insert("accent_color".into(), serde_json::json!("purple"));
    let merged = merge_settings_fields(&local, &remote);
    assert_eq!(merged.accent_color, AccentColor::Orange);
    assert_eq!(
        merged.sync_overrides["accent_color"],
        serde_json::json!("teal")
    );
    let published: HashMap<_, _> = settings_fields(&merged)
        .into_iter()
        .map(|(key, value, _)| (key, value))
        .collect();
    assert_eq!(published["accent_color"], "\"teal\"");
}

#[test]
fn overrides_mask_publication_and_follow_shared_values_without_changing_local() {
    let mut local = CacheSettings {
        quality: 95,
        animations: false,
        ..Default::default()
    };
    local
        .sync_overrides
        .insert("quality".into(), serde_json::json!(80));
    local
        .sync_overrides
        .insert("animations".into(), serde_json::json!(true));
    let published: HashMap<_, _> = settings_fields(&local)
        .into_iter()
        .map(|(k, v, _)| (k, v))
        .collect();
    let cache: serde_json::Value = serde_json::from_str(&published["cache"]).unwrap();
    assert_eq!(cache["quality"], 80);
    assert_eq!(published["animations"], "true");
    assert!(!published.contains_key("sync_overrides"));
    let records = vec![
        ("cache".into(), r#"{"quality":60,"format":"jpeg"}"#.into()),
        ("animations".into(), "false".into()),
    ];
    let merged = merge_settings_fields(&local, &records);
    assert_eq!(merged.quality, 95);
    assert_eq!(merged.format, CacheImageFormat::Jpeg);
    assert!(!merged.animations);
    assert_eq!(merged.sync_overrides["quality"], 60);
    assert_eq!(merged.sync_overrides["animations"], false);
    let published: HashMap<_, _> = settings_fields(&merged)
        .into_iter()
        .map(|(k, v, _)| (k, v))
        .collect();
    let cache: serde_json::Value = serde_json::from_str(&published["cache"]).unwrap();
    assert_eq!(cache["quality"], 60);
    assert_eq!(cache["format"], "jpeg");
    let absent = merge_settings_fields(&local, &[]);
    assert_eq!(
        absent.sync_overrides["quality"], 80,
        "an absent shared field keeps its captured baseline"
    );
}

#[test]
fn language_syncs_unless_this_device_has_an_override() {
    let mut local = CacheSettings {
        language: Language::Croatian,
        ..Default::default()
    };
    let published: HashMap<_, _> = settings_fields(&local)
        .into_iter()
        .map(|(k, v, _)| (k, v))
        .collect();
    assert_eq!(published["language"], "\"Croatian\"");
    let incoming = vec![("language".into(), "\"English\"".into())];
    assert_eq!(
        merge_settings_fields(&local, &incoming).language,
        Language::English
    );
    local
        .sync_overrides
        .insert("language".into(), serde_json::json!("English"));
    let merged = merge_settings_fields(&local, &incoming);
    assert_eq!(merged.language, Language::Croatian);
    assert_eq!(merged.sync_overrides["language"], "English");
    let published: HashMap<_, _> = settings_fields(&merged)
        .into_iter()
        .map(|(k, v, _)| (k, v))
        .collect();
    assert_eq!(published["language"], "\"English\"");
}

#[test]
fn removing_override_membership_survives_forward_compatible_snapshot_merge() {
    let old = r#"{"quality":95,"sync_overrides":{"quality":80},"future":true}"#;
    let new = r#"{"quality":60,"sync_overrides":{}}"#;
    let merged: serde_json::Value =
        serde_json::from_str(&preserve_settings_snapshot(Some(old), new)).unwrap();
    assert_eq!(merged["sync_overrides"], serde_json::json!({}));
    assert_eq!(merged["quality"], 60);
    assert_eq!(merged["future"], true);
    assert!(setting_can_override("language"));
    assert!(setting_can_override("background_style"));
    assert!(!setting_can_override("not_a_setting"));
}

#[test]
fn merge_settings_fields_unions_independent_and_group_records() {
    // Device A changed the cache group (whole-record), device B changed an
    // independent display setting; both survive because they are different
    // records.
    let base = CacheSettings::default();
    let records = vec![
        ("cache".to_string(), "{\"quality\":95}".to_string()),
        ("animations".to_string(), "false".to_string()),
    ];
    let merged = merge_settings_fields(&base, &records);
    assert_eq!(merged.quality, 95);
    assert!(!merged.animations);
    // Cache fields the record omitted fall back to the base.
    assert!(merged.cache_images);
}

#[test]
fn merge_settings_fields_cache_group_is_lww_as_a_whole() {
    // A later cache record replaces the whole group, not individual fields.
    let base = CacheSettings::default();
    let records = vec![
        ("cache".to_string(), "{\"quality\":70}".to_string()),
        (
            "cache".to_string(),
            "{\"quality\":30,\"format\":\"jpeg\"}".to_string(),
        ),
    ];
    let merged = merge_settings_fields(&base, &records);
    assert_eq!(merged.quality, 30);
    assert_eq!(merged.format, CacheImageFormat::Jpeg);
}

#[test]
fn legacy_cache_group_migrates_player_resolution_but_explicit_value_wins() {
    let base = CacheSettings::default();
    let migrated =
        merge_settings_fields(&base, &[("cache".into(), r#"{"downscale":true}"#.into())]);
    assert_eq!(migrated.player_episode_backdrop_max_side, Some(1024));
    let explicit_original = merge_settings_fields(
        &base,
        &[(
            "cache".into(),
            r#"{"downscale":true,"player_episode_backdrop_max_side":null}"#.into(),
        )],
    );
    assert_eq!(explicit_original.player_episode_backdrop_max_side, None);
    let explicit_value = merge_settings_fields(
        &base,
        &[(
            "cache".into(),
            r#"{"downscale":true,"player_episode_backdrop_max_side":720}"#.into(),
        )],
    );
    assert_eq!(explicit_value.player_episode_backdrop_max_side, Some(720));
}

#[test]
fn merge_settings_fields_prefers_remote_and_keeps_local_device_fields() {
    let base = CacheSettings {
        android_hwdec: AndroidHwdec::Sw,
        desktop_hwdec: nova_config::DesktopHwdec::Sw,
        player_external: true,
        remote_control_enabled: false,
        desktop_external_app: DesktopExternalApp::Mpv,
        home_catalog_sources: vec![HomeCatalogSource {
            addon_url: "https://local.test/manifest.json".into(),
            type_: "series".into(),
            catalog_id: "local".into(),
            genre: String::new(),
        }],
        ..Default::default()
    };
    let remote_home_sources = vec![HomeCatalogSource {
        addon_url: "https://remote.test/manifest.json".into(),
        type_: "series".into(),
        catalog_id: "trending".into(),
        genre: "Action".into(),
    }];
    let records = vec![
        ("cache".to_string(), "{\"quality\":77}".to_string()),
        ("android_hwdec".to_string(), "\"hw+\"".to_string()),
        ("desktop_hwdec".to_string(), "\"hw+\"".to_string()),
        ("player_external".to_string(), "false".to_string()),
        ("remote_control_enabled".to_string(), "true".to_string()),
        ("desktop_external_app".to_string(), "\"system\"".to_string()),
        (
            "home_catalog_sources".to_string(),
            serde_json::to_string(&remote_home_sources).unwrap(),
        ),
    ];
    let merged = merge_settings_fields(&base, &records);
    assert_eq!(merged.quality, 77);
    // Device-specific fields are never taken from the remote record.
    assert_eq!(merged.android_hwdec, AndroidHwdec::Sw);
    assert_eq!(merged.desktop_hwdec, nova_config::DesktopHwdec::Sw);
    assert!(merged.player_external);
    assert!(!merged.remote_control_enabled);
    assert_eq!(merged.desktop_external_app, DesktopExternalApp::Mpv);
    assert_eq!(merged.home_catalog_sources, remote_home_sources);
}

#[test]
fn merge_settings_fields_group_cannot_smuggle_other_fields() {
    // A cache record may only carry the cache group's own fields.
    let base = CacheSettings::default();
    let records = vec![(
        "cache".to_string(),
        "{\"quality\":55,\"animations\":false}".to_string(),
    )];
    let merged = merge_settings_fields(&base, &records);
    assert_eq!(merged.quality, 55);
    assert!(merged.animations);
}

#[test]
fn merge_settings_fields_ignores_unknown_keys() {
    let base = CacheSettings {
        quality: 42,
        ..Default::default()
    };
    let records = vec![("not_a_field".to_string(), "true".to_string())];
    let merged = merge_settings_fields(&base, &records);
    assert_eq!(merged.quality, 42);
    assert!(merged.animations);
}
