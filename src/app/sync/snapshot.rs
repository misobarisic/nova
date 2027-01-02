//! Decompose: a saved collection becomes records, committed with it.
use super::*;

// ---------------------------------------------------------------------------
// Decompose: push local writes into the sync store
// ---------------------------------------------------------------------------

/// Insert/update `records` and tombstone any live key of `domain` not
/// present in the list, as one batched store write (a seed of a large library
/// would otherwise save once per record).
pub(super) fn sync_records(domain: &str, records: Vec<(String, String, u64)>) {
    if !profiles::authoritative_edits_allowed() {
        return;
    }
    if !profiles::writable(&profiles::current_id()) {
        return;
    }
    let key = match domain {
        DOMAIN_LIBRARY => "library",
        DOMAIN_PROGRESS => "episode_progress",
        DOMAIN_PLAYBACK_PREFERENCES => PREFERENCES_KEY,
        DOMAIN_VIEWING_ACTIVITY => VIEWING_ACTIVITY_KEY,
        DOMAIN_NEW_EPISODES_HIDDEN => NEW_EPISODES_HIDDEN_KEY,
        DOMAIN_HISTORY_HIDDEN => watch_history::HIDDEN_KEY,
        DOMAIN_ADDONS => "addons",
        DOMAIN_PLUGIN_SETTINGS => plugin_settings::KEY,
        DOMAIN_PACKAGES => addon_packages::KEY,
        DOMAIN_SETTINGS | DOMAIN_CATEGORY => "settings",
        DOMAIN_CONTINUE_HIDDEN => "continue_hidden",
        _ => "",
    };
    if !writable_key(key) {
        return;
    }
    if let Err(e) =
        nova_sync::commit_snapshot(&profile_domain(domain), &records, None, applying(), false)
    {
        storage::report(storage::Error::new(storage::ErrorKind::Transaction, e));
    }
}

