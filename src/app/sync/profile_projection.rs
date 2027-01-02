//! Records for a profile that is not on screen: activation, seeding and
//! headless projection.
use super::*;

/// Snapshots used to seed inactive profiles come from disk, never from the
/// active profile's Shared models. The record owner still exchanges every domain.
const PROFILE_SNAPSHOTS: &[(&str, &str)] = &[
    (last_stream::FAMILY_KEY, last_stream::FAMILY_DOMAIN),
    (smart_offline::KEY, smart_offline::DOMAIN),
    (release_reminders::KEY, release_reminders::DOMAIN),
    (watch_queue::KEY, watch_queue::ITEMS),
    (bookmarks::BOOKMARKS_KEY, activity_sync::BOOKMARKS),
    (super::profile_policy::KEY, super::profile_policy::DOMAIN),
    ("library", DOMAIN_LIBRARY),
    ("episode_progress", DOMAIN_PROGRESS),
    (PREFERENCES_KEY, DOMAIN_PLAYBACK_PREFERENCES),
    ("continue_hidden", DOMAIN_CONTINUE_HIDDEN),
    (VIEWING_ACTIVITY_KEY, DOMAIN_VIEWING_ACTIVITY),
    (NEW_EPISODES_HIDDEN_KEY, DOMAIN_NEW_EPISODES_HIDDEN),
    (watch_history::HIDDEN_KEY, DOMAIN_HISTORY_HIDDEN),
    ("addons", DOMAIN_ADDONS),
    (plugin_settings::KEY, DOMAIN_PLUGIN_SETTINGS),
    (addon_packages::KEY, DOMAIN_PACKAGES),
    ("settings", DOMAIN_SETTINGS),
];

pub(super) fn seed_stored_profiles() -> nova_sync::Result<()> {
    if !profiles::is_initialized() {
        return Ok(());
    }
    let owner = nova_sync::local_store()?;
    let ids = {
        let store = owner.lock().unwrap();
        let mut ids = BTreeSet::new();
        for (id, _) in store.records("profiles") {
            ids.insert(id);
        }
        for domain in store.domains() {
            if let Some((id, _)) = nova_sync::parse_profile_domain(&domain) {
                ids.insert(id.to_string());
            }
        }
        // A peer can replicate rows under any profile-shaped domain; one id
        // this build cannot own must not abort startup on every device.
        ids.retain(|id| {
            profiles::valid_id(id)
                && store
                    .record("profile_deletions", id)
                    .is_none_or(|r| r.is_deleted())
        });
        ids
    };
    for id in ids {
        // This can be nested in an incoming owner's run(). Override the
        // durable adapter as well as Context for each profile; changing only
        // Context would seed another profile's bytes into that incoming owner.
        profiles::ProfileStore::for_profile(&id).run(|| -> nova_sync::Result<()> {
            let queue_owner = profiles::ProfileStore::capture();
            if queue_owner.read(watch_queue::KEY)?.is_none()
                && queue_owner.read("watch_queue:v1")?.is_some()
            {
                watch_queue::ensure_migrated(&queue_owner)
                    .map_err(|error| storage::Error::new(storage::ErrorKind::Schema, error))?;
            }
            for (key, domain) in PROFILE_SNAPSHOTS {
                let baseline = format!("sync:baseline:{}", profile_domain(domain));
                if nova_storage::try_get_str(&baseline)?.is_some() {
                    continue;
                }
                if let Some(raw) = nova_storage::try_get_str(&profiles::storage_key_for(&id, key))?
                {
                    persist_sync_snapshot(key, &raw, true)?;
                }
            }
            activity_sync::seed_sessions_background(profiles::ProfileStore::capture());
            Ok(())
        })?;
    }
    Ok(())
}

/// Activation's storage phase uses durable owners and captured typed inputs.
/// No live session, process-wide provider activation or Slint model is touched.
pub(in crate::app) fn prepare_activation_storage(
    owner: &profiles::ProfileStore,
    settings: &CacheSettings,
    entries: &[LibraryEntry],
    progress: &HashMap<String, EpisodeProgress>,
    addons: &[AddonStore],
) -> nova_sync::Result<()> {
    owner.run(|| {
        persistence::register_collections();
        watch_queue::ensure_migrated(owner)
            .map_err(|error| storage::Error::new(storage::ErrorKind::Schema, error))?;
        for (key, domain) in PROFILE_SNAPSHOTS {
            if owner.read(key)?.is_none()
                && nova_sync::local_store()?
                    .lock()
                    .unwrap()
                    .domain_digest(&owner.domain(domain))
                    .is_some()
            {
                project_inactive_profile(owner.id(), &owner.domain(domain), domain)?;
            }
        }
        for (key, domain) in PROFILE_SNAPSHOTS {
            if storage::try_get_str(&format!("sync:baseline:{}", owner.domain(domain)))?.is_some() {
                continue;
            }
            let raw = match *key {
                "settings" => serde_json::to_string(settings)?,
                "library" => serde_json::to_string(entries)?,
                EPISODE_PROGRESS_KEY => serde_json::to_string(progress)?,
                "addons" => serde_json::to_string(addons)?,
                last_stream::FAMILY_KEY | profile_policy::KEY => {
                    let Some(raw) = owner.read(key)? else {
                        continue;
                    };
                    raw
                }
                _ => owner.read(key)?.unwrap_or_else(|| "{}".into()),
            };
            owner.persist_snapshot(key, &raw, true)?;
        }
        let pending = nova_sync::local_store()?.lock().unwrap().pending_domains();
        for domain in pending {
            let Some((id, base)) = profiles::parse_domain(&domain) else {
                continue;
            };
            // Tracking keeps its own actor-side receipt. Unknown record-only
            // domains must not be acknowledged by an unrelated preparation.
            if id == owner.id()
                && (PROFILE_SNAPSHOTS.iter().any(|(_, known)| *known == base)
                    || matches!(
                        base,
                        DOMAIN_CATEGORY
                            | watch_queue::ITEMS
                            | watch_queue::ORDER
                            | watch_queue::CURSOR
                            | smart_offline::DOMAIN
                    ))
            {
                project_inactive_profile(id, &domain, base)?;
            }
        }
        // Seeding other owners remains best effort, as on ordinary startup.
        // Their corrupt data must not invalidate this owner's checked DTO.
        if let Err(error) = seed_stored_profiles() {
            storage::report(storage::Error::new(storage::ErrorKind::Transaction, error));
        }
        Ok(())
    })
}

pub(in crate::app) fn prepare_activation_aliases(
    owner: &profiles::ProfileStore,
    entries: &[LibraryEntry],
    progress: &mut HashMap<String, EpisodeProgress>,
) -> nova_sync::Result<()> {
    if progress.is_empty() {
        return Ok(());
    }
    let identities: HashSet<_> = entries
        .iter()
        .filter(|entry| entry.type_ != "movie")
        .map(|entry| (entry.type_.clone(), entry.id.clone()))
        .collect();
    let progress_keys = progress
        .values()
        .map(|row| (row.series_id.clone(), row.episode_id.clone()));
    let inventories = identities.into_iter().map(|(media_type, series_id)| {
        let videos =
            owner.run(|| read_episodes_cache_for(&media_type, &series_id).unwrap_or_default());
        media_identity::TitleInventory {
            media_type,
            series_id,
            videos,
        }
    });
    let index = media_identity::IdentityIndex::with_progress(inventories, progress_keys);
    let changes = resolve_progress_alias_groups(
        &nova_sync::local_store()?.lock().unwrap(),
        &owner.domain(DOMAIN_PROGRESS),
        &index,
    );
    let changed = changes
        .iter()
        .any(|(key, value)| progress.get(key) != Some(value));
    if changed {
        progress.extend(changes);
        let _applying = ApplyingGuard::new();
        owner.persist_snapshot(
            EPISODE_PROGRESS_KEY,
            &serde_json::to_string(progress)?,
            false,
        )?;
    }
    Ok(())
}

pub(super) fn invalid_projection_record(domain: &str, key: &str) -> storage::Error {
    let fingerprint = key.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    storage::Error::new(
        storage::ErrorKind::Schema,
        format!("invalid sync projection in {domain}; key fingerprint {fingerprint:016x}"),
    )
}

pub(super) fn decode_projection_record<T: serde::de::DeserializeOwned>(
    domain: &str,
    key: &str,
    raw: &str,
) -> nova_sync::Result<T> {
    serde_json::from_str(raw).map_err(|_| invalid_projection_record(domain, key).into())
}