/// App snapshots and record mutations share one transaction, even with sync
/// disabled. A persisted baseline is the only deletion authority.
pub(crate) type SnapshotDomainRecords = (&'static str, Vec<(String, String, u64)>);

pub(super) fn prepare_snapshot_semantics(
    key: &str,
    raw: &str,
) -> Option<unified_search::PreparedSnapshotChange> {
    if key == "settings" {
        let effective = settings::effective_settings(serde_json::from_str(raw).ok()?)?;
        unified_search::prepare_snapshot_change(key, &serde_json::to_string(&effective).ok()?)
    } else {
        unified_search::prepare_snapshot_change(key, raw)
    }
}

pub(super) fn snapshot_metadata_committed(owner: &profiles::ProfileStore, key: &str) {
    calendar::snapshot_committed(owner, key);
    if progress_projection::invalidation_key(key) {
        progress_projection::invalidate();
    }
    library::invalidate_display_proof(key);
}

pub(crate) fn persist_sync_snapshot(key: &str, raw: &str, seed: bool) -> nova_sync::Result<()> {
    if profiles::scoped_key(key) && !profiles::authoritative_edits_allowed() {
        return Err(storage::Error::new(
            storage::ErrorKind::Transaction,
            "Profile reload in progress; edit not accepted",
        )
        .into());
    }
    let serializes_delivery = matches!(key, release_reminders::KEY | profile_policy::KEY);
    // A queued projection may need delivery serialization itself. Drain its
    // preceding receipt before taking that lock, never while holding it.
    if serializes_delivery {
        flush_snapshot_barrier()?;
    }
    let _delivery = serializes_delivery.then(release_reminders::delivery_guard);
    let semantic = prepare_snapshot_semantics(key, raw);
    let mut semantic_applied = false;
    let mut refresh = None;
    let result = persist_sync_snapshot_inner(
        key,
        raw,
        seed,
        !serializes_delivery,
        semantic.as_ref(),
        &mut semantic_applied,
        &mut refresh,
    );
    if result.is_ok() {
        let owner = profiles::ProfileStore::capture();
        snapshot_metadata_committed(&owner, key);
        // Metadata-only writes use their existing native store adapter. Their
        // semantic payload is still decoded before that write, never afterward.
        if !semantic_applied && let Some(semantic) = semantic.as_ref() {
            refresh = unified_search::commit_snapshot_change(&owner, semantic);
        }
    }
    if let Some(refresh) = refresh {
        unified_search::post_snapshot_change(refresh);
    }

    result
}

/// Decompose without writing, so a selective import can stage every component
/// in one cloned Store and publish it only after the database commit succeeds.
pub(crate) fn snapshot_domains(
    key: &str,
    raw: &str,
) -> nova_sync::Result<Vec<SnapshotDomainRecords>> {
    Ok(match key {
        last_stream::FAMILY_KEY => vec![(
            last_stream::FAMILY_DOMAIN,
            last_stream::family_records(raw)?,
        )],
        smart_offline::KEY => vec![(smart_offline::DOMAIN, smart_offline::records(raw)?)],
        release_reminders::KEY => {
            vec![(release_reminders::DOMAIN, release_reminders::records(raw)?)]
        }
        super::profile_policy::KEY => {
            let policy: super::profile_policy::ProfilePolicy = serde_json::from_str(raw)?;
            policy
                .validate()
                .map_err(|e| storage::Error::new(storage::ErrorKind::Schema, e))?;
            vec![(
                super::profile_policy::DOMAIN,
                vec![("policy".into(), raw.into(), 0)],
            )]
        }
        watch_queue::KEY => watch_queue::records(raw)?,
        bookmarks::BOOKMARKS_KEY => vec![(
            activity_sync::BOOKMARKS,
            activity_sync::bookmark_records(raw)?,
        )],
        plugin_settings::KEY => vec![(DOMAIN_PLUGIN_SETTINGS, plugin_settings::records(raw)?)],
        addon_packages::KEY => vec![(
            DOMAIN_PACKAGES,
            addon_packages::records(raw)
                .map_err(|e| storage::Error::new(storage::ErrorKind::Schema, e))?,
        )],
        "library" => {
            let entries: Vec<LibraryEntry> = serde_json::from_str(raw)?;
            vec![(
                DOMAIN_LIBRARY,
                entries
                    .iter()
                    .map(|e| {
                        Ok((
                            library::library_key(&e.type_, &e.id),
                            serde_json::to_string(e)?,
                            0,
                        ))
                    })
                    .collect::<Result<_, serde_json::Error>>()?,
            )]
        }
        PREFERENCES_KEY => {
            let map: HashMap<String, PreferenceValue> = serde_json::from_str(raw)?;
            vec![(
                DOMAIN_PLAYBACK_PREFERENCES,
                map.into_iter()
                    .map(|(key, value)| Ok((key, serde_json::to_string(&value)?, 0)))
                    .collect::<Result<_, serde_json::Error>>()?,
            )]
        }
        "episode_progress" => {
            let map: HashMap<String, EpisodeProgress> = serde_json::from_str(raw)?;
            vec![(
                DOMAIN_PROGRESS,
                map.iter()
                    .map(|(k, v)| Ok((k.clone(), serde_json::to_string(v)?, v.updated_at_secs)))
                    .collect::<Result<_, serde_json::Error>>()?,
            )]
        }
        VIEWING_ACTIVITY_KEY => {
            let activity: HashMap<String, ViewingActivity> = serde_json::from_str(raw)?;
            vec![(DOMAIN_VIEWING_ACTIVITY, activity_records(&activity)?)]
        }
        NEW_EPISODES_HIDDEN_KEY => {
            let hidden: HashMap<String, Vec<String>> = serde_json::from_str(raw)?;
            vec![(
                DOMAIN_NEW_EPISODES_HIDDEN,
                hidden
                    .iter()
                    .map(|(id, ids)| Ok((id.clone(), serde_json::to_string(ids)?, 0)))
                    .collect::<Result<_, serde_json::Error>>()?,
            )]
        }
        "continue_hidden" | watch_history::HIDDEN_KEY => {
            let map: HashMap<String, u64> = serde_json::from_str(raw)?;
            vec![(
                if key == watch_history::HIDDEN_KEY {
                    DOMAIN_HISTORY_HIDDEN
                } else {
                    DOMAIN_CONTINUE_HIDDEN
                },
                map.into_iter()
                    .map(|(k, v)| (k, v.to_string(), v))
                    .collect(),
            )]
        }
        "addons" => {
            let addons: Vec<AddonStore> = serde_json::from_str(raw)?;
            vec![(DOMAIN_ADDONS, addon_records(&addons)?)]
        }
        "settings" => {
            let settings: CacheSettings = serde_json::from_str(raw)?;
            vec![
                (DOMAIN_SETTINGS, live_settings_fields(&settings)),
                (
                    DOMAIN_CATEGORY,
                    settings
                        .categories
                        .iter()
                        .map(|n| (n.clone(), "1".to_string(), 0))
                        .collect(),
                ),
            ]
        }
        _ => Vec::new(),
    })
}

#[cfg(test)]
thread_local! {
    pub(super) static BEFORE_SNAPSHOT_COMMIT: std::cell::RefCell<Option<Box<dyn FnOnce() + Send>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn before_snapshot_commit() {
    if let Some(hook) = BEFORE_SNAPSHOT_COMMIT.with(|slot| slot.borrow_mut().take()) {
        hook();
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static BEFORE_SNAPSHOT_BARRIER: std::cell::RefCell<Option<Box<dyn FnOnce() + Send>>> = const { std::cell::RefCell::new(None) };
}

fn flush_snapshot_barrier() -> nova_sync::Result<()> {
    #[cfg(test)]
    BEFORE_SNAPSHOT_BARRIER.with(|slot| {
        if let Some(hook) = slot.borrow_mut().take() {
            hook();
        }
    });
    persistence::flush()
        .map_err(|error| storage::Error::new(storage::ErrorKind::Transaction, error).into())
}

fn persist_sync_snapshot_inner(
    key: &str,
    raw: &str,
    seed: bool,
    flush_before_write: bool,
    semantic: Option<&unified_search::PreparedSnapshotChange>,
    semantic_applied: &mut bool,
    refresh: &mut Option<unified_search::SnapshotRefresh>,
) -> nova_sync::Result<()> {
    if profiles::scoped_key(key) && !profiles::writable(&profiles::current_id()) {
        return Err(
            storage::Error::new(storage::ErrorKind::Schema, "profile has been deleted").into(),
        );
    }
    persistence::register_collections();
    // Queued Library and history saves order user data. A cache that can be
    // fetched again has no order with them, so it must not wait for them.
    if flush_before_write && !metadata_cache_key(key) {
        flush_snapshot_barrier()?;
    }
    let writable = if applying() && !stremio_events::external() {
        io::projection_writable_key(key)
    } else {
        writable_key(key)
    };
    if !writable {
        return Err(storage::Error::new(
            storage::ErrorKind::Schema,
            "unreadable snapshot retained",
        )
        .into());
    }
    let domains = snapshot_domains(key, raw)?;
    if domains.is_empty() {
        if metadata_cache_key(key) {
            storage::try_set_cached_str(key, raw)?;
        } else {
            storage::try_set_str(key, raw)?;
        }
        return Ok(());
    }
    // Playback and its activity checkpoint share a transaction. Availability
    // refreshes never produce an Active record, and remote apply never echoes.
    let projection = applying() && !stremio_events::external();
    let activity_update = if key == EPISODE_PROGRESS_KEY && !projection && !seed {
        let mut activity = read_viewing_activity();
        if writable_key(VIEWING_ACTIVITY_KEY) {
            let before = activity.clone();
            let progress: HashMap<String, EpisodeProgress> = serde_json::from_str(raw)?;
            let old = read_progress_map();
            // Progress saves are frequent. Read episode metadata only for
            // affected titles, rather than decoding the entire saved library.
            let affected: HashSet<_> = progress
                .iter()
                .filter(|(key, value)| {
                    old.get(*key).is_none_or(|previous| {
                        previous.watched != value.watched
                            || previous.position_secs != value.position_secs
                            || previous.unwatched_at_secs != value.unwatched_at_secs
                    })
                })
                .map(|(_, value)| value.series_id.as_str())
                .collect();
            let entries: Vec<_> = read_persisted_library()
                .into_iter()
                .filter(|entry| affected.contains(entry.id.as_str()))
                .collect();
            reconcile_viewing_activity(
                &mut activity,
                &entries,
                &old,
                &progress,
                |e| read_episodes_cache_for(&e.type_, &e.id).unwrap_or_default(),
                today_days(),
            );
            (activity != before).then_some(activity)
        } else {
            None
        }
    } else {
        None
    };
    #[cfg(test)]
    before_snapshot_commit();
    let owner = nova_sync::local_store()?;
    let dev = nova_sync::local_device()?;
    let mut live = owner.lock().unwrap();
    let serial = profiles::WRITE_SERIAL.lock().unwrap();
    let revision_owner = profiles::ProfileStore::capture();
    let revision = revision_owner.writing();
    // Never leave candidate baselines, dirty records or extras on the live
    // Store after a failed commit. The owner stays locked through publication.
    let mut store = live.clone();
    if profiles::scoped_key(key)
        && store
            .record("profile_deletions", &profiles::current_id())
            .is_some_and(|r| !r.is_deleted())
    {
        return Err(
            storage::Error::new(storage::ErrorKind::Schema, "profile has been deleted").into(),
        );
    }
    if key == "library" {
        migrate_library_keys(&mut store, &profile_domain(DOMAIN_LIBRARY))?;
    }
    let mut changed = store.has_dirty_records();
    if let Some(activity) = activity_update {
        changed |= nova_sync::prepare_snapshot(
            &mut store,
            dev,
            &profile_domain(DOMAIN_VIEWING_ACTIVITY),
            &activity_records(&activity)?,
            None,
            false,
            false,
        )?;
        store.queue_extra(
            &profiles::storage_key(VIEWING_ACTIVITY_KEY),
            Some(serde_json::to_string(&activity)?),
        );
    }
    for (domain, records) in domains {
        // Untouched installation defaults are projection-only. Legacy installs
        // with an existing settings object conservatively retain all choices.
        let untouched =
            seed && domain == DOMAIN_SETTINGS && storage::try_get_str("settings")?.is_none();
        // A first sync must not publish this device's addon order: it would be
        // stamped now and, as whole-value LWW, override the order the user set
        // long ago on the rest of the mesh (pairing a new device reshuffled
        // every device's addons). Seed the addon rows, keep the order as
        // baseline only, and publish it on the next real local change.
        if seed && !projection && domain == DOMAIN_ADDONS {
            let rows: Vec<_> = records
                .iter()
                .filter(|(key, _, _)| key != ADDON_ORDER_KEY)
                .cloned()
                .collect();
            changed |= nova_sync::prepare_snapshot(
                &mut store,
                dev,
                &profile_domain(domain),
                &rows,
                None,
                false,
                true,
            )?;
            nova_sync::prepare_snapshot(
                &mut store,
                dev,
                &profile_domain(domain),
                &records,
                None,
                true,
                true,
            )?;
            continue;
        }
        changed |= nova_sync::prepare_snapshot(
            &mut store,
            dev,
            &profile_domain(domain),
            &records,
            None,
            projection || untouched,
            seed,
        )?;
    }
    let snapshot_key = profiles::storage_key(key);
    let old = store.extra_value(&snapshot_key)?;
    stremio_events::capture(&mut store, key, old.as_deref(), raw, seed)?;
    changed |= store.has_dirty_records();
    if key == EPISODE_PROGRESS_KEY {
        tracking::journal_progress(&mut store, old.as_deref(), raw, applying(), seed)?;
    }
    let raw = if key == "settings" {
        preserve_unsupported_settings(old.as_deref(), raw)
    } else {
        raw.to_string()
    };
    // Map entries are user data, not unknown schema fields: retaining absent
    // keys here would resurrect projected progress/hide deletions on restart.
    let raw = if key == "settings" {
        preserve_settings_snapshot(old.as_deref(), &raw)
    } else {
        raw
    };
    store.queue_extra(&snapshot_key, Some(raw));
    store.save()?;
    *live = store;
    if let Some(semantic) = semantic {
        *refresh = unified_search::commit_snapshot_change(&revision_owner, semantic);
        *semantic_applied = true;
    }
    drop(live);
    drop(revision);
    drop(serial);
    if changed && !projection && !seed {
        nova_sync::request_local_sync();
    }
    Ok(())
}