pub(super) fn persist_projection_snapshot(
    domain: &str,
    key: &str,
    raw: &str,
) -> nova_sync::Result<()> {
    persist_sync_snapshot(key, raw, false)
        .map_err(|_| invalid_projection_record(domain, key).into())
}

pub(in crate::app) fn validate_synced_addon_url(url: &str) -> nova_sync::Result<()> {
    Addon::new(url)
        .map(|_| ())
        .map_err(|_| invalid_projection_record(DOMAIN_ADDONS, url).into())
}

pub(super) fn decode_addon_inventory(
    records: &[(String, String)],
) -> nova_sync::Result<(Vec<AddonStore>, Option<Vec<String>>)> {
    let order = records
        .iter()
        .find(|(key, _)| key == ADDON_ORDER_KEY)
        .map(|(key, raw)| decode_projection_record::<Vec<String>>(DOMAIN_ADDONS, key, raw))
        .transpose()?;
    if let Some(order) = &order {
        for url in order {
            validate_synced_addon_url(url)?;
        }
    }
    let addons = records
        .iter()
        .filter(|(key, _)| key != ADDON_ORDER_KEY)
        .map(|(url, raw)| {
            let addon: SyncedAddon = decode_projection_record(DOMAIN_ADDONS, url, raw)?;
            validate_synced_addon_url(url)?;
            Ok(AddonStore {
                url: url.clone(),
                enabled: addon.enabled,
                label: addon.label,
                configure_ok: addon.configure_ok,
                capabilities: addon.capabilities,
            })
        })
        .collect::<nova_sync::Result<Vec<_>>>()?;
    Ok((addons, order))
}

pub(super) fn projected_map<T: serde::de::DeserializeOwned + Serialize>(
    domain: &str,
    records: &[(String, String)],
) -> nova_sync::Result<String> {
    let values = records
        .iter()
        .map(|(key, raw)| {
            decode_projection_record::<T>(domain, key, raw).map(|value| (key.clone(), value))
        })
        .collect::<nova_sync::Result<std::collections::BTreeMap<_, _>>>()?;
    Ok(serde_json::to_string(&values)?)
}

pub(super) fn projected_activity(records: &[(String, String)]) -> nova_sync::Result<String> {
    projected_map::<ViewingActivity>(DOMAIN_VIEWING_ACTIVITY, records).inspect_err(|_| {
        io::block_projection(VIEWING_ACTIVITY_KEY);
    })
}

/// Stale peers may retain a value after ordinary child tombstones expire. A
/// permanent profile marker turns that late value into a newer tombstone, so
/// secrets disappear from the record owner and both version digests converge.
fn tombstone_deleted_profile_domain(
    store: &mut nova_sync::Store,
    domain: &str,
    device: u64,
) -> nova_sync::Result<bool> {
    let _serial = profiles::WRITE_SERIAL.lock().unwrap();
    let revision_owner = profiles::ProfileStore::capture();
    let _revision = revision_owner.writing();
    nova_sync::stage_with(
        store,
        |staged| {
            let mut changed = false;
            for (key, _) in staged.records(domain) {
                changed |= staged.set(domain, &key, None, 0, device);
            }
            if let Some(basis) = staged.domain_digest(domain) {
                staged.mark_projected(domain, &basis)?;
            } else {
                staged.save()?;
            }
            Ok(changed)
        },
        |_| Ok(()),
    )
}

/// Rebuild an inactive profile durably without changing UI state or process-wide
/// provider preferences. Activation reads these snapshots through the same paths
/// as startup. Raw record-only domains are consumed by their owners on activation.
pub(super) fn project_inactive_profile(
    id: &str,
    domain: &str,
    base: &str,
) -> nova_sync::Result<()> {
    let _delivery = matches!(base, release_reminders::DOMAIN | profile_policy::DOMAIN)
        .then(release_reminders::delivery_guard);
    let owner = nova_sync::local_store()?;
    let (records, basis, deleted) = {
        let live = owner.lock().unwrap();
        let basis = live.domain_digest(domain);
        let mut store = live.clone();
        if base == DOMAIN_LIBRARY {
            migrate_library_keys(&mut store, domain)?;
        }
        (
            if base == activity_sync::STATS {
                Vec::new()
            } else {
                store.records(domain)
            },
            basis,
            store
                .record("profile_deletions", id)
                .is_some_and(|r| !r.is_deleted()),
        )
    };
    let Some(basis) = basis else {
        return Ok(());
    };
    if deleted {
        let device = nova_sync::local_device()?;
        let changed = tombstone_deleted_profile_domain(&mut owner.lock().unwrap(), domain, device)?;
        if changed {
            nova_sync::request_local_sync();
        }
        return Ok(());
    }
    profiles::with_context(profiles::context_for(id), || -> nova_sync::Result<()> {
        persistence::register_collections();
        if base == activity_sync::STATS {
            let owner = profiles::ProfileStore::capture();
            profiles::thread::spawn(move || {
                if let Err(error) = activity_sync::project_sessions(&owner) {
                    storage::report(storage::Error::new(storage::ErrorKind::Transaction, error));
                }
            });
            return Ok(());
        }
        let activity_guard = io::projection_guard(VIEWING_ACTIVITY_KEY);
        let snapshot: Option<(&str, String)> = match base {
            smart_offline::DOMAIN => Some((
                smart_offline::KEY,
                projected_map::<serde_json::Value>(base, &records)?,
            )),
            release_reminders::DOMAIN => Some((
                release_reminders::KEY,
                projected_map::<release_reminders::Subscription>(base, &records)?,
            )),
            super::profile_policy::DOMAIN => Some((
                super::profile_policy::KEY,
                records
                    .iter()
                    .find(|(key, _)| key == "policy")
                    .map(|(_, raw)| raw.clone())
                    .unwrap_or_else(|| {
                        serde_json::to_string(&super::profile_policy::ProfilePolicy::default())
                            .unwrap()
                    }),
            )),
            watch_queue::ITEMS | watch_queue::ORDER | watch_queue::CURSOR => Some((
                watch_queue::KEY,
                watch_queue::snapshot(&owner.lock().unwrap(), &profiles::ProfileStore::capture())?,
            )),
            activity_sync::BOOKMARKS => Some((
                bookmarks::BOOKMARKS_KEY,
                activity_sync::bookmark_snapshot(&records)?,
            )),
            DOMAIN_LIBRARY => {
                let mut entries = records
                    .iter()
                    .map(|(key, raw)| decode_projection_record::<LibraryEntry>(base, key, raw))
                    .collect::<nova_sync::Result<Vec<_>>>()?;
                entries.sort_by(|a, b| {
                    a.added_at_secs
                        .cmp(&b.added_at_secs)
                        .then_with(|| a.id.cmp(&b.id))
                });
                Some(("library", serde_json::to_string(&entries)?))
            }
            DOMAIN_PROGRESS => Some((
                EPISODE_PROGRESS_KEY,
                projected_map::<EpisodeProgress>(base, &records)?,
            )),
            last_stream::FAMILY_DOMAIN => Some((
                last_stream::FAMILY_KEY,
                last_stream::portable_families(&projected_map::<serde_json::Value>(
                    base, &records,
                )?)
                .map_err(|e| storage::Error::new(storage::ErrorKind::Schema, e))?,
            )),
            DOMAIN_PLAYBACK_PREFERENCES => Some((
                PREFERENCES_KEY,
                projected_map::<PreferenceValue>(base, &records)?,
            )),
            DOMAIN_VIEWING_ACTIVITY => Some((VIEWING_ACTIVITY_KEY, projected_activity(&records)?)),
            DOMAIN_NEW_EPISODES_HIDDEN => Some((
                NEW_EPISODES_HIDDEN_KEY,
                projected_map::<Vec<String>>(base, &records)?,
            )),
            DOMAIN_HISTORY_HIDDEN => Some((
                watch_history::HIDDEN_KEY,
                projected_map::<u64>(base, &records)?,
            )),
            DOMAIN_CONTINUE_HIDDEN => {
                Some(("continue_hidden", projected_map::<u64>(base, &records)?))
            }
            DOMAIN_PLUGIN_SETTINGS => Some((
                plugin_settings::KEY,
                serde_json::to_string(&plugin_settings::project(records.clone())?)?,
            )),
            DOMAIN_PACKAGES => {
                let raw = projected_map::<serde_json::Value>(base, &records)?;
                addon_packages::records(&raw)
                    .map_err(|e| storage::Error::new(storage::ErrorKind::Schema, e))?;
                Some((addon_packages::KEY, raw))
            }
            DOMAIN_ADDONS => {
                let (mut addons, order) = decode_addon_inventory(&records)?;
                let local: Vec<String> =
                    nova_storage::try_get_str(&profiles::storage_key_for(id, "addons"))?
                        .and_then(|raw| serde_json::from_str::<Vec<AddonStore>>(&raw).ok())
                        .unwrap_or_default()
                        .into_iter()
                        .map(|addon| addon.url)
                        .collect();
                let urls = sort_by_synced_order(
                    addons.iter().map(|a| a.url.clone()).collect(),
                    &local,
                    order.as_deref().unwrap_or_default(),
                );
                addons.sort_by_key(|a| urls.iter().position(|url| url == &a.url));
                Some(("addons", serde_json::to_string(&addons)?))
            }
            DOMAIN_SETTINGS | DOMAIN_CATEGORY => {
                let raw = nova_storage::try_get_str(&profiles::storage_key_for(id, "settings"))?;
                let local: CacheSettings = raw
                    .as_deref()
                    .map(serde_json::from_str)
                    .transpose()?
                    .unwrap_or_default();
                let store = owner.lock().unwrap();
                let mut settings = merge_settings_fields(
                    &local,
                    &store.records(&nova_sync::profile_domain(id, DOMAIN_SETTINGS)),
                );
                merge_category_order(
                    &mut settings.categories,
                    store
                        .records(&nova_sync::profile_domain(id, DOMAIN_CATEGORY))
                        .into_iter()
                        .map(|(key, _)| key),
                );
                Some((
                    "settings",
                    preserve_settings_snapshot(raw.as_deref(), &serde_json::to_string(&settings)?),
                ))
            }
            _ => None,
        };
        let dev = nova_sync::local_device()?;
        let mut live = owner.lock().unwrap();
        // Retirement can arrive while this snapshot is being decoded.
        if live
            .record("profile_deletions", id)
            .is_some_and(|r| !r.is_deleted())
        {
            let changed = tombstone_deleted_profile_domain(&mut live, domain, dev)?;
            drop(live);
            if changed {
                nova_sync::request_local_sync();
            }
            return Ok(());
        }
        let _serial = profiles::WRITE_SERIAL.lock().unwrap();
        let revision_owner = profiles::ProfileStore::for_profile(id);
        let _revision = revision_owner.writing();
        let mut store = live.clone();
        if base == DOMAIN_LIBRARY {
            migrate_library_keys(&mut store, domain)?;
        }
        if let Some((key, raw)) = snapshot {
            let baseline_records: Vec<_> = records
                .iter()
                .map(|(key, value)| (key.clone(), value.clone(), 0))
                .collect();
            nova_sync::prepare_snapshot(
                &mut store,
                dev,
                domain,
                &baseline_records,
                None,
                true,
                false,
            )?;
            store.queue_extra(&profiles::storage_key_for(id, key), Some(raw));
        }
        store.mark_projected(domain, &basis)?;
        // A migration may change keys, so a differing original digest remains
        // pending. Still commit the fully prepared snapshot in that case.
        store.save()?;
        *live = store;
        if base == DOMAIN_VIEWING_ACTIVITY && live.domain_digest(domain).as_ref() == Some(&basis) {
            io::projection_acknowledged(VIEWING_ACTIVITY_KEY, activity_guard);
        }
        Ok(())
    })
}

/// Materialize only job inputs after a headless merge. This uses durable profile
/// ownership and the ordinary projection transaction; it publishes no UI or
/// process-wide provider settings, including for the currently selected ID.
#[cfg(target_os = "android")]
pub(in crate::app) fn project_headless_profile(
    owner: &profiles::ProfileStore,
) -> nova_sync::Result<()> {
    let pending = nova_sync::local_store()?.lock().unwrap().pending_domains();
    for domain in pending {
        let Some((id, base)) = profiles::parse_domain(&domain) else {
            continue;
        };
        if id == owner.id()
            && matches!(
                base,
                DOMAIN_LIBRARY
                    | DOMAIN_PROGRESS
                    | DOMAIN_ADDONS
                    | DOMAIN_PACKAGES
                    | DOMAIN_PLUGIN_SETTINGS
                    | DOMAIN_SETTINGS
                    | DOMAIN_CATEGORY
                    | release_reminders::DOMAIN
                    | smart_offline::DOMAIN
                    | profile_policy::DOMAIN
            )
        {
            project_inactive_profile(id, &domain, base)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Materialize: rebuild app state from remote records
// ---------------------------------------------------------------------------

/// Resolve only authoritative action registers. Materialized alias rows are
/// views, so this helper never allocates clocks, creates records or revives a
/// target tombstone. Callers choose their own guarded publication boundary.
pub(in crate::app) fn resolve_progress_alias_groups(
    store: &nova_sync::Store,
    domain: &str,
    index: &media_identity::IdentityIndex,
) -> HashMap<String, EpisodeProgress> {
    let mut changes = HashMap::new();
    for group in &index.progress_groups {
        let keys = group
            .iter()
            .filter_map(|(series, episode)| {
                let key = progress_map_key(series, episode);
                let raw = store.record(domain, &key)?.value.as_deref()?;
                let progress: EpisodeProgress = serde_json::from_str(raw).ok()?;
                (progress.series_id == *series && progress.episode_id == *episode).then_some(key)
            })
            .collect::<Vec<_>>();
        let Some(raw) = store.resolved_progress_in(domain, keys.iter().map(String::as_str)) else {
            continue;
        };
        let Ok(progress) = serde_json::from_str::<EpisodeProgress>(&raw) else {
            continue;
        };
        for (series, episode) in group {
            let key = progress_map_key(series, episode);
            if store
                .record(domain, &key)
                .is_some_and(|record| record.is_deleted())
            {
                continue;
            }
            let kind = match index.progress_types.get(&(series.clone(), episode.clone())) {
                Some(Some(kind)) => Some(kind.clone()),
                Some(None) => continue, // Conflicting typed inventory is not proof.
                None => store
                    .record(domain, &key)
                    .and_then(|record| record.value.as_deref())
                    .and_then(|raw| serde_json::from_str::<EpisodeProgress>(raw).ok())
                    .and_then(|row| row.history.map(|history| history.type_))
                    .filter(|kind| !kind.is_empty()),
            };
            let mut view = progress.clone();
            view.series_id = series.clone();
            view.episode_id = episode.clone();
            // The winning playback action can come from a different source
            // type. Retarget its view without inventing a phantom typed parent.
            if let Some(kind) = kind {
                if let Some(history) = view.history.as_mut() {
                    history.type_ = kind;
                }
            } else if *series != progress.series_id {
                // A history-only destination without a known type can still
                // share progress, but cannot inherit another parent's title.
                view.history = None;
            }
            changes.insert(key, view);
        }
    }
    changes
}

pub(in crate::app) fn prepare_playback_defaults(
    settings: &CacheSettings,
) -> nova_sync::Result<CacheSettings> {
    if !writable_key("settings") {
        return Ok(settings.clone());
    }
    let stored: serde_json::Value = storage::try_get_str("settings")
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let fields: Vec<_> = live_settings_fields(settings)
        .into_iter()
        .filter(|(key, _, _)| {
            matches!(
                key.as_str(),
                "playback_speed"
                    | "default_audio_language"
                    | "default_subtitle_language"
                    | "subtitle_style"
            )
        })
        .collect();
    let result = (|| -> nova_sync::Result<()> {
        let owner = nova_sync::local_store()?;
        let dev = nova_sync::local_device()?;
        let mut store = owner.lock().unwrap();
        let baseline: std::collections::BTreeMap<String, String> = store
            .extra_value(&format!(
                "sync:baseline:{}",
                profile_domain(DOMAIN_SETTINGS)
            ))?
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let mut changed = false;
        for (key, value, _) in fields {
            // Existing projection-only defaults are not user edits. Only
            // backfill a legacy field absent from its materialized baseline.
            if stored.get(&key).is_some()
                && !baseline.contains_key(&key)
                && store
                    .record(&profile_domain(DOMAIN_SETTINGS), &key)
                    .is_none()
            {
                changed |= store.set(&profile_domain(DOMAIN_SETTINGS), &key, Some(value), 0, dev);
            }
        }
        if changed {
            store.save()?;
        }
        Ok(())
    })();
    result?;
    // An older build may already have acknowledged these records while
    // treating speed as device-local. Re-read just the newly supported
    // fields even when their projection digest was previously acknowledged.
    let records: Vec<_> = account_setting_records()
        .into_iter()
        .filter(|(key, _)| {
            matches!(
                key.as_str(),
                "playback_speed"
                    | "default_audio_language"
                    | "default_subtitle_language"
                    | "subtitle_style"
            )
        })
        .collect();
    Ok(merge_settings_fields(settings, &records))
}
